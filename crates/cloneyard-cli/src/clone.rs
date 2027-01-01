use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::bail;
use cloneyard_api::clone::{
    self, Events, EventsParams, Handle, HandleParams, HookEvent, List, Mode, Remove, RemoveParams,
    Run, RunParams, SendParams, Show, State, Stop, Usage,
};
use cloneyard_api::handoff::{self, Handoff, Item};
use cloneyard_scan::text::{self, plain};

use crate::output::{cost, table, tokens};
use crate::{connection, output, report};

// The daemon waits up to 60 s for the handoff the clone starts from, and the checkout of a large repo takes a while.
const RUN_TIMEOUT: Duration = Duration::from_secs(180);

// Longer than the daemon gives a clone between SIGTERM and SIGKILL.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

// The daemon may first end a process that no longer takes a message.
const SEND_TIMEOUT: Duration = STOP_TIMEOUT;

// The daemon gives each of its three looks for work 60 s, which only a stuck git takes, and then deletes the files.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(240);

/// How many of a clone's last events `cy clone show` prints.
const LAST_EVENTS: u32 = 10;

/// Starts a clone and prints its handle, and on stderr whose handoff it starts from; a clone that could not start fails with its reason.
pub(crate) fn run(
    project: String,
    repo: Option<String>,
    account: Option<String>,
    from: Option<Handle>,
    interactive: bool,
    prompt: Option<String>,
) -> anyhow::Result<()> {
    let params = RunParams {
        project,
        repo,
        account,
        mode: if interactive {
            Mode::Interactive
        } else {
            Mode::Headless
        },
        prompt,
        from,
    };
    let clone = connection::with_client_within(RUN_TIMEOUT, async |client| {
        Ok(client.request::<Run>(params).await?)
    })?;
    output::line(clone.handle)?;
    if clone.state == State::Error {
        bail!(
            "clone {} did not start: {}",
            clone.handle,
            clone.reason.as_deref().unwrap_or("no reason given")
        );
    }
    if let Some(from) = clone.from {
        output::note(format_args!("starts from the handoff of {from}"));
    }
    Ok(())
}

/// Sends a clone its next message and prints its state and handle; a clone that could not start again fails with its reason.
pub(crate) fn send(handle: Handle, message: String) -> anyhow::Result<()> {
    let params = SendParams { handle, message };
    let clone = connection::with_client_within(SEND_TIMEOUT, async |client| {
        Ok(client.request::<clone::Send>(params).await?)
    })?;
    if clone.state == State::Error {
        bail!(
            "clone {} did not take the message: {}",
            clone.handle,
            clone.reason.as_deref().unwrap_or("no reason given")
        );
    }
    output::line(format_args!("{} {}", clone.state, clone.handle))?;
    Ok(())
}

pub(crate) fn list() -> anyhow::Result<()> {
    let clones =
        connection::with_client(async |client| Ok(client.request::<List>(()).await?))?.clones;
    let rows: Vec<Vec<String>> = clones
        .iter()
        .map(|clone| {
            let mut row = vec![
                clone.handle.to_string(),
                clone.project.clone(),
                clone.repo.clone(),
                clone.account.clone(),
                clone.mode.to_string(),
                clone.state.to_string(),
            ];
            row.extend(usage_cells(&clone.usage));
            if clone.unsandboxed {
                row.push("unsandboxed".to_owned());
            }
            row
        })
        .collect();
    for line in table(&rows, 6..10) {
        output::line(line)?;
    }
    Ok(())
}

/// The input, output and cache tokens of `usage`, and its cost.
fn usage_cells(usage: &Usage) -> [String; 4] {
    [
        format!("{} in", tokens(usage.input_tokens)),
        format!("{} out", tokens(usage.output_tokens)),
        format!(
            "{} cache",
            tokens(
                usage
                    .cache_read_tokens
                    .saturating_add(usage.cache_creation_tokens)
            )
        ),
        cost(usage.cost_usd_micros),
    ]
}

pub(crate) fn show(handle: Handle) -> anyhow::Result<()> {
    let (clone, handoff, events) = connection::with_client(async |client| {
        let clone = client.request::<Show>(HandleParams { handle }).await?;
        let params = HandleParams { handle };
        let handoff = client.request::<clone::Handoff>(params).await?.handoff;
        let params = EventsParams {
            handle,
            limit: LAST_EVENTS,
        };
        let events = client.request::<Events>(params).await?.events;
        Ok((clone, handoff, events))
    })?;
    let mut lines = clone_lines(clone);
    lines.extend(handoff.map_or_default(handoff_lines));
    lines.extend(event_lines(&events, now()));
    for (key, value) in lines {
        output::line(format_args!("{key:8}  {value}"))?;
    }
    Ok(())
}

/// A line for each thing the clone is or has, two for each of its sessions.
fn clone_lines(clone: clone::Clone) -> Vec<(&'static str, String)> {
    let mut lines = vec![
        ("handle", clone.handle.to_string()),
        ("id", clone.id.to_string()),
        ("project", clone.project),
        ("repo", clone.repo),
        ("account", clone.account),
        ("mode", clone.mode.to_string()),
        ("state", clone.state.to_string()),
    ];
    lines.extend(clone.reason.map(|reason| ("reason", plain(&reason))));
    lines.push((
        "sandbox",
        if clone.unsandboxed { "off" } else { "on" }.to_owned(),
    ));
    lines.push(("branch", clone.branch));
    lines.push(("checkout", clone.checkout));
    for session in clone.sessions {
        lines.push(("session", plain(&session.provider_id)));
        lines.push(("usage", usage_cells(&session.usage).join("  ")));
    }
    lines.extend(clone.from.map(|from| ("from", from.to_string())));
    lines
}

/// A line on when the clone handed off, or why it didn't, and one for each item, with the clone that left it when it was an earlier one.
fn handoff_lines(handoff: Handoff) -> Vec<(&'static str, String)> {
    let about = match handoff.state {
        handoff::State::Due => "being written".to_owned(),
        handoff::State::Failed => format!(
            "failed: {}",
            handoff.reason.as_deref().unwrap_or("no reason given")
        ),
        handoff::State::Written => format!(
            "{}, its session {}",
            time(handoff.at),
            if handoff.compacted {
                "compacted"
            } else {
                "ended"
            }
        ),
    };
    let mut lines = vec![("handoff", about)];
    lines.extend(handoff.done.into_iter().map(|item| ("done", item)));
    for (key, items) in [
        ("progress", handoff.in_progress),
        ("next", handoff.next_steps),
        ("question", handoff.open_questions),
    ] {
        lines.extend(items.into_iter().map(|Item { text, from }| {
            let item = match from {
                Some(clone) => format!("{text} ({clone})"),
                None => text,
            };
            (key, item)
        }));
    }
    lines
}

/// A time in milliseconds since the Unix epoch, to the minute.
fn time(millis: i64) -> String {
    let minutes = millis.div_euclid(60_000).rem_euclid(24 * 60);
    format!(
        "{} {:02}:{:02} UTC",
        text::date(millis),
        minutes / 60,
        minutes % 60
    )
}

/// A line for each event, with its hook, its tool and how long ago it ran as of `now`, in milliseconds since the Unix epoch.
fn event_lines(events: &[HookEvent], now: i64) -> Vec<(&'static str, String)> {
    let labels: Vec<String> = events
        .iter()
        .map(|event| match &event.tool {
            Some(tool) => plain(&format!("{} {tool}", event.hook)),
            None => event.hook.clone(),
        })
        .collect();
    let width = labels
        .iter()
        .map(|label| label.chars().count())
        .max()
        .unwrap_or_default();
    events
        .iter()
        .zip(labels)
        .map(|(event, label)| {
            (
                "event",
                format!("{label:width$}  {} ago", age(now - event.at)),
            )
        })
        .collect()
}

fn age(millis: i64) -> String {
    let seconds = millis.max(0) / 1000;
    match seconds {
        ..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..172_800 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

pub(crate) fn stop(handle: Handle) -> anyhow::Result<()> {
    let clone = connection::with_client_within(STOP_TIMEOUT, async |client| {
        Ok(client.request::<Stop>(HandleParams { handle }).await?)
    })?;
    output::line(format_args!("{} {}", clone.state, clone.handle))?;
    Ok(())
}

/// Removes the clones one after another, the next one also when one is refused, and fails when one was.
pub(crate) fn remove(handles: Vec<Handle>, force: bool) -> ExitCode {
    let mut code = ExitCode::SUCCESS;
    for handle in handles {
        let removed = connection::with_client_within(REMOVE_TIMEOUT, async |client| {
            Ok(client
                .request::<Remove>(RemoveParams { handle, force })
                .await?)
        })
        .and_then(|()| Ok(output::line(format_args!("removed {handle}"))?));
        if let Err(error) = removed {
            code = report(Err(error));
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use cloneyard_api::clone::{self, Handle, HookEvent, Mode, Session, Usage};
    use cloneyard_api::handoff::{Handoff, Item, State};
    use ulid::Ulid;

    use super::{clone_lines, event_lines, handoff_lines, usage_cells};

    fn event(hook: &str, tool: Option<&str>, at: i64) -> HookEvent {
        HookEvent {
            id: Ulid::generate(),
            at,
            session: "2f6c".to_owned(),
            hook: hook.to_owned(),
            tool: tool.map(str::to_owned),
        }
    }

    #[test]
    fn a_clone_shows_its_reason_and_the_ids_of_its_sessions_without_control_characters() {
        let clone = clone::Clone {
            id: Ulid::generate(),
            handle: Handle::new(1),
            project: "app".to_owned(),
            repo: "app".to_owned(),
            account: "personal".to_owned(),
            mode: Mode::Headless,
            state: clone::State::Error,
            reason: Some("boom \u{1b}[31mred\u{7}".to_owned()),
            branch: "cloneyard/ct-0001".to_owned(),
            checkout: "/data/clones/x/checkout".to_owned(),
            unsandboxed: false,
            from: None,
            sessions: vec![Session {
                id: Ulid::generate(),
                provider_id: "2f6c\u{1b}]0;planted\u{7}\nsandbox".to_owned(),
                usage: Usage::default(),
            }],
            usage: Usage::default(),
        };

        let shown: Vec<(&str, String)> = clone_lines(clone)
            .into_iter()
            .filter(|(key, _)| ["reason", "session"].contains(key))
            .collect();

        assert_eq!(
            shown,
            [
                ("reason", "boom [31mred".to_owned()),
                ("session", "2f6c ]0;planted sandbox".to_owned()),
            ]
        );
    }

    #[test]
    fn an_event_line_has_the_hook_its_tool_and_its_age_aligned() {
        let now = 1_000_000_000;
        let events = [
            event("UserPromptSubmit", None, now - 3 * 86_400_000),
            event("PreToolUse", Some("Bash"), now - 5 * 3_600_000),
            event("PostToolUse", Some("Bash"), now - 125_000),
            event("Stop", None, now - 999),
            event("SessionEnd", None, now + 2000),
        ];

        let lines: Vec<String> = event_lines(&events, now)
            .into_iter()
            .map(|(key, value)| format!("{key}  {value}"))
            .collect();

        assert_eq!(
            lines,
            [
                "event  UserPromptSubmit  3d ago",
                "event  PreToolUse Bash   5h ago",
                "event  PostToolUse Bash  2m ago",
                "event  Stop              0s ago",
                "event  SessionEnd        0s ago",
            ]
        );
    }

    #[test]
    fn an_event_line_shows_its_tool_without_control_characters() {
        let events = [
            event("PreToolUse", Some("\u{1b}[31mBash\u{7}\nevent"), 0),
            event("Stop", None, 0),
        ];

        assert_eq!(
            event_lines(&events, 0),
            [
                ("event", "PreToolUse [31mBash event  0s ago".to_owned()),
                ("event", "Stop                       0s ago".to_owned()),
            ]
        );
    }

    fn handoff(state: State) -> Handoff {
        Handoff {
            id: Ulid::generate(),
            session: "2f6c".to_owned(),
            at: 1_798_225_259_999,
            compacted: false,
            state,
            reason: None,
            cost_usd_micros: None,
            done: Vec::new(),
            in_progress: Vec::new(),
            next_steps: Vec::new(),
            open_questions: Vec::new(),
        }
    }

    fn item(text: &str, from: Option<u32>) -> Item {
        Item {
            text: text.to_owned(),
            from: from.map(Handle::new),
        }
    }

    #[test]
    fn a_written_handoff_shows_its_time_and_a_line_per_item_with_the_earlier_clone_that_left_it() {
        let lines = handoff_lines(Handoff {
            done: vec![
                "Added the export.".to_owned(),
                "Fixed the tests.".to_owned(),
            ],
            in_progress: vec![item("The docs lack the export.", None)],
            next_steps: vec![
                item("Make JSON the default.", Some(1)),
                item("Remove to_csv.", None),
            ],
            open_questions: vec![item("Do the amounts stay strings?", Some(1))],
            ..handoff(State::Written)
        });

        assert_eq!(
            lines,
            [
                ("handoff", "2026-12-25 19:00 UTC, its session ended"),
                ("done", "Added the export."),
                ("done", "Fixed the tests."),
                ("progress", "The docs lack the export."),
                ("next", "Make JSON the default. (CT-0001)"),
                ("next", "Remove to_csv."),
                ("question", "Do the amounts stay strings? (CT-0001)"),
            ]
            .map(|(key, value)| (key, value.to_owned()))
        );
    }

    #[test]
    fn a_handoff_shows_that_it_is_being_written_why_it_failed_or_that_the_session_compacted() {
        let compacted = Handoff {
            compacted: true,
            ..handoff(State::Written)
        };
        let failed = Handoff {
            reason: Some("claude gave no answer within 60 s".to_owned()),
            ..handoff(State::Failed)
        };

        let shown = [handoff(State::Due), failed, compacted].map(handoff_lines);

        assert_eq!(
            shown,
            [
                "being written",
                "failed: claude gave no answer within 60 s",
                "2026-12-25 19:00 UTC, its session compacted",
            ]
            .map(|about| [("handoff", about.to_owned())])
        );
    }

    #[test]
    fn the_usage_adds_the_cache_tokens_read_and_written() {
        let usage = Usage {
            input_tokens: 2,
            output_tokens: 10,
            cache_read_tokens: 4848,
            cache_creation_tokens: 29335,
            cost_usd_micros: 6704,
        };

        assert_eq!(
            usage_cells(&usage),
            ["2 in", "10 out", "34.2k cache", "$0.0067"]
        );
    }

    #[test]
    fn the_cache_tokens_add_up_to_the_largest_number_at_most() {
        let usage = Usage {
            cache_read_tokens: u64::MAX,
            cache_creation_tokens: 1,
            ..Usage::default()
        };

        assert_eq!(usage_cells(&usage)[2], "18446744073709.5M cache");
    }
}
