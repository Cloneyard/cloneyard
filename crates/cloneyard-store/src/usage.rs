use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context as _, bail};
use cloneyard_api::clone::Usage;
use cloneyard_api::usage::{ProjectUsage, ToolUsage};
use ulid::Ulid;

use crate::clone::{USAGE, sums, usage};
use crate::store::Store;

/// The milliseconds of a day.
pub(crate) const DAY: i64 = 86_400_000;

/// The SQL of a project's name, which is that from before when it is removed.
const PROJECT: &str = "COALESCE(project.removed_name, project.name)";

/// One tool call with what the counts need of it.
struct Call {
    session: String,
    tool: String,
    command: Option<String>,
    path: Option<String>,
    checkout: String,
    failed: bool,
    denied: bool,
    result_bytes: Option<i64>,
}

/// The row of a call: its tool and the start of its command or its path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Row {
    tool: String,
    command: Option<String>,
    path: Option<String>,
}

#[derive(Default)]
struct Tally {
    calls: u64,
    sized: u64,
    result_bytes: u64,
    errors: u64,
    retries: u64,
    denials: u64,
}

impl Store {
    /// What the projects of node `node_id` used at or after `since`, in milliseconds since the Unix epoch, or those named `project` alone when given; sorted by name, without those that used nothing. Removed projects count under the name they had, together with any other of that name. A day whose model requests are no longer kept counts whole.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn project_usage(
        &self,
        node_id: Ulid,
        since: i64,
        project: Option<String>,
    ) -> anyhow::Result<Vec<ProjectUsage>> {
        self.call(move |connection| {
            let columns = USAGE.join(", ");
            let mut statement = connection.prepare(&format!(
                "WITH used AS ( \
                     SELECT 'clone' AS kind, clone_id, at, {columns} FROM api_request \
                     UNION ALL \
                     SELECT 'clone', clone_id, (day + 1) * {DAY} - 1, {columns} FROM usage_day \
                     UNION ALL \
                     SELECT kind, clone_id, at, {columns} FROM own_turn \
                 ) \
                 SELECT {PROJECT} AS name, used.kind, {} FROM used \
                 JOIN clone ON clone.id = used.clone_id \
                 JOIN project ON project.id = clone.project_id \
                 WHERE clone.node_id = ?1 AND used.at >= ?2 \
                 AND (?3 IS NULL OR {PROJECT} = ?3) \
                 GROUP BY {PROJECT}, used.kind",
                sums("used")
            ))?;
            let sums = statement
                .query_map((node_id.to_string(), since, project), |row| {
                    let sums = [
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ];
                    Ok((row.get(0)?, row.get(1)?, sums))
                })?
                .collect::<rusqlite::Result<Vec<(String, String, _)>>>()?;
            let mut projects: BTreeMap<String, ProjectUsage> = BTreeMap::new();
            for (project, kind, sums) in sums {
                let used = projects
                    .entry(project)
                    .or_insert_with_key(|project| ProjectUsage {
                        project: project.clone(),
                        clones: Usage::default(),
                        handoffs: Usage::default(),
                        decisions: Usage::default(),
                    });
                let used = match kind.as_str() {
                    "clone" => &mut used.clones,
                    "handoff" => &mut used.handoffs,
                    "decisions" => &mut used.decisions,
                    _ => bail!("invalid kind {kind:?} of a turn"),
                };
                *used = usage(sums);
            }
            Ok(projects.into_values().collect())
        })
        .await
        .context("cannot sum up the usage of the projects")
    }

    /// The tool calls of the clones of node `node_id` that have a record at or after `since`, in milliseconds since the Unix epoch, of the projects that `project_usage` counts as `project` alone when given, per tool and command or path; sorted by the bytes of their results in total, most first.
    ///
    /// # Errors
    ///
    /// When the database can't be read.
    pub async fn tool_usage(
        &self,
        node_id: Ulid,
        since: i64,
        project: Option<String>,
    ) -> anyhow::Result<Vec<ToolUsage>> {
        self.call(move |connection| {
            // A record without a tool_use_id is a call of its own.
            let mut statement = connection.prepare(&format!(
                "WITH record AS ( \
                     SELECT clone_id, session_id, COALESCE(tool_use_id, 'result ' || seq) AS call, \
                     tool_name, at, success, result_size_bytes, 0 AS denied FROM tool_result \
                     WHERE at >= ?2 \
                     UNION ALL \
                     SELECT clone_id, session_id, COALESCE(tool_use_id, 'decision ' || seq), \
                     tool_name, at, NULL, NULL, decision = 'reject' FROM tool_decision \
                     WHERE at >= ?2 \
                 ), \
                 call AS ( \
                     SELECT clone_id, call, MIN(session_id) AS session_id, MIN(tool_name) AS tool_name, \
                     MIN(at) AS at, COALESCE(MAX(success = 0), 0) AS failed, \
                     MAX(result_size_bytes) AS result_bytes, MAX(denied) AS denied \
                     FROM record GROUP BY clone_id, call \
                 ) \
                 SELECT session.provider_id, COALESCE(hook.tool, call.tool_name), hook.command, \
                 hook.path, clone.checkout, call.failed, call.denied, call.result_bytes FROM call \
                 JOIN clone ON clone.id = call.clone_id \
                 JOIN session ON session.id = call.session_id \
                 LEFT JOIN hook_event AS hook ON hook.seq = ( \
                     SELECT seq FROM hook_event \
                     WHERE clone_id = call.clone_id AND tool_use_id = call.call \
                     ORDER BY seq LIMIT 1 \
                 ) \
                 WHERE clone.node_id = ?1 AND (?3 IS NULL OR clone.project_id IN \
                     (SELECT id FROM project WHERE {PROJECT} = ?3)) \
                 ORDER BY call.session_id, call.at, call.call"
            ))?;
            let calls = statement
                .query_map(
                    (node_id.to_string(), since, project),
                    |row| {
                        Ok(Call {
                            session: row.get(0)?,
                            tool: row.get(1)?,
                            command: row.get(2)?,
                            path: row.get(3)?,
                            checkout: row.get(4)?,
                            failed: row.get(5)?,
                            denied: row.get(6)?,
                            result_bytes: row.get(7)?,
                        })
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(tally(calls))
        })
        .await
        .context("cannot count the tool calls")
    }

    /// Whether a project is named `name`, or was when it was removed.
    ///
    /// # Errors
    ///
    /// When the database can't be read.
    pub async fn has_had_project(&self, name: &str) -> anyhow::Result<bool> {
        let context = format!("cannot look for project {name}");
        let name = name.to_owned();
        self.call(move |connection| {
            Ok(connection.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM project WHERE {PROJECT} = ?1)"),
                [name],
                |row| row.get(0),
            )?)
        })
        .await
        .context(context)
    }
}

/// Counts `calls`, which come in the order they ran within each session.
fn tally(calls: Vec<Call>) -> Vec<ToolUsage> {
    let mut rows: HashMap<Row, Tally> = HashMap::new();
    let mut failed_last: HashMap<(String, Row), bool> = HashMap::new();
    for call in calls {
        let row = Row {
            tool: call.tool,
            command: call.command.as_deref().and_then(command_start),
            path: call
                .path
                .as_deref()
                .map(|path| in_checkout(path, &call.checkout)),
        };
        let error = call.failed && !call.denied;
        let failed_before = failed_last.insert((call.session, row.clone()), error);
        let tally = rows.entry(row).or_default();
        tally.calls += 1;
        tally.errors += u64::from(error);
        tally.denials += u64::from(call.denied);
        tally.retries += u64::from(failed_before == Some(true));
        if let Some(bytes) = call
            .result_bytes
            .and_then(|bytes| u64::try_from(bytes).ok())
        {
            tally.sized += 1;
            tally.result_bytes = tally.result_bytes.saturating_add(bytes);
        }
    }
    let mut rows: Vec<(Row, Tally)> = rows.into_iter().collect();
    rows.sort_by(|(row, tally), (other_row, other)| {
        other
            .result_bytes
            .cmp(&tally.result_bytes)
            .then_with(|| row.cmp(other_row))
    });
    rows.into_iter()
        .map(|(row, tally)| ToolUsage {
            tool: row.tool,
            command: row.command,
            path: row.path,
            calls: tally.calls,
            average_result_tokens: (tally.sized > 0)
                .then(|| tally.result_bytes.saturating_add(2 * tally.sized) / (4 * tally.sized)),
            errors: tally.errors,
            retries: tally.retries,
            denials: tally.denials,
        })
        .collect()
}

/// The program of `command` and its first argument unless that is an option or a path, after leading `NAME=value` words and `cd <dir> &&`.
fn command_start(command: &str) -> Option<String> {
    let words: Vec<&str> = command.split_whitespace().collect();
    let mut rest = words.as_slice();
    loop {
        while let [word, tail @ ..] = rest
            && is_assignment(word)
        {
            rest = tail;
        }
        match rest {
            ["cd", _, "&&", tail @ ..] => rest = tail,
            _ => break,
        }
    }
    let (program, arguments) = rest.split_first()?;
    Some(match arguments.first() {
        Some(argument) if is_subcommand(argument) => format!("{program} {argument}"),
        _ => (*program).to_owned(),
    })
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
            && name
                .chars()
                .all(|char| char.is_ascii_alphanumeric() || char == '_')
    })
}

fn is_subcommand(word: &str) -> bool {
    !word.starts_with('-')
        && word
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '-' || char == '_')
}

/// `path` relative to `checkout` when it lies inside it.
fn in_checkout(path: &str, checkout: &str) -> String {
    match Path::new(path).strip_prefix(checkout) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".to_owned(),
        Ok(relative) => relative.display().to_string(),
        Err(_) => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use cloneyard_api::clone::{Clone, State, Usage};
    use cloneyard_api::handoff;
    use cloneyard_api::usage::{ProjectUsage, ToolUsage};
    use tempfile::TempDir;
    use ulid::Ulid;

    use self::Outcome::{Denied, Failed, Ran};
    use super::{DAY, command_start, in_checkout};
    use crate::clone::tests::{Fixture, add, fixture};
    use crate::hook::tests::{add_event, event};
    use crate::removal::tests::{Shop, remove_shop, remove_web, removed_clone, shop};
    use crate::store::tests::{new_repo, open, open_at, sql};
    use crate::{
        ApiRequest, HandoffEnd, HandoffsOf, NewHookEvent, NewTelemetry, Proposal, SearchEnd, Store,
        TelemetryEvent, ToolDecision, ToolResult,
    };

    const T: i64 = 1_764_000_000_000;

    /// What a tool call's hook says it is about.
    enum Target {
        Command(String),
        Path(String),
        Nothing,
        NoHook,
    }

    enum Outcome {
        Ran(Option<i64>),
        Failed(i64),
        Denied,
    }

    fn bash(command: &str) -> (&'static str, Target) {
        ("Bash", Target::Command(command.to_owned()))
    }

    fn read(path: &str) -> (&'static str, Target) {
        ("Read", Target::Path(path.to_owned()))
    }

    /// Adds a call that clone `clone` makes in session `session` at `T + offset`, with its `PreToolUse` hook unless the target says it has none.
    async fn call(
        store: &Store,
        clone: &Clone,
        (session, offset): (&str, i64),
        (tool, target): (&str, Target),
        outcome: Outcome,
    ) {
        let at = T + offset;
        let id = format!("toolu_{at}");
        let (command, path) = match &target {
            Target::Command(command) => (Some(command.clone()), None),
            Target::Path(path) => (None, Some(path.clone())),
            Target::Nothing | Target::NoHook => (None, None),
        };
        if !matches!(target, Target::NoHook) {
            add_event(
                store,
                NewHookEvent {
                    clone_id: clone.id,
                    session: session.to_owned(),
                    hook: "PreToolUse".to_owned(),
                    tool: Some(tool.to_owned()),
                    tool_use_id: Some(id.clone()),
                    command,
                    path,
                    at,
                    file: id.clone(),
                    payload: "{}".to_owned(),
                    state: None,
                    hands_off: false,
                },
            )
            .await
            .unwrap();
        }
        let record = |at, event| NewTelemetry {
            session: session.to_owned(),
            at,
            event,
        };
        let decision = |decision: &str| {
            TelemetryEvent::ToolDecision(ToolDecision {
                tool_use_id: Some(id.clone()),
                tool_name: tool.to_owned(),
                decision: decision.to_owned(),
                source: Some("config".to_owned()),
            })
        };
        let result = |success, bytes| {
            TelemetryEvent::ToolResult(ToolResult {
                tool_use_id: Some(id.clone()),
                tool_name: tool.to_owned(),
                success,
                duration_ms: Some(5),
                error_type: None,
                input_size_bytes: Some(20),
                result_size_bytes: bytes,
            })
        };
        let records = match outcome {
            Outcome::Ran(bytes) => vec![
                record(at, decision("accept")),
                record(at + 1, result(true, bytes)),
            ],
            Outcome::Failed(bytes) => vec![
                record(at, decision("accept")),
                record(at + 1, result(false, Some(bytes))),
            ],
            Outcome::Denied => vec![record(at, decision("reject"))],
        };
        assert_eq!(store.add_telemetry(clone.id, records).await.unwrap(), []);
    }

    fn row(
        (tool, command, path): (&str, Option<&str>, Option<&str>),
        calls: u64,
        average_result_tokens: Option<u64>,
        [errors, retries, denials]: [u64; 3],
    ) -> ToolUsage {
        ToolUsage {
            tool: tool.to_owned(),
            command: command.map(str::to_owned),
            path: path.map(str::to_owned),
            calls,
            average_result_tokens,
            errors,
            retries,
            denials,
        }
    }

    #[tokio::test]
    async fn counts_the_calls_per_tool_and_target_as_by_hand() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let first = add(&store, &fixture, "a1").await;
        let second = add(&store, &fixture, "b1").await;
        let readme = [&first, &second].map(|clone| format!("{}/README.md", clone.checkout));
        let cd_and_test = format!("cd {} && A=1 cargo test -p api", first.checkout);
        for (clone, at, tool, outcome) in [
            (&first, ("a1", 0), bash("gh api repos/a/b"), Failed(400)),
            (&first, ("a1", 10), read(&readme[0]), Ran(Some(4000))),
            (
                &first,
                ("a1", 20),
                bash("gh api repos/a/b --jq .x"),
                Ran(Some(2000)),
            ),
            (&first, ("a1", 30), bash("rm -rf target"), Denied),
            (&first, ("a1", 40), bash("rm -rf target"), Denied),
            (&first, ("a1", 50), bash(&cd_and_test), Failed(1000)),
            (
                &first,
                ("a2", 60),
                bash("cargo test --locked"),
                Ran(Some(3000)),
            ),
            (
                &first,
                ("a2", 70),
                ("TodoWrite", Target::Nothing),
                Ran(None),
            ),
            (&first, ("a2", 80), ("Bash", Target::NoHook), Ran(Some(100))),
            (&second, ("b1", 90), read(&readme[1]), Ran(Some(2000))),
            (&second, ("b1", 100), read("/home/me/notes.md"), Failed(80)),
            (&second, ("b1", 110), bash("cargo test"), Failed(500)),
            (&second, ("b1", 120), bash("cargo build"), Ran(Some(10))),
            (&second, ("b1", 130), bash("cargo test"), Ran(Some(700))),
        ] {
            call(&store, clone, at, tool, outcome).await;
        }

        let counted = store.tool_usage(fixture.node, T, None).await.unwrap();

        assert_eq!(
            counted,
            [
                row(("Read", None, Some("README.md")), 2, Some(750), [0, 0, 0]),
                row(("Bash", Some("cargo test"), None), 4, Some(325), [2, 1, 0]),
                row(("Bash", Some("gh api"), None), 2, Some(300), [1, 1, 0]),
                row(("Bash", None, None), 1, Some(25), [0, 0, 0]),
                row(
                    ("Read", None, Some("/home/me/notes.md")),
                    1,
                    Some(20),
                    [1, 0, 0]
                ),
                row(("Bash", Some("cargo build"), None), 1, Some(3), [0, 0, 0]),
                row(("Bash", Some("rm"), None), 2, None, [0, 0, 2]),
                row(("TodoWrite", None, None), 1, None, [0, 0, 0]),
            ]
        );
    }

    #[tokio::test]
    async fn leaves_out_the_calls_before_the_period_and_those_of_other_projects() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let app = fixture(&store).await;
        let web = store
            .add_project(app.node, "web", Some(new_repo("/code/web")))
            .await
            .unwrap()
            .unwrap();
        let web = Fixture {
            project: web.id,
            repo: web.repos[0].id,
            ..app
        };
        let old = add(&store, &app, "app").await;
        let other = add(&store, &web, "web").await;
        call(&store, &old, ("app", -2), bash("cargo test"), Ran(Some(40))).await;
        call(&store, &old, ("app", 0), bash("cargo test"), Ran(Some(80))).await;
        call(
            &store,
            &other,
            ("web", 0),
            bash("cargo test"),
            Ran(Some(400)),
        )
        .await;

        let in_app = store
            .tool_usage(app.node, T, Some("app".to_owned()))
            .await
            .unwrap();
        let everywhere = store.tool_usage(app.node, T - 2, None).await.unwrap();

        let cargo_test = ("Bash", Some("cargo test"), None);
        assert_eq!(in_app, [row(cargo_test, 1, Some(20), [0, 0, 0])]);
        assert_eq!(everywhere, [row(cargo_test, 3, Some(43), [0, 0, 0])]);
    }

    /// The usage of a request or a turn, each count another multiple of `count`.
    fn used(count: u64) -> Usage {
        Usage {
            input_tokens: count,
            output_tokens: 2 * count,
            cache_read_tokens: 3 * count,
            cache_creation_tokens: 4 * count,
            cost_usd_micros: 5 * count,
        }
    }

    async fn request(store: &Store, clone: &Clone, at: i64, count: i64) {
        let request = NewTelemetry {
            session: clone.sessions[0].provider_id.clone(),
            at,
            event: TelemetryEvent::ApiRequest(ApiRequest {
                request_id: Some(format!("req_{at}_{count}")),
                model: None,
                input_tokens: count,
                output_tokens: 2 * count,
                cache_read_tokens: 3 * count,
                cache_creation_tokens: 4 * count,
                cost_usd_micros: 5 * count,
                duration_ms: None,
            }),
        };
        let refused = store.add_telemetry(clone.id, vec![request]).await.unwrap();
        assert_eq!(refused, []);
    }

    /// Ends a session of `clone` whose handoff fails after a turn that used `count`.
    async fn fail_to_hand_off(store: &Store, node: Ulid, clone: &Clone, count: u64) {
        let mut event = event(
            clone,
            &clone.sessions[0].provider_id,
            "SessionEnd",
            &count.to_string(),
        );
        event.hands_off = true;
        add_event(store, event).await.unwrap();
        let due = store.due_handoff(node).await.unwrap().unwrap();
        let failed = HandoffEnd::Failed {
            reason: "no answer".to_owned(),
        };
        store
            .end_handoff(due.id, failed, used(count))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn sums_up_a_projects_clones_and_their_handoffs_apart_within_the_period_and_the_node() {
        let dir = TempDir::new().unwrap();
        let now = Arc::new(AtomicI64::new(T));
        let store = open_at(&dir, &now).await;
        let app = fixture(&store).await;
        let api = store
            .add_project(app.node, "api", Some(new_repo("/code/api")))
            .await
            .unwrap()
            .unwrap();
        let api = Fixture {
            project: api.id,
            repo: api.repos[0].id,
            ..app
        };
        let [first, second] = [add(&store, &app, "s1").await, add(&store, &app, "s2").await];
        let other = add(&store, &api, "s3").await;
        for (clone, at, count) in [
            (&first, T - 1, 1),
            (&first, T, 10),
            (&second, T + 1, 100),
            (&other, T, 1_000),
        ] {
            request(&store, clone, at, count).await;
        }
        for (clone, at, count) in [(&first, T - 1, 2), (&first, T, 20), (&second, T, 200)] {
            now.store(at, Ordering::SeqCst);
            fail_to_hand_off(&store, app.node, clone, count).await;
        }

        let every = store.project_usage(app.node, T, None).await.unwrap();
        let only_app = store
            .project_usage(app.node, T, Some("app".to_owned()))
            .await
            .unwrap();
        let later = store.project_usage(app.node, T + 2, None).await.unwrap();
        let elsewhere = store.project_usage(Ulid::generate(), T, None).await;

        let of = |project: &str, clones, handoffs| ProjectUsage {
            project: project.to_owned(),
            clones: used(clones),
            handoffs: used(handoffs),
            decisions: Usage::default(),
        };
        assert_eq!(every, [of("api", 1_000, 0), of("app", 110, 220)]);
        assert_eq!(only_app, [of("app", 110, 220)]);
        assert_eq!((later, elsewhere.unwrap()), (Vec::new(), Vec::new()));
    }

    /// Adds `count` to what clone `clone` used in day `day`, whose requests are no longer kept.
    fn add_day(dir: &TempDir, clone: &Clone, day: i64, count: i64) {
        sql(dir)
            .execute(
                "INSERT INTO usage_day (id, clone_id, session_id, day, input_tokens, output_tokens, \
                 cache_read_tokens, cache_creation_tokens, cost_usd_micros) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 2 * ?5, 3 * ?5, 4 * ?5, 5 * ?5)",
                (
                    Ulid::generate().to_string(),
                    clone.id.to_string(),
                    clone.sessions[0].id.to_string(),
                    day,
                    count,
                ),
            )
            .unwrap();
    }

    #[tokio::test]
    async fn a_day_without_its_requests_counts_for_its_session_and_whole_when_the_period_starts_in_it()
     {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let app = fixture(&store).await;
        let [both, days_only] = [add(&store, &app, "s1").await, add(&store, &app, "s2").await];
        let today = T / DAY;
        request(&store, &both, T, 1).await;
        for (clone, day, count) in [
            (&both, today - 40, 10),
            (&both, today - 40, 20),
            (&both, today - 41, 400),
            (&days_only, today - 40, 5_000),
        ] {
            add_day(&dir, clone, day, count);
        }
        let start = (today - 40) * DAY;

        let listed = store.clones(app.node).await.unwrap();
        let mut counted = Vec::new();
        for since in [start - 1, start, start + DAY - 1, start + DAY] {
            let projects = store.project_usage(app.node, since, None).await.unwrap();
            counted.push(projects[0].clones);
        }

        let clones: Vec<Usage> = listed.iter().map(|clone| clone.usage).collect();
        let sessions: Vec<Usage> = listed.iter().map(|clone| clone.sessions[0].usage).collect();
        assert_eq!(clones, [used(431), used(5_000)]);
        assert_eq!(sessions, clones);
        assert_eq!(counted, [used(5_431), used(5_031), used(5_031), used(1)]);
    }

    #[tokio::test]
    async fn a_search_for_decisions_that_was_tried_twice_counts_twice_each_at_its_own_time() {
        let dir = TempDir::new().unwrap();
        let now = Arc::new(AtomicI64::new(T));
        let store = open_at(&dir, &now).await;
        let app = fixture(&store).await;
        let clone = add(&store, &app, "s1").await;
        store
            .set_clone_state(clone.id, State::Done, None)
            .await
            .unwrap();
        fail_to_hand_off(&store, app.node, &clone, 0).await;
        let search = store.due_search(app.node).await.unwrap().unwrap().id;
        let failed = SearchEnd::Failed {
            reason: "no answer".to_owned(),
        };
        for (at, end, count) in [(T, failed, 3), (T + 1, SearchEnd::Done(Vec::new()), 30)] {
            now.store(at, Ordering::SeqCst);
            store.end_search(search, end, used(count)).await.unwrap();
        }

        let mut counted = Vec::new();
        for since in [T, T + 1] {
            let projects = store.project_usage(app.node, since, None).await.unwrap();
            counted.push(projects[0].decisions);
        }

        assert_eq!(counted, [used(33), used(30)]);
    }

    #[tokio::test]
    async fn a_removed_clone_keeps_its_usage_its_handoff_and_its_decisions() {
        let dir = TempDir::new().unwrap();
        let store = open_at(&dir, &Arc::new(AtomicI64::new(T))).await;
        let app = fixture(&store).await;
        let clone = add(&store, &app, "s1").await;
        request(&store, &clone, T, 10).await;
        call(&store, &clone, ("s1", 0), bash("cargo test"), Ran(Some(20))).await;
        fail_to_hand_off(&store, app.node, &clone, 200).await;
        store
            .propose_decision(Proposal {
                clone_id: clone.id,
                file: "1-decision.json".to_owned(),
                at: T,
                text: "Lists page by offset.".to_owned(),
                repo: None,
                supersedes: None,
            })
            .await
            .unwrap()
            .unwrap();
        store
            .set_clone_state(clone.id, State::Done, None)
            .await
            .unwrap();
        let kept = async || {
            (
                store.project_usage(app.node, T, None).await.unwrap(),
                store.tool_usage(app.node, T, None).await.unwrap(),
                store
                    .last_handoff(HandoffsOf::Clone(clone.id), &[handoff::State::Failed])
                    .await
                    .unwrap(),
                store.decisions(app.node, None, true).await.unwrap(),
            )
        };
        let before = kept().await;

        store.remove_clone(clone.id).await.unwrap().unwrap();

        assert_eq!((before.0.len(), before.1.len()), (1, 1));
        assert!(before.2.is_some());
        assert_eq!(before.3.as_ref().unwrap().decisions.len(), 1);
        assert_eq!(kept().await, before);
    }

    #[tokio::test]
    async fn a_removed_project_counts_as_before_and_together_with_a_new_one_of_its_name() {
        let dir = TempDir::new().unwrap();
        let Shop {
            store, api, web, ..
        } = shop(&dir).await;
        let clone = removed_clone(&store, &web, "s1").await;
        request(&store, &clone, T, 10).await;
        call(&store, &clone, ("s1", 0), bash("cargo test"), Ran(Some(40))).await;
        fail_to_hand_off(&store, web.node, &clone, 200).await;
        let count = async || {
            let mut counted = Vec::new();
            for project in [None, Some("shop".to_owned())] {
                let projects = store.project_usage(web.node, 0, project.clone()).await;
                let tools = store.tool_usage(web.node, 0, project).await;
                counted.push((projects.unwrap(), tools.unwrap()));
            }
            counted
        };
        let before = count().await;

        remove_web(&store).await;
        let without_the_repo = count().await;
        remove_shop(&store).await;
        let without_the_project = count().await;

        let ProjectUsage {
            clones, handoffs, ..
        } = before[1].0[0];
        assert_eq!((clones, handoffs), (used(10), used(200)));
        assert_eq!(before[1].1[0].calls, 1);
        assert_eq!([without_the_repo, without_the_project], [&before[..]; 2]);
        let again = store
            .add_project(web.node, "shop", Some(new_repo("/code/web")))
            .await
            .unwrap()
            .unwrap();
        let again = Fixture {
            project: again.id,
            repo: again.repos[0].id,
            ..api
        };
        let clone = add(&store, &again, "s2").await;
        request(&store, &clone, T, 5).await;
        call(&store, &clone, ("s2", 9), bash("cargo test"), Ran(Some(40))).await;
        for (projects, tools) in count().await {
            let [shop] = projects.as_slice() else {
                panic!("{projects:?}");
            };
            assert_eq!((shop.project.as_str(), shop.clones), ("shop", used(15)));
            assert_eq!((shop.handoffs, tools[0].calls), (used(200), 2));
        }
    }

    #[tokio::test]
    async fn knows_the_name_of_a_project_and_of_a_removed_one_but_not_its_id() {
        let dir = TempDir::new().unwrap();
        let Shop { store, web, .. } = shop(&dir).await;
        remove_shop(&store).await;

        let mut known = Vec::new();
        for name in ["blog", "shop", &web.project.to_string(), "crm"] {
            known.push(store.has_had_project(name).await.unwrap());
        }

        assert_eq!(known, [true, true, false, false]);
    }

    #[tokio::test]
    async fn result_sizes_out_of_range_in_the_database_stop_at_the_largest_number_or_count_as_none()
    {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "s").await;
        for (offset, command, bytes) in [
            (0, "make", i64::MAX),
            (10, "make", i64::MAX),
            (20, "make", i64::MAX),
            (30, "ls", -5),
        ] {
            call(
                &store,
                &clone,
                ("s", offset),
                bash(command),
                Ran(Some(bytes)),
            )
            .await;
        }

        let counted = store.tool_usage(fixture.node, T, None).await.unwrap();

        assert_eq!(
            counted,
            [
                row(
                    ("Bash", Some("make"), None),
                    3,
                    Some(u64::MAX / 12),
                    [0, 0, 0]
                ),
                row(("Bash", Some("ls"), None), 1, None, [0, 0, 0]),
            ]
        );
    }

    #[tokio::test]
    async fn a_projects_sums_out_of_range_stop_at_the_largest_number_or_count_as_none() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "s").await;
        for count in [1, 2] {
            request(&store, &clone, T, count).await;
        }
        sql(&dir)
            .execute(
                "UPDATE api_request SET input_tokens = ?1, output_tokens = -5",
                [i64::MAX],
            )
            .unwrap();

        let projects = store.project_usage(fixture.node, T, None).await.unwrap();

        let clones = Usage {
            input_tokens: i64::MAX.unsigned_abs(),
            output_tokens: 0,
            ..used(3)
        };
        assert_eq!(projects[0].clones, clones);
    }

    #[test]
    fn a_command_starts_with_its_program_and_a_first_argument_that_is_no_option_or_path() {
        let starts: Vec<Option<String>> = [
            "gh api repos/a/b --jq .x",
            "git status",
            "ls -la",
            "cat README.md",
            "./scripts/check-licence-direction",
            "UPDATE_SCHEMA=1 cargo test -p cloneyard-api",
            "cd /c && npm run build",
            "cd /c && A=1 _B=2 make all",
            "cd /c",
            "echo \"two words\"",
            "1A=1 ls",
            "A=1",
            "",
        ]
        .into_iter()
        .map(command_start)
        .collect();

        let some = |start: &str| Some(start.to_owned());
        assert_eq!(
            starts,
            [
                some("gh api"),
                some("git status"),
                some("ls"),
                some("cat"),
                some("./scripts/check-licence-direction"),
                some("cargo test"),
                some("npm run"),
                some("make all"),
                some("cd"),
                some("echo"),
                some("1A=1 ls"),
                None,
                None,
            ]
        );
    }

    #[test]
    fn a_path_in_the_checkout_is_relative_to_it_and_any_other_stays_as_it_is() {
        let paths = [
            "/c/x/README.md",
            "/c/x/src/lib.rs",
            "/c/x",
            "/c/xy/a.rs",
            "notes.md",
        ]
        .map(|path| in_checkout(path, "/c/x"));

        assert_eq!(
            paths,
            ["README.md", "src/lib.rs", ".", "/c/xy/a.rs", "notes.md"]
        );
    }
}
