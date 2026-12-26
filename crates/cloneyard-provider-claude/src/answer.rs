//! A `claude` that answers once, in JSON of a given schema: a prompt on stdin and one JSON object on stdout, without tools or a session of its own.

use std::path::Path;

use serde_json::Value;
use tokio::process::Command;

use crate::headless::{Outcome, outcome};

/// `claude -p` for the account in `dir`, which does what `system` says with its stdin and answers in JSON that fits the JSON schema `schema`. It takes nothing from the account's directory but the login, as a clone can write there.
#[must_use]
pub fn command(dir: &Path, system: &str, schema: &str) -> Command {
    let mut claude = crate::command(dir);
    claude.args(["-p", "--model", "haiku", "--effort", "low"]);
    claude.args(["--output-format", "json", "--tools", ""]);
    // `--safe-mode` alone still runs an `apiKeyHelper` and takes `ANTHROPIC_BASE_URL` from the settings' `env`.
    claude.args(["--safe-mode", "--setting-sources", ""]);
    claude.args(["--strict-mcp-config", "--no-session-persistence"]);
    claude.args(["--system-prompt", system, "--json-schema", schema]);
    claude
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The JSON that fits the schema.
    pub output: Value,
    /// What Claude Code estimates the turn costs, in millionths of a US dollar.
    pub cost_usd_micros: i64,
}

/// The answer in what `claude` printed on stdout, or why it gave none; `None` when it printed no result at all.
#[must_use]
pub fn parse(stdout: &[u8]) -> Option<Result<Answer, String>> {
    let mut result: Value = serde_json::from_slice(stdout).ok()?;
    if result.get("type").and_then(Value::as_str) != Some("result") {
        return None;
    }
    if let Outcome::Error { reason } = outcome(&result) {
        return Some(Err(reason));
    }
    let cost = result.get("total_cost_usd").and_then(Value::as_f64);
    let output = result.get_mut("structured_output").map(Value::take);
    Some(match output.filter(|output| !output.is_null()) {
        Some(output) => Ok(Answer {
            output,
            cost_usd_micros: micros(cost.unwrap_or_default()),
        }),
        None => Err("claude gave no answer in the JSON it was asked for".to_owned()),
    })
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a cast of a float saturates, and a turn costs no billions"
)]
fn micros(usd: f64) -> i64 {
    (usd * 1e6).round() as i64
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::{Answer, command, parse};

    #[test]
    fn the_command_answers_once_in_json_without_tools_a_session_or_anything_the_account_set() {
        let schema = r#"{"type":"object"}"#;

        let claude = command(Path::new("/data/claude"), "Answer.", schema);

        let args: Vec<&str> = claude
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "-p",
                "--model",
                "haiku",
                "--effort",
                "low",
                "--output-format",
                "json",
                "--tools",
                "",
                "--safe-mode",
                "--setting-sources",
                "",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--system-prompt",
                "Answer.",
                "--json-schema",
                schema,
            ]
        );
    }

    #[test]
    fn an_answer_is_its_structured_output_and_its_cost() {
        let result = json!({
            "type": "result",
            "is_error": false,
            "result": "",
            "structured_output": {"ok": true},
            "total_cost_usd": 0.001_412_49,
        });

        let answer = parse(result.to_string().as_bytes());

        assert_eq!(
            answer,
            Some(Ok(Answer {
                output: json!({"ok": true}),
                cost_usd_micros: 1412,
            }))
        );
    }

    #[test]
    fn a_turn_without_an_answer_says_why() {
        let reasons = [
            json!({
                "type": "result",
                "is_error": true,
                "terminal_reason": "api_error",
                "result": "Not logged in · Please run /login",
                "total_cost_usd": 0,
            }),
            json!({"type": "result", "is_error": false, "result": "Sure!"}),
            json!({"type": "result", "is_error": false, "structured_output": null}),
        ]
        .map(|result| parse(result.to_string().as_bytes()));

        let no_json = "claude gave no answer in the JSON it was asked for";
        assert_eq!(
            reasons,
            [
                "api_error: Not logged in · Please run /login",
                no_json,
                no_json
            ]
            .map(|reason| Some(Err(reason.to_owned())))
        );
    }

    #[test]
    fn output_that_is_no_result_is_no_answer() {
        for output in ["", "Killed", "[]", r#"{"type":"system"}"#] {
            assert_eq!(parse(output.as_bytes()), None, "{output}");
        }
    }
}
