//! A headless `claude`: a prompt in and stream-json out, one JSON object per line on stdin and on stdout.

use std::path::Path;

use serde_json::{Value, json};
use tokio::process::Command;

use crate::Session;

/// `claude -p` for the account in `dir`, on `session` with `settings`, which denies at once any tool that would ask for permission, and with the system prompt that `briefing` appends.
#[must_use]
pub fn command(dir: &Path, session: Session<'_>, settings: &str, briefing: &Path) -> Command {
    let mut claude = crate::command(dir);
    claude.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    // Claude Code refuses `--session-id` next to `--resume`.
    match session {
        Session::New(id) => claude.arg("--session-id").arg(id.to_string()),
        Session::Resume(id) => claude.args(["--resume", id]),
    };
    claude.args(["--permission-prompts", "none", "--settings", settings]);
    claude.arg("--append-system-prompt-file").arg(briefing);
    claude
}

/// The line on stdin that sends `text` as the user's next message.
#[must_use]
pub fn user_message(text: &str) -> String {
    let message = json!({
        "type": "user",
        "message": {"role": "user", "content": [{"type": "text", "text": text}]},
    });
    format!("{message}\n")
}

/// A line on stdout that tells something about the clone's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// `system/init`: the session has started, with the provider's id of it.
    Init { session_id: String },
    /// `assistant` in place of an answer, as the account has no login or one that Claude Code can't use any more; the `result` after it gives only the text.
    LoginFailed,
    /// `result`: the turn has ended.
    Result(Outcome),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Error { reason: String },
}

/// The event on a line of stdout, or `None` for any other line, JSON or not.
#[must_use]
pub fn parse(line: &str) -> Option<Event> {
    let event: Value = serde_json::from_str(line).ok()?;
    match (text(&event, "type")?, text(&event, "subtype")) {
        ("system", Some("init")) => Some(Event::Init {
            session_id: text(&event, "session_id")?.to_owned(),
        }),
        ("assistant", _) if text(&event, "error") == Some("authentication_failed") => {
            Some(Event::LoginFailed)
        }
        ("result", _) => Some(Event::Result(outcome(&event))),
        _ => None,
    }
}

// An error arrives as `is_error: true` with `subtype: success`, so the subtype says nothing.
pub(crate) fn outcome(result: &Value) -> Outcome {
    if result.get("is_error").and_then(Value::as_bool) != Some(true) {
        return Outcome::Done;
    }
    let terminal_reason = text(result, "terminal_reason").filter(|reason| !reason.is_empty());
    let first_line = text(result, "result")
        .and_then(|result| result.lines().find(|line| !line.trim().is_empty()))
        .or_else(|| result.get("errors")?.get(0)?.as_str())
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let reason = match (terminal_reason, first_line) {
        (Some(reason), Some(line)) => format!("{reason}: {line}"),
        (Some(reason), None) => reason.to_owned(),
        (None, Some(line)) => line.to_owned(),
        (None, None) => "claude ended its turn with an error".to_owned(),
    };
    Outcome::Error { reason }
}

fn text<'a>(event: &'a Value, key: &str) -> Option<&'a str> {
    event.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::{Event, Outcome, command, parse, user_message};
    use crate::Session;

    fn args(session: Session<'_>) -> Vec<String> {
        command(
            Path::new("/data/accounts/personal/claude"),
            session,
            r#"{"hooks":{}}"#,
            Path::new("/data/briefings/01K.md"),
        )
        .as_std()
        .get_args()
        .map(|arg| arg.to_str().unwrap().to_owned())
        .collect()
    }

    #[test]
    fn the_command_reads_and_writes_stream_json_on_the_given_session_with_its_settings_and_briefing_and_without_permission_prompts()
     {
        let session_id = Uuid::new_v4();

        let args = args(Session::New(session_id));

        assert_eq!(
            args,
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--session-id",
                &session_id.to_string(),
                "--permission-prompts",
                "none",
                "--settings",
                r#"{"hooks":{}}"#,
                "--append-system-prompt-file",
                "/data/briefings/01K.md",
            ]
        );
    }

    #[test]
    fn the_command_resumes_a_session_without_a_session_id_and_with_the_briefing() {
        let args = args(Session::Resume("2f6c"));

        assert_eq!(
            args,
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--resume",
                "2f6c",
                "--permission-prompts",
                "none",
                "--settings",
                r#"{"hooks":{}}"#,
                "--append-system-prompt-file",
                "/data/briefings/01K.md",
            ]
        );
    }

    #[test]
    fn a_user_message_is_one_line_of_json_with_the_text() {
        let line = user_message("Say \"pong\"\nthen stop");

        let (json, rest) = line.split_once('\n').unwrap();
        assert_eq!(rest, "");
        assert_eq!(
            serde_json::from_str::<Value>(json).unwrap(),
            json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{"type": "text", "text": "Say \"pong\"\nthen stop"}]
                }
            })
        );
    }

    #[test]
    fn init_gives_the_session_id() {
        let line = json!({"type": "system", "subtype": "init", "session_id": "2f6c", "cwd": "/w"});

        assert_eq!(
            parse(&line.to_string()),
            Some(Event::Init {
                session_id: "2f6c".to_owned()
            })
        );
    }

    #[test]
    fn a_result_without_is_error_is_done() {
        for result in [
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "pong"}),
            json!({"type": "result", "subtype": "success", "result": "pong"}),
        ] {
            assert_eq!(
                parse(&result.to_string()),
                Some(Event::Result(Outcome::Done))
            );
        }
    }

    #[test]
    fn a_result_with_is_error_is_an_error_even_with_subtype_success() {
        let result = json!({
            "type": "result",
            "subtype": "success",
            "is_error": true,
            "terminal_reason": "api_error",
            "result": "\nFailed to refresh OAuth token\nRetry later",
        });

        assert_eq!(
            parse(&result.to_string()),
            Some(Event::Result(Outcome::Error {
                reason: "api_error: Failed to refresh OAuth token".to_owned()
            }))
        );
    }

    #[test]
    fn the_reason_of_an_error_is_whichever_of_terminal_reason_and_result_it_has() {
        let reasons: Vec<Option<Event>> = [
            json!({"type": "result", "is_error": true, "terminal_reason": "max_turns"}),
            json!({"type": "result", "is_error": true, "result": "Prompt is too long"}),
            json!({"type": "result", "is_error": true, "terminal_reason": "", "result": " "}),
        ]
        .iter()
        .map(|result| parse(&result.to_string()))
        .collect();

        let error = |reason: &str| {
            Some(Event::Result(Outcome::Error {
                reason: reason.to_owned(),
            }))
        };
        assert_eq!(
            reasons,
            [
                error("max_turns"),
                error("Prompt is too long"),
                error("claude ended its turn with an error"),
            ]
        );
    }

    #[test]
    fn an_error_without_a_result_text_takes_its_reason_from_its_errors() {
        let reasons: Vec<Option<Event>> = [
            json!({
                "type": "result",
                "subtype": "error_max_turns",
                "is_error": true,
                "terminal_reason": "max_turns",
                "result": null,
                "errors": ["Reached maximum number of turns (1)"],
            }),
            json!({
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": true,
                "errors": ["No conversation found with session ID: 2f6c", "second"],
            }),
            json!({"type": "result", "is_error": true, "result": "Prompt is too long", "errors": ["other"]}),
            json!({"type": "result", "is_error": true, "errors": []}),
        ]
        .iter()
        .map(|result| parse(&result.to_string()))
        .collect();

        let error = |reason: &str| {
            Some(Event::Result(Outcome::Error {
                reason: reason.to_owned(),
            }))
        };
        assert_eq!(
            reasons,
            [
                error("max_turns: Reached maximum number of turns (1)"),
                error("No conversation found with session ID: 2f6c"),
                error("Prompt is too long"),
                error("claude ended its turn with an error"),
            ]
        );
    }

    #[test]
    fn an_assistant_line_with_authentication_failed_says_that_the_login_failed() {
        let line = json!({"type": "assistant", "message": {}, "error": "authentication_failed"});

        assert_eq!(parse(&line.to_string()), Some(Event::LoginFailed));
    }

    #[test]
    fn other_lines_are_no_event() {
        for line in [
            json!({"type": "assistant", "message": {}, "error": "rate_limit"}).to_string(),
            json!({"type": "assistant", "message": {}}).to_string(),
            json!({"type": "system", "subtype": "api_retry", "attempt": 1}).to_string(),
            json!({"type": "system", "subtype": "init"}).to_string(),
            json!(["result"]).to_string(),
            "not json".to_owned(),
            String::new(),
        ] {
            assert_eq!(parse(&line), None, "{line}");
        }
    }
}
