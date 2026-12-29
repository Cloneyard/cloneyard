//! A `claude` that answers once, in JSON of a given schema: a prompt on stdin and one JSON object on stdout, without tools or a session of its own.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;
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

/// What a turn gave and took.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The JSON that fits the schema, or why there is none.
    pub output: Result<Value, String>,
    pub usage: Usage,
}

/// The tokens of a turn and its cost, over all the models it used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// The input tokens that no cache served.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    /// What Claude Code estimates the turn costs, in millionths of a US dollar.
    pub cost_usd_micros: u64,
}

/// What `claude` printed on stdout says of its turn; `None` when that is no result.
#[must_use]
pub fn parse(stdout: &[u8]) -> Option<Answer> {
    let mut result: Value = serde_json::from_slice(stdout).ok()?;
    if result.get("type").and_then(Value::as_str) != Some("result") {
        return None;
    }
    let usage = usage(&result);
    let output = match outcome(&result) {
        Outcome::Error { reason } => Err(reason),
        Outcome::Done => result
            .get_mut("structured_output")
            .map(Value::take)
            .filter(|output| !output.is_null())
            .ok_or_else(|| "claude gave no answer in the JSON it was asked for".to_owned()),
    };
    Some(Answer { output, usage })
}

/// An entry of a result's `modelUsage`.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ModelUsage {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: u64,
    cache_creation_input_tokens: u64,
    #[serde(rename = "costUSD")]
    cost_usd: f64,
}

/// The sum of `modelUsage`, as the result's own `usage` leaves out a request that its cost counts.
fn usage(result: &Value) -> Usage {
    let models = result
        .get("modelUsage")
        .and_then(|models| HashMap::<String, ModelUsage>::deserialize(models).ok())
        .unwrap_or_default();
    let sum = |tokens: fn(&ModelUsage) -> u64| models.values().map(tokens).sum();
    Usage {
        input_tokens: sum(|model| model.input_tokens),
        output_tokens: sum(|model| model.output_tokens),
        cache_read_tokens: sum(|model| model.cache_read_input_tokens),
        cache_creation_tokens: sum(|model| model.cache_creation_input_tokens),
        cost_usd_micros: micros(models.values().map(|model| model.cost_usd).sum()),
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a cast of a float saturates, and a turn costs no billions"
)]
fn micros(usd: f64) -> u64 {
    (usd * 1e6).round() as u64
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::{Answer, Usage, command, parse};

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
    fn an_answer_is_its_structured_output_with_what_every_model_of_the_turn_used() {
        let result = json!({
            "type": "result",
            "is_error": false,
            "result": "",
            "structured_output": {"ok": true},
            "total_cost_usd": 0.002_712_49,
            "usage": {"input_tokens": 2, "output_tokens": 126},
            "modelUsage": {
                "claude-haiku-5-5": {
                    "inputTokens": 9_122,
                    "outputTokens": 150,
                    "cacheReadInputTokens": 930,
                    "cacheCreationInputTokens": 8_597,
                    "costUSD": 0.002_612_49,
                    "contextWindow": 1_000_000,
                },
                "claude-sonnet-5-6": {"inputTokens": 20, "outputTokens": 4, "costUSD": 0.0001},
            },
        });

        let answer = parse(result.to_string().as_bytes());

        assert_eq!(
            answer,
            Some(Answer {
                output: Ok(json!({"ok": true})),
                usage: Usage {
                    input_tokens: 9_142,
                    output_tokens: 154,
                    cache_read_tokens: 930,
                    cache_creation_tokens: 8_597,
                    cost_usd_micros: 2_712,
                },
            })
        );
    }

    #[test]
    fn a_turn_without_an_answer_says_why_and_what_it_used_all_the_same() {
        let answers = [
            json!({
                "type": "result",
                "is_error": true,
                "terminal_reason": "api_error",
                "result": "Not logged in · Please run /login",
                "modelUsage": {},
            }),
            json!({
                "type": "result",
                "is_error": false,
                "result": "Sure!",
                "modelUsage": {"claude-haiku-5-5": {"outputTokens": 950, "costUSD": 0.000_976_76}},
            }),
            json!({"type": "result", "is_error": false, "structured_output": null}),
        ]
        .map(|result| parse(result.to_string().as_bytes()));

        let no_answer = |reason: &str, output_tokens, cost_usd_micros| {
            Some(Answer {
                output: Err(reason.to_owned()),
                usage: Usage {
                    output_tokens,
                    cost_usd_micros,
                    ..Usage::default()
                },
            })
        };
        let no_json = "claude gave no answer in the JSON it was asked for";
        assert_eq!(
            answers,
            [
                no_answer("api_error: Not logged in · Please run /login", 0, 0),
                no_answer(no_json, 950, 977),
                no_answer(no_json, 0, 0),
            ]
        );
    }

    #[test]
    fn output_that_is_no_result_is_no_answer() {
        for output in ["", "Killed", "[]", r#"{"type":"system"}"#] {
            assert_eq!(parse(output.as_bytes()), None, "{output}");
        }
    }
}
