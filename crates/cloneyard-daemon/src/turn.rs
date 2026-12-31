//! The turns that Cloneyard runs itself over what a clone did: `claude` answers once in JSON, on the clone's account.

use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use cloneyard_api::clone::{Clone, Usage};
use cloneyard_provider_claude::answer;
use cloneyard_provider_claude::digest::{digest, relative};
use cloneyard_provider_claude::quote::Said;
use cloneyard_scan::text::plain;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use crate::node::Node;
use crate::{clone, environment, paths, process, sandbox};

/// How long a turn may take.
const LIMIT: Duration = Duration::from_secs(60);

/// What a turn gave and used.
pub(crate) struct Answer {
    /// The JSON that fits the schema, or why there is none.
    pub(crate) output: Result<Value, String>,
    /// Nothing when the turn ended without saying it.
    pub(crate) used: Usage,
}

/// A turn over the hook events of a clone.
pub(crate) struct Turn<'a> {
    clone: &'a Clone,
    /// The clone's directory without symlinks, as Claude Code knows a folder by what `getcwd` gives it.
    folder: String,
    checkout: String,
}

impl<'a> Turn<'a> {
    pub(crate) fn over(node: &Node, clone: &'a Clone) -> Result<Self, String> {
        let clones = paths::clones(&node.data_dir);
        let folder = fs::canonicalize(&clones)
            .map_err(|error| format!("cannot resolve {}: {error}", clones.display()))?
            .join(clone.id.to_string());
        Ok(Self {
            clone,
            checkout: folder.join("checkout").to_string_lossy().into_owned(),
            folder: folder.to_string_lossy().into_owned(),
        })
    }

    /// The log of `events`, each a hook with its payload, or `None` when nothing happened in them.
    pub(crate) fn log(&self, events: &[(String, String)]) -> Option<String> {
        digest(pairs(events), &self.checkout)
    }

    /// What `claude` answers to `input`, in a sandbox like the clone's when that has one.
    pub(crate) async fn ask(&self, node: &Node, system: &str, schema: &str, input: &str) -> Answer {
        match self.result(node, system, schema, input).await {
            Ok(answer::Answer { output, usage }) => Answer {
                output,
                used: Usage {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cache_read_tokens: usage.cache_read_tokens,
                    cache_creation_tokens: usage.cache_creation_tokens,
                    cost_usd_micros: usage.cost_usd_micros,
                },
            },
            Err(reason) => Answer {
                output: Err(reason),
                used: Usage::default(),
            },
        }
    }

    async fn result(
        &self,
        node: &Node,
        system: &str,
        schema: &str,
        input: &str,
    ) -> Result<answer::Answer, String> {
        let account_dir = clone::account_dir(node, self.clone).await?;
        let account_dir = Path::new(&account_dir);
        // Not the clone's directory, as a removed clone has none.
        let dir = paths::turns(&node.data_dir);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        let mut claude = answer::command(account_dir, system, schema);
        environment::withhold_secrets(&mut claude, &[]);
        claude.current_dir(&dir);
        if !self.clone.unsandboxed {
            claude = sandbox::enter(node, &dir, account_dir, &[], claude).await?;
        }
        ask(claude, input, LIMIT).await
    }

    /// What the user said in `events`.
    pub(crate) fn said(&self, events: &[(String, String)]) -> Said {
        Said::of(pairs(events), &self.checkout)
    }

    /// `text` of an answer as Cloneyard keeps it: plain, and with the paths of the clone relative.
    pub(crate) fn text(&self, text: &str) -> String {
        plain(&relative(&relative(text, &self.checkout), &self.folder))
    }
}

fn pairs(events: &[(String, String)]) -> impl Iterator<Item = (&str, &str)> {
    events
        .iter()
        .map(|(hook, payload)| (hook.as_str(), payload.as_str()))
}

/// The JSON schema of an object with `properties`, each a name with its schema, as text, since a `Value` would sort them and a turn answers in their order.
pub(crate) fn object(properties: &[(&str, String)], required: &[&str]) -> String {
    let properties: Vec<String> = properties
        .iter()
        .map(|(name, schema)| format!(r#""{name}":{schema}"#))
        .collect();
    format!(
        r#"{{"type":"object","additionalProperties":false,"required":{},"properties":{{{}}}}}"#,
        json!(required),
        properties.join(",")
    )
}

/// What `claude` answers to `input`, or why it gives no result within `limit`, after which it is killed, as when this is dropped.
async fn ask(mut claude: Command, input: &str, limit: Duration) -> Result<answer::Answer, String> {
    let mut child = claude
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // In the daemon's group, Ctrl+C would end the turn first, which would then be failed, not due.
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start claude: {error}"))?;
    let stdin = child.stdin.take();
    let write = async move {
        if let Some(mut stdin) = stdin {
            // A `claude` that ends before it has read everything says why itself.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
    };
    let turn = async { tokio::join!(write, child.wait_with_output()).1 };
    let output = tokio::time::timeout(limit, turn)
        .await
        .map_err(|_| format!("claude gave no answer within {} s", limit.as_secs()))?
        .map_err(|error| format!("cannot read the answer of claude: {error}"))?;
    answer::parse(&output.stdout).ok_or_else(|| {
        let line = process::last_line_of(&output.stderr);
        process::cut_short(Ok(output.status), line.as_deref())
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use cloneyard_provider_claude::answer::{Answer, Usage};
    use serde_json::json;
    use tokio::process::Command;

    use super::ask;

    fn sh(script: &str) -> Command {
        let mut sh = Command::new("sh");
        sh.args(["-c", script]);
        sh
    }

    #[tokio::test]
    async fn an_answer_is_read_after_the_input_went_to_stdin() {
        let claude = sh(
            r#"printf '{"type":"result","modelUsage":{"haiku":{"costUSD":0.0014}},"structured_output":{"got":"%s"}}' "$(cat)""#,
        );

        let answer = ask(claude, "The log.", Duration::from_secs(10)).await;

        assert_eq!(
            answer,
            Ok(Answer {
                output: Ok(json!({"got": "The log."})),
                usage: Usage {
                    cost_usd_micros: 1_400,
                    ..Usage::default()
                },
            })
        );
    }

    #[tokio::test]
    async fn a_claude_that_ends_without_an_answer_gives_its_status_and_the_last_line_of_its_stderr()
    {
        // More than a pipe holds, which nobody reads.
        let input = "x".repeat(200_000);

        let answer = ask(
            sh("echo starting >&2; echo no space left >&2; exit 3"),
            &input,
            Duration::from_secs(10),
        )
        .await;

        assert_eq!(
            answer,
            Err("claude ended without a result (exit status: 3): no space left".to_owned())
        );
    }

    #[tokio::test]
    async fn a_claude_that_takes_too_long_is_not_waited_for() {
        let started = Instant::now();

        let answer = ask(sh("exec sleep 30"), "", Duration::from_secs(1)).await;

        assert_eq!(answer, Err("claude gave no answer within 1 s".to_owned()));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
