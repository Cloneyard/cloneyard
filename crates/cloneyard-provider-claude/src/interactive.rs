//! An interactive `claude`: Claude Code's own terminal interface, on a PTY that Cloneyard holds.

use std::path::Path;

use tokio::process::Command;

use crate::Session;

/// The variables that name the terminal `claude` would otherwise think it runs in, as the daemon's own may.
const TERMINAL: &[&str] = &[
    "TMUX",
    "TMUX_PANE",
    "STY",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "ZELLIJ",
    "KITTY_WINDOW_ID",
    "WEZTERM_PANE",
    "VTE_VERSION",
    "WT_SESSION",
];

/// `claude` for the account in `dir`, on `session` with `settings` and the system prompt that `briefing` appends, with `prompt`, when there is one, as its first message; on a 256-colour terminal of its own, without Claude in Chrome and in the account's own permission mode.
#[must_use]
pub fn command(
    dir: &Path,
    session: Session<'_>,
    settings: &str,
    briefing: &Path,
    prompt: Option<&str>,
) -> Command {
    let mut claude = crate::command(dir);
    match session {
        Session::New(id) => claude.arg("--session-id").arg(id.to_string()),
        Session::Resume(id) => claude.args(["--resume", id]),
    };
    // Without `--no-chrome` it may stop at a dialog that offers the browser extension.
    claude.args(["--no-chrome", "--settings", settings]);
    claude.arg("--append-system-prompt-file").arg(briefing);
    if let Some(prompt) = prompt {
        // A prompt that starts with `-` would be read as an option.
        claude.args(["--", prompt]);
    }
    for name in TERMINAL {
        claude.env_remove(name);
    }
    claude
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor");
    claude
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use uuid::Uuid;

    use super::command;
    use crate::Session;

    fn args(session: Session<'_>, prompt: Option<&str>) -> Vec<String> {
        command(
            Path::new("/data/accounts/personal/claude"),
            session,
            r#"{"hooks":{}}"#,
            Path::new("/data/briefings/01K.md"),
            prompt,
        )
        .as_std()
        .get_args()
        .map(|arg| arg.to_str().unwrap().to_owned())
        .collect()
    }

    #[test]
    fn a_new_session_starts_with_its_id_its_settings_its_briefing_and_the_prompt_after_the_options()
    {
        let id = Uuid::new_v4();

        let with = args(Session::New(id), Some("-v is a flag"));
        let without = args(Session::New(id), None);

        let session = id.to_string();
        assert_eq!(
            with,
            [
                "--session-id",
                &session,
                "--no-chrome",
                "--settings",
                r#"{"hooks":{}}"#,
                "--append-system-prompt-file",
                "/data/briefings/01K.md",
                "--",
                "-v is a flag"
            ]
        );
        assert_eq!(
            without,
            [
                "--session-id",
                &session,
                "--no-chrome",
                "--settings",
                r#"{"hooks":{}}"#,
                "--append-system-prompt-file",
                "/data/briefings/01K.md"
            ]
        );
    }

    #[test]
    fn a_resumed_session_has_no_session_id_but_its_briefing_and_may_have_a_message() {
        let with = args(Session::Resume("2f6c"), Some("Go on"));
        let without = args(Session::Resume("2f6c"), None);

        assert_eq!(
            with,
            [
                "--resume",
                "2f6c",
                "--no-chrome",
                "--settings",
                r#"{"hooks":{}}"#,
                "--append-system-prompt-file",
                "/data/briefings/01K.md",
                "--",
                "Go on"
            ]
        );
        assert_eq!(
            without,
            [
                "--resume",
                "2f6c",
                "--no-chrome",
                "--settings",
                r#"{"hooks":{}}"#,
                "--append-system-prompt-file",
                "/data/briefings/01K.md"
            ]
        );
    }

    #[test]
    fn claude_gets_a_terminal_of_its_own_on_the_account_without_the_permission_prompts_option() {
        let claude = command(
            Path::new("/data/claude"),
            Session::Resume("2f6c"),
            "{}",
            Path::new("/data/briefings/01K.md"),
            None,
        );

        let envs: Vec<(&OsStr, Option<&OsStr>)> = claude.as_std().get_envs().collect();
        let set = |name: &str| {
            envs.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| *value)
        };
        assert_eq!(set("TERM"), Some(Some(OsStr::new("xterm-256color"))));
        assert_eq!(set("COLORTERM"), Some(Some(OsStr::new("truecolor"))));
        assert_eq!(
            set("CLAUDE_CONFIG_DIR"),
            Some(Some(OsStr::new("/data/claude")))
        );
        for name in ["TMUX", "TERM_PROGRAM", "KITTY_WINDOW_ID", "WT_SESSION"] {
            assert_eq!(set(name), Some(None), "{name}");
        }
        assert!(
            claude
                .as_std()
                .get_args()
                .all(|arg| arg != "--permission-prompts" && arg != "--permission-mode")
        );
    }
}
