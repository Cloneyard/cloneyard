//! The log of a session for the turn that writes its handoff: what its hook events say the user wrote, the tools did and the assistant answered.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::hook::{cut, text};

/// The most bytes in a digest, some 90,000 tokens.
const LIMIT: usize = 200_000;

/// The most characters a digest keeps of each text, which loses its middle when it has more.
const MESSAGE: usize = 4_000;
const ANSWERS: usize = 1_500;
const REPORT: usize = 1_000;
const ERROR: usize = 1_000;
const NEW_TEXT: usize = 400;
const OLD_TEXT: usize = 200;
const INPUT: usize = 300;

/// What the lines with the user's words begin with.
pub(crate) const USER: &str = "User: ";
pub(crate) const ASKED: &str = "Asked the user: ";

const NO_RESULT: &str = "[no result: denied, interrupted or cut off]";
const COMPACTED: &str = "[the session was compacted here]";
const CUT_OFF: &str = "[the session ended here, in the middle of the turn]";

/// The log of `events`, each a hook with the payload that `hook::parse` gave, oldest first, with the paths under `checkout` relative to it; `None` when nothing was asked, done or answered in them.
#[must_use]
pub fn digest<'a>(
    events: impl IntoIterator<Item = (&'a str, &'a str)>,
    checkout: &str,
) -> Option<String> {
    let mut log = Log::default();
    let mut last = "";
    for (hook, payload) in events {
        last = hook;
        if let Ok(payload) = serde_json::from_str(&relative(payload, checkout)) {
            log.add(hook, &payload);
        }
    }
    if last == "SessionEnd" && log.in_turn {
        log.push(Kind::Note, CUT_OFF.to_owned());
    }
    let lines = log.lines;
    let nothing = lines.iter().all(|(kind, _)| *kind == Kind::Note);
    (!nothing).then(|| within(&lines))
}

/// `text` with the paths under `dir` relative to it.
#[must_use]
pub fn relative(text: &str, dir: &str) -> String {
    text.replace(&format!("{dir}/"), "").replace(dir, ".")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Prompt,
    Step,
    /// Something about the session itself.
    Note,
}

#[derive(Default)]
struct Log {
    lines: Vec<(Kind, String)>,
    /// Where in `lines` the calls without a result are, by their ids.
    calls: HashMap<Option<String>, usize>,
    /// Whether a turn has begun and not ended.
    in_turn: bool,
}

impl Log {
    fn push(&mut self, kind: Kind, line: String) {
        self.lines.push((kind, line));
    }

    fn add(&mut self, hook: &str, payload: &Map<String, Value>) {
        if hook == "SubagentStop" {
            self.lines
                .extend(report(payload).map(|report| (Kind::Step, report)));
            return;
        }
        // With a subagent's own calls in the log, handoffs doubted what it had reported.
        if payload.contains_key("agent_id") {
            return;
        }
        let id = || text(payload, "tool_use_id").map(str::to_owned);
        match hook {
            "UserPromptSubmit" => {
                self.in_turn = true;
                let prompt = text(payload, "prompt").unwrap_or_default();
                self.push(Kind::Prompt, format!("{USER}{}", clip(prompt, MESSAGE)));
            }
            "PreToolUse" => {
                self.in_turn = true;
                self.calls.insert(id(), self.lines.len());
                self.push(Kind::Step, format!("{} {NO_RESULT}", call(payload)));
            }
            "PostToolUse" | "PostToolUseFailure" => {
                self.in_turn = true;
                let line = (Kind::Step, call(payload) + &result(payload));
                match self.calls.remove(&id()) {
                    Some(at) => self.lines[at] = line,
                    None => self.lines.push(line),
                }
            }
            "Stop" => {
                self.in_turn = false;
                if let Some(answer) = text(payload, "last_assistant_message") {
                    self.push(Kind::Step, format!("Assistant: {}", clip(answer, MESSAGE)));
                }
            }
            "PreCompact" => self.push(Kind::Note, COMPACTED.to_owned()),
            _ => {}
        }
    }
}

/// What a subagent said last. A compaction ends like a subagent, but without a type, and its last message is a summary of the whole session.
fn report(payload: &Map<String, Value>) -> Option<String> {
    let kind = text(payload, "agent_type").filter(|kind| !kind.is_empty())?;
    let message = text(payload, "last_assistant_message")?;
    Some(format!(
        "Subagent {kind} reported: {}",
        clip(message, REPORT)
    ))
}

/// The tool of a tool hook and what it was called with.
fn call(payload: &Map<String, Value>) -> String {
    let none = Map::new();
    let tool = text(payload, "tool_name").unwrap_or_default();
    let input = payload
        .get("tool_input")
        .and_then(Value::as_object)
        .unwrap_or(&none);
    let field = |key| text(input, key).unwrap_or_default();
    match tool {
        "Bash" => format!("Bash: {}", clip(field("command"), INPUT)),
        "Read" => format!("Read {}", field("file_path")),
        "Write" => format!(
            "Write {}: {}",
            field("file_path"),
            quoted(field("content"), NEW_TEXT)
        ),
        "Edit" => format!(
            "Edit {}: {} -> {}",
            field("file_path"),
            quoted(field("old_string"), OLD_TEXT),
            quoted(field("new_string"), NEW_TEXT)
        ),
        "AskUserQuestion" => {
            let asked = input.get("answers").or_else(|| input.get("questions"));
            let asked = asked.map_or_default(Value::to_string);
            format!("{ASKED}{}", clip(&asked, ANSWERS))
        }
        _ => {
            let input = Value::Object(input.clone()).to_string();
            format!("{tool}: {}", clip(&input, INPUT))
        }
    }
}

/// How a call ended, after the call itself: its error, or what a command printed.
fn result(payload: &Map<String, Value>) -> String {
    if let Some(error) = text(payload, "error") {
        return format!(" [failed: {}]", clip(error, ERROR));
    }
    let Some(response) = payload.get("tool_response").and_then(Value::as_object) else {
        return String::new();
    };
    let printed: Vec<&str> = ["stdout", "stderr"]
        .into_iter()
        .filter_map(|stream| text(response, stream))
        .map(str::trim)
        .filter(|printed| !printed.is_empty())
        .collect();
    if printed.is_empty() {
        return "\n  printed: (printed nothing)".to_owned();
    }
    format!("\n  printed: {}", printed.join("\n"))
}

fn clip(text: &str, limit: usize) -> String {
    cut(text.trim(), limit, limit * 2 / 3)
}

/// `text` in quotes and on one line, however many it has.
fn quoted(text: &str, limit: usize) -> String {
    let text = clip(text, limit)
        .replace('\\', r"\\")
        .replace('\'', r"\'")
        .replace('\n', r"\n")
        .replace('\r', r"\r")
        .replace('\t', r"\t");
    format!("'{text}'")
}

/// `lines`, or, when they have more than `LIMIT` bytes, the first prompt, how many were left out, and as many of the newest as fit.
fn within(lines: &[(Kind, String)]) -> String {
    let texts: Vec<&str> = lines.iter().map(|(_, line)| line.as_str()).collect();
    let whole = texts.join("\n");
    if whole.len() <= LIMIT {
        return whole;
    }
    let left_out = |lines: usize| format!("[{lines} earlier steps left out]");
    let prompt = lines.iter().position(|(kind, _)| *kind == Kind::Prompt);
    let mut left = LIMIT - left_out(lines.len()).len() - prompt.map_or(0, |at| texts[at].len() + 1);
    let mut from = texts.len();
    while from > 0 && texts[from - 1].len() < left {
        from -= 1;
        left -= texts[from].len() + 1;
    }
    let prompt = prompt.filter(|at| *at < from).map(|at| texts[at]);
    let note = left_out(from - usize::from(prompt.is_some()));
    let kept: Vec<&str> = prompt
        .into_iter()
        .chain([note.as_str()])
        .chain(texts[from..].iter().copied())
        .collect();
    kept.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{LIMIT, digest, relative};

    const CHECKOUT: &str = "/data/clones/01K/checkout";

    fn log(events: &[(&str, Value)]) -> Option<String> {
        let events: Vec<(&str, String)> = events
            .iter()
            .map(|(hook, payload)| (*hook, payload.to_string()))
            .collect();
        let events = events
            .iter()
            .map(|(hook, payload)| (*hook, payload.as_str()));
        digest(events, CHECKOUT)
    }

    fn called(hook: &'static str, id: &str, tool: &str, input: &Value) -> (&'static str, Value) {
        let payload = json!({"tool_use_id": id, "tool_name": tool, "tool_input": input});
        (hook, payload)
    }

    /// A `Bash` call that printed `stdout` and `stderr`, as its two hooks tell it.
    fn command(id: &str, command: &str, stdout: &str, stderr: &str) -> [(&'static str, Value); 2] {
        let input = json!({"command": command});
        let (hook, mut payload) = called("PostToolUse", id, "Bash", &input);
        payload["tool_response"] = json!({"stdout": stdout, "stderr": stderr});
        [called("PreToolUse", id, "Bash", &input), (hook, payload)]
    }

    fn prompt(text: &str) -> (&'static str, Value) {
        ("UserPromptSubmit", json!({"prompt": text}))
    }

    fn stop(answer: &str) -> (&'static str, Value) {
        ("Stop", json!({"last_assistant_message": answer}))
    }

    fn end() -> (&'static str, Value) {
        ("SessionEnd", json!({"reason": "other"}))
    }

    #[test]
    fn a_digest_has_what_the_user_wrote_the_tools_did_and_the_assistant_answered_in_order() {
        let mut events = vec![
            ("SessionStart", json!({"source": "startup"})),
            prompt("Add the export.\nDon't touch /data/clones/01K/checkout/legacy.py."),
        ];
        events.extend(command(
            "1",
            "cd /data/clones/01K/checkout && cargo test",
            "3 passed\n",
            "warning: unused\n",
        ));
        events.extend(command("2", "true", "", "\n"));
        for (id, tool, input) in [
            (
                "3",
                "Read",
                json!({"file_path": "/data/clones/01K/checkout/orders/cli.py"}),
            ),
            (
                "4",
                "Edit",
                json!({
                    "file_path": "/data/clones/01K/checkout/orders/cli.py",
                    "old_string": "print('a')",
                    "new_string": "a = 1\n\tprint(\"\\n\")",
                }),
            ),
            (
                "5",
                "Write",
                json!({"file_path": "/etc/motd", "content": "Hi\n"}),
            ),
            (
                "6",
                "AskUserQuestion",
                json!({"questions": [{"question": "Which?"}], "answers": {"Which?": "JSON"}}),
            ),
            (
                "7",
                "Grep",
                json!({"pattern": "fn main", "path": "/data/clones/01K/checkout"}),
            ),
        ] {
            events.push(called("PreToolUse", id, tool, &input));
            events.push(called("PostToolUse", id, tool, &input));
        }
        events.push(("Notification", json!({"message": "Claude is waiting"})));
        events.push(stop("The export is there."));
        events.push(end());

        assert_eq!(
            log(&events).unwrap(),
            r#"User: Add the export.
Don't touch legacy.py.
Bash: cd . && cargo test
  printed: 3 passed
warning: unused
Bash: true
  printed: (printed nothing)
Read orders/cli.py
Edit orders/cli.py: 'print(\'a\')' -> 'a = 1\n\tprint("\\n")'
Write /etc/motd: 'Hi'
Asked the user: {"Which?":"JSON"}
Grep: {"path":".","pattern":"fn main"}
Assistant: The export is there."#
        );
    }

    #[test]
    fn a_failed_call_has_its_error_and_one_that_was_denied_or_cut_off_says_that_it_has_no_result() {
        let input = |command: &str| json!({"command": command});
        let (failure, mut failed) = called("PostToolUseFailure", "1", "Bash", &input("cargo test"));
        failed["error"] = json!("Exit code 101\n1 failed");

        let digest = log(&[
            prompt("Test it"),
            called("PreToolUse", "1", "Bash", &input("cargo test")),
            called("PreToolUse", "2", "Bash", &input("cargo publish")),
            (failure, failed),
            called(
                "PreToolUse",
                "3",
                "AskUserQuestion",
                &json!({"questions": ["Which?"]}),
            ),
            end(),
        ]);

        assert_eq!(
            digest.unwrap(),
            r#"User: Test it
Bash: cargo test [failed: Exit code 101
1 failed]
Bash: cargo publish [no result: denied, interrupted or cut off]
Asked the user: ["Which?"] [no result: denied, interrupted or cut off]
[the session ended here, in the middle of the turn]"#
        );
    }

    #[test]
    fn a_result_whose_call_came_before_the_events_is_a_line_of_its_own() {
        let [_, result] = command("1", "cargo test", "ok", "");

        let digest = log(&[result, ("PreCompact", json!({"trigger": "auto"}))]);

        assert_eq!(
            digest.unwrap(),
            "Bash: cargo test\n  printed: ok\n[the session was compacted here]"
        );
    }

    #[test]
    fn a_command_whose_output_was_not_kept_says_nothing_about_it() {
        let input = json!({"command": "cargo test"});

        let digest = log(&[called("PostToolUse", "1", "Bash", &input), stop("Done")]);

        assert_eq!(digest.unwrap(), "Bash: cargo test\nAssistant: Done");
    }

    #[test]
    fn a_subagent_is_only_what_it_reported() {
        let of_agent = |(hook, mut payload): (&'static str, Value)| {
            payload["agent_id"] = json!("a1");
            payload["agent_type"] = json!("Explore");
            (hook, payload)
        };
        let [call, result] = command("2", "ls", "README.md", "").map(of_agent);
        let (_, report) = stop("There is one file.");
        let input = json!({"prompt": "List the files"});

        let digest = log(&[
            prompt("Look around"),
            called("PreToolUse", "1", "Agent", &input),
            of_agent(("SubagentStart", json!({}))),
            call,
            result,
            of_agent(("SubagentStop", report)),
            called("PostToolUse", "1", "Agent", &input),
            end(),
        ]);

        assert_eq!(
            digest.unwrap(),
            r#"User: Look around
Agent: {"prompt":"List the files"}
Subagent Explore reported: There is one file.
[the session ended here, in the middle of the turn]"#
        );
    }

    #[test]
    fn a_long_text_keeps_two_thirds_of_its_limit_from_its_start_and_the_rest_from_its_end() {
        let long = format!("{}{}{}", "a".repeat(200), "b".repeat(50), "c".repeat(100));
        let input = json!({"command": long});

        let digest = log(&[called("PostToolUse", "1", "Bash", &input), stop("Done")]);

        assert_eq!(
            digest.unwrap(),
            format!(
                "Bash: {} […50 characters left out…] {}\nAssistant: Done",
                "a".repeat(200),
                "c".repeat(100)
            )
        );
    }

    #[test]
    fn there_is_no_digest_when_nothing_was_asked_done_or_answered() {
        let start = ("SessionStart", json!({"source": "startup"}));
        let summary_of_compaction = (
            "SubagentStop",
            json!({"agent_id": "a1", "agent_type": "", "last_assistant_message": "<summary>"}),
        );
        let compact = ("PreCompact", json!({"trigger": "manual"}));

        let digests = [
            log(&[]),
            log(&[start.clone(), end()]),
            log(&[summary_of_compaction.clone(), start.clone(), end()]),
            log(&[summary_of_compaction, start, compact]),
        ];

        assert_eq!(digests, [None, None, None, None]);
    }

    #[test]
    fn a_digest_over_its_limit_in_bytes_keeps_the_first_prompt_and_the_newest_lines() {
        let output = "ą".repeat(1_000);
        let mut events = vec![stop("Before the first prompt"), prompt("Do it all")];
        for n in 0..200 {
            events.extend(command(&n.to_string(), &format!("step {n}"), &output, ""));
        }
        events.push(stop("Done"));

        let digest = log(&events).unwrap();

        let lines: Vec<&str> = digest.lines().collect();
        assert!(
            digest.len() <= LIMIT && digest.len() > LIMIT - 2_100,
            "{}",
            digest.len()
        );
        assert_eq!(
            lines[..3],
            [
                "User: Do it all",
                "[103 earlier steps left out]",
                "Bash: step 102"
            ]
        );
        assert!(
            digest.ends_with("\nAssistant: Done"),
            "{}",
            lines[lines.len() - 1]
        );
    }

    #[test]
    fn a_digest_over_its_limit_whose_first_prompt_is_among_the_newest_lines_has_it_once() {
        let output = "a".repeat(1_000);
        let mut events = Vec::new();
        for n in 0..250 {
            events.extend(command(&n.to_string(), "step", &output, ""));
        }
        events.extend([prompt("And now?"), stop("Done")]);

        let digest = log(&events).unwrap();

        assert!(digest.starts_with("[5"), "{}", &digest[..40]);
        assert!(digest.ends_with("\nUser: And now?\nAssistant: Done"));
        assert_eq!(digest.matches("User: And now?").count(), 1);
    }

    #[test]
    fn a_path_is_relative_to_its_directory_and_the_directory_itself_is_a_dot() {
        let text = "Run it in /data/clones/01K, not in /data, and read /data/clones/01K/spool";

        assert_eq!(
            relative(text, "/data/clones/01K"),
            "Run it in ., not in /data, and read spool"
        );
    }
}
