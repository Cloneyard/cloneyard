//! Claude Code as a provider: how Cloneyard starts `claude` for an account and reads what it prints.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use serde_json::json;
use tokio::process::Command;
use uuid::Uuid;

pub mod answer;
pub mod config;
pub mod digest;
pub mod headless;
pub mod hook;
pub mod interactive;
pub mod login;
pub mod quote;
pub mod telemetry;

/// The session that `claude` works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session<'a> {
    /// A new one, with this id.
    New(Uuid),
    /// The one with this id, which goes on from its transcript.
    Resume(&'a str),
}

/// `claude` with `dir` as its config directory, without the variables that would log it in some other way, tie it to a surrounding session or send its telemetry elsewhere.
#[must_use]
pub fn command(dir: &Path) -> Command {
    let mut claude = Command::new("claude");
    for (name, _) in std::env::vars_os() {
        if foreign(&name) {
            claude.env_remove(&name);
        }
    }
    claude.env(OsStr::new("CLAUDE_CONFIG_DIR"), dir);
    claude
}

/// Whether `claude` must not inherit the variable `name`.
#[must_use]
pub fn foreign(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    bytes.starts_with(b"ANTHROPIC_") || bytes.starts_with(b"CLAUDE") || bytes.starts_with(b"OTEL_")
}

/// The commands that a clone proposes decisions with; not all of `cy decision`, so that an unsandboxed one can't accept its own.
const PROPOSE: [&str; 2] = ["cy decision add", "cy decision supersede"];

/// The `--settings` of a clone: hooks that run `program hook <event>`, which no settings file in the checkout can turn off, `inside_sandbox`, Claude Code's own sandbox off, as its `bwrap` can't start inside Cloneyard's, rules to propose a decision and to read each file in `read` without asking, as both need an approval that a headless clone can't get, and, without `attribution`, no texts of Claude Code's for commits and pull requests, whatever the checkout's settings say.
#[must_use]
pub fn settings(
    program: &str,
    inside_sandbox: bool,
    read: &[PathBuf],
    attribution: bool,
) -> String {
    let mut settings = json!({"hooks": hook::settings(program), "disableAllHooks": false});
    if inside_sandbox {
        settings["sandbox"] = json!({"enabled": false});
    }
    if !attribution {
        // Empty texts alone keep the link to a session under Remote Control.
        settings["attribution"] = json!({"commit": "", "pr": "", "sessionUrl": false});
    }
    let allow: Vec<String> = PROPOSE
        .iter()
        .map(|command| format!("Bash({command}:*)"))
        // `//` starts an absolute path in a permission rule.
        .chain(read.iter().map(|file| format!("Read(/{})", file.display())))
        .collect();
    settings["permissions"] = json!({ "allow": allow });
    settings.to_string()
}

/// Turns off the auto-updater, which would replace the `claude` that runs outside Cloneyard's sandbox.
pub fn inside_sandbox(claude: &mut Command) {
    claude.env("DISABLE_AUTOUPDATER", "1");
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    use serde_json::{Value, json};

    use super::{command, foreign, inside_sandbox, settings};

    #[test]
    fn the_command_has_the_account_directory_as_its_config_directory() {
        let claude = command(Path::new("/data/accounts/personal/claude"));

        let config_dir = claude
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == "CLAUDE_CONFIG_DIR")
            .and_then(|(_, value)| value);
        assert_eq!(
            config_dir,
            Some(OsStr::new("/data/accounts/personal/claude"))
        );
    }

    #[test]
    fn claude_inherits_no_login_session_or_telemetry_variable() {
        let dropped = [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CONFIG_DIR",
            "CLAUDECODE",
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_LOGS_EXPORTER",
            "PATH",
            "NO_PROXY",
        ]
        .map(|name| foreign(OsStr::new(name)));

        assert_eq!(dropped, [true, true, true, true, true, false, false]);
    }

    #[test]
    fn the_settings_let_a_clone_propose_a_decision_and_run_no_other_cy_command() {
        let allowed = [false, true].map(|inside| {
            let settings: Value =
                serde_json::from_str(&settings("/bin/cy", inside, &[], true)).unwrap();
            settings["permissions"].clone()
        });

        let propose =
            json!({"allow": ["Bash(cy decision add:*)", "Bash(cy decision supersede:*)"]});
        assert_eq!(allowed, [propose.clone(), propose]);
    }

    #[test]
    fn the_settings_let_the_clone_read_the_files_given_by_their_absolute_paths() {
        let read = [PathBuf::from("/data/briefings/scans/01K/scan.txt")];

        let settings: Value =
            serde_json::from_str(&settings("/bin/cy", true, &read, true)).unwrap();

        assert_eq!(
            settings["permissions"]["allow"][2],
            json!("Read(//data/briefings/scans/01K/scan.txt)")
        );
    }

    #[test]
    fn the_settings_keep_the_hooks_on_and_turn_claude_codes_sandbox_off_only_inside_ours() {
        let [outside, inside] = [false, true].map(|inside| {
            serde_json::from_str::<Value>(&settings("/bin/cy", inside, &[], true)).unwrap()
        });

        assert_eq!(outside["disableAllHooks"], json!(false));
        assert_eq!(outside.get("sandbox"), None);
        assert_eq!(inside["sandbox"], json!({"enabled": false}));
        assert_eq!(inside["hooks"], outside["hooks"]);
        assert_eq!(
            inside["hooks"]["Stop"][0]["hooks"][0]["command"],
            json!("'/bin/cy' hook Stop")
        );
    }

    #[test]
    fn the_settings_name_the_attribution_only_to_turn_it_off() {
        let [on, off] = [true, false].map(|attribution| {
            serde_json::from_str::<Value>(&settings("/bin/cy", true, &[], attribution)).unwrap()
        });

        assert_eq!(on.get("attribution"), None);
        assert_eq!(
            off["attribution"],
            json!({"commit": "", "pr": "", "sessionUrl": false})
        );
    }

    #[test]
    fn inside_the_sandbox_claude_runs_without_its_auto_updater() {
        let mut claude = command(Path::new("/data/claude"));

        inside_sandbox(&mut claude);

        let updater = claude
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == "DISABLE_AUTOUPDATER")
            .and_then(|(_, value)| value);
        assert_eq!(updater, Some(OsStr::new("1")));
    }
}
