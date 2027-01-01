use anyhow::Context as _;
use cloneyard_api::clone::{Handle, Usage};
use cloneyard_api::decision::{Decision, ListError, Number, SearchResult, Status, Unsearched};
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::{Value, json};
use ulid::Ulid;

use crate::decision::{New, Origin, insert, pick, projects_in_write, read};
use crate::own_turn::{Kind, add_own_turn};
use crate::removal::repo_is_removed;
use crate::store::{Store, ulid};
use crate::write::{Changes, Entity};

/// A clone's session to look through for decisions, with what the project has already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueSearch {
    pub id: Ulid,
    pub handle: Handle,
    /// The hooks and payloads of the clone's events since its last search that is done and up to the event this one is due at, oldest first.
    pub events: Vec<(String, String)>,
    /// The accepted, proposed and rejected decisions of the clone's project, by number.
    pub known: Vec<Decision>,
    /// Whether the clone's project has other repos than the clone's.
    pub several_repos: bool,
}

/// A decision that a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub text: String,
    /// The user's words that it comes from.
    pub said: String,
    /// Whether it is about the clone's repo alone, unless it replaces a decision, whose repo it keeps.
    pub repo_only: bool,
    /// The decision of the clone's project that it would replace.
    pub supersedes: Option<Number>,
}

/// What became of a due search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchEnd {
    Done(Vec<Found>),
    Failed {
        reason: String,
    },
    /// There was nothing to look through.
    Skipped,
}

impl Store {
    /// The due search of a clone of node `node_id` whose event is the newest, among the clones that have no handoff due and whose account has no clone in a turn, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn due_search(&self, node_id: Ulid) -> anyhow::Result<Option<DueSearch>> {
        self.call(move |connection| due(connection, node_id))
            .await
            .context("cannot read the search for decisions that is due")
    }

    /// Whether a clone of node `node_id` has a search due, also one that has to wait.
    ///
    /// # Errors
    ///
    /// When the database can't be read.
    pub async fn has_due_search(&self, node_id: Ulid) -> anyhow::Result<bool> {
        self.call(move |connection| {
            Ok(connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM decision_search \
                 JOIN clone ON clone.id = decision_search.clone_id \
                 WHERE clone.node_id = ?1 AND decision_search.state = 'due')",
                [node_id.to_string()],
                |row| row.get(0),
            )?)
        })
        .await
        .context("cannot read the searches for decisions that are due")
    }

    /// Makes the failed searches of project `project` on node `node_id` due again, or of the only project when none is named, and gives its clones with a search due and why their last one failed. A failed one that a later search of its clone covers stays as it is.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written, or holds an invalid value.
    pub async fn retry_searches(
        &self,
        node_id: Ulid,
        project: Option<String>,
    ) -> anyhow::Result<Result<SearchResult, ListError>> {
        self.write(move |changes| {
            let project = match pick(projects_in_write(changes)?, project) {
                Ok(project) => project,
                Err(unpicked) => return Ok(Err(unpicked.into())),
            };
            let searches: Vec<(String, u32, String, Option<String>)> = changes.query_rows(
                "SELECT decision_search.id, clone.handle, decision_search.state, \
                 decision_search.reason FROM decision_search \
                 JOIN clone ON clone.id = decision_search.clone_id \
                 JOIN hook_event ON hook_event.id = decision_search.event_id \
                 WHERE clone.project_id = ?1 AND clone.node_id = ?2 \
                 AND decision_search.state IN ('due', 'failed') \
                 ORDER BY clone.handle, hook_event.seq DESC",
                (&project.id, node_id.to_string()),
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            let mut due: Vec<Unsearched> = Vec::new();
            for (id, handle, state, reason) in searches {
                let clone = Handle::new(handle);
                if let Some(newer) = due.last_mut().filter(|newer| newer.clone == clone) {
                    newer.reason = newer.reason.take().or(reason);
                    continue;
                }
                if state == "failed" {
                    set_state(changes, &id, "due", reason.clone())?;
                }
                due.push(Unsearched { clone, reason });
            }
            Ok(Ok(SearchResult {
                project: project.name,
                due,
            }))
        })
        .await
        .context("cannot try the failed searches for decisions again")
    }

    /// Records what became of due search `id` and what its turn used, and gives how many of the decisions it found were added as proposed: one that changes a decision which another proposed or rejected one would replace already is left out. A search that is done also covers the older ones of its clone that are due or failed, which become skipped. Of a clone whose repo is removed, only what the turn used is recorded.
    ///
    /// # Errors
    ///
    /// When there is no such search, or the database can't be read or written.
    pub async fn end_search(&self, id: Ulid, end: SearchEnd, used: Usage) -> anyhow::Result<usize> {
        self.write(move |changes| {
            let (state, reason, found) = match end {
                SearchEnd::Done(found) => ("done", None, Some(found)),
                SearchEnd::Failed { reason } => ("failed", Some(reason), None),
                SearchEnd::Skipped => ("skipped", None, None),
            };
            let turn: Option<(String, String)> = changes
                .query_row(
                    "SELECT decision_search.event_id, clone.repo_id FROM decision_search \
                     JOIN clone ON clone.id = decision_search.clone_id \
                     WHERE decision_search.id = ?1",
                    [id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (event, repo_id) = turn.with_context(|| format!("no decision_search {id}"))?;
            add_own_turn(changes, Kind::Decisions, &event, used)?;
            if repo_is_removed(changes, &repo_id)? {
                return Ok(0);
            }
            set_state(changes, &id.to_string(), state, reason)?;
            let Some(found) = found else {
                return Ok(0);
            };
            let mut added = 0;
            for found in found {
                added += usize::from(propose(changes, &event, found)?);
            }
            for id in covered(changes, &event)? {
                set_state(changes, &id, "skipped", None)?;
            }
            Ok(added)
        })
        .await
        .with_context(|| format!("cannot record the end of search {id} for decisions"))
    }
}

fn set_state(
    changes: &mut Changes<'_>,
    id: &str,
    state: &str,
    reason: Option<String>,
) -> anyhow::Result<()> {
    changes.update(
        Entity::DecisionSearch,
        &[
            ("id", json!(id)),
            ("state", json!(state)),
            ("reason", reason.map_or(Value::Null, Value::String)),
        ],
    )
}

/// The ids of the searches that the one at event `event_id` covers.
fn covered(changes: &Changes<'_>, event_id: &str) -> rusqlite::Result<Vec<String>> {
    changes.query_rows(
        "SELECT decision_search.id FROM decision_search \
         JOIN hook_event ON hook_event.id = decision_search.event_id \
         JOIN hook_event AS last ON last.id = ?1 \
         WHERE decision_search.clone_id = last.clone_id AND hook_event.seq < last.seq \
         AND decision_search.state IN ('due', 'failed') ORDER BY hook_event.seq",
        [event_id],
        |row| row.get(0),
    )
}

/// Adds `found` as proposed by the clone in the session of event `event_id`, at its time, unless it changes a decision which another one would replace already.
fn propose(changes: &mut Changes<'_>, event_id: &str, found: Found) -> anyhow::Result<bool> {
    let Found {
        text,
        said,
        repo_only,
        supersedes,
    } = found;
    let (clone_id, session_id, at, node_id, project_id, repo_id) = changes.query_row(
        "SELECT clone.id, hook_event.session_id, hook_event.at, clone.node_id, \
         clone.project_id, clone.repo_id FROM hook_event \
         JOIN clone ON clone.id = hook_event.clone_id WHERE hook_event.id = ?1",
        [event_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get(5)?,
            ))
        },
    )?;
    let replaced: Option<(String, Option<String>, bool)> = match supersedes {
        None => None,
        Some(number) => changes
            .query_row(
                "SELECT id, repo_id, EXISTS (SELECT 1 FROM decision AS other \
                 WHERE other.supersedes = decision.id \
                 AND other.status IN ('proposed', 'rejected')) FROM decision \
                 WHERE project_id = ?1 AND node_id = ?2 AND number = ?3",
                (&project_id, &node_id, number.get()),
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?,
    };
    let (supersedes, repo_id) = match replaced {
        Some((_, _, true)) => return Ok(false),
        Some((id, repo_id, false)) => (Some(id), repo_id),
        None => (None, repo_only.then_some(repo_id)),
    };
    insert(
        changes,
        New {
            project_id,
            node_id,
            repo_id,
            text,
            status: Status::Proposed,
            supersedes,
            from: Some(Origin {
                clone_id,
                session_id: Some(session_id),
                file: None,
                said: Some(said),
                at,
            }),
        },
    )?;
    Ok(true)
}

fn due(connection: &Connection, node_id: Ulid) -> anyhow::Result<Option<DueSearch>> {
    let due: Option<(String, String, u32, i64, String, bool)> = connection
        .query_row(
            "SELECT decision_search.id, clone.id, clone.handle, hook_event.seq, clone.project_id, \
             EXISTS (SELECT 1 FROM repo \
                 WHERE repo.project_id = clone.project_id AND repo.id <> clone.repo_id \
                 AND repo.removed_name IS NULL) \
             FROM decision_search \
             JOIN clone ON clone.id = decision_search.clone_id \
             JOIN hook_event ON hook_event.id = decision_search.event_id \
             WHERE clone.node_id = ?1 AND decision_search.state = 'due' \
             AND NOT EXISTS (SELECT 1 FROM handoff \
                 WHERE handoff.clone_id = clone.id AND handoff.state = 'due') \
             AND NOT EXISTS (SELECT 1 FROM clone AS other \
                 WHERE other.node_id = clone.node_id AND other.account_id = clone.account_id \
                 AND other.state IN ('working', 'blocked')) \
             ORDER BY hook_event.at DESC, hook_event.seq DESC LIMIT 1",
            [node_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((id, clone_id, handle, last, project_id, several_repos)) = due else {
        return Ok(None);
    };
    let events = connection
        .prepare(
            "SELECT hook, payload FROM hook_event WHERE clone_id = ?1 AND seq <= ?2 \
             AND seq > COALESCE((SELECT MAX(done.seq) FROM decision_search \
                 JOIN hook_event AS done ON done.id = decision_search.event_id \
                 WHERE decision_search.clone_id = ?1 AND decision_search.state = 'done' \
                 AND done.seq < ?2), 0) ORDER BY seq",
        )?
        .query_map((&clone_id, last), |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let known = read(
        connection,
        "decision.project_id = ?1 AND decision.node_id = ?2 \
         AND decision.status IN ('accepted', 'proposed', 'rejected')",
        (project_id, node_id.to_string()),
    )?;
    Ok(Some(DueSearch {
        id: ulid(&id)?,
        handle: Handle::new(handle),
        events,
        known,
        several_repos,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use cloneyard_api::account::Provider;
    use cloneyard_api::clone::{Clone, State, Usage};
    use cloneyard_api::decision::{Decision, ListError, Number, SearchResult, Status, Unsearched};
    use serde_json::json;
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::{DueSearch, Found, SearchEnd};
    use crate::clone::tests::{Fixture, add, fixture};
    use crate::handoff::tests::{USED, events, record};
    use crate::store::tests::{change_log, new_repo, open, sql};
    use crate::{HandoffEnd, Store};

    /// A store with a clone that is idle and so has a free account.
    async fn with_clone(dir: &TempDir) -> (Store, Fixture, Clone) {
        let store = open(dir).await;
        let fixture = fixture(&store).await;
        let clone = add_idle(&store, &fixture, "first").await;
        (store, fixture, clone)
    }

    async fn add_idle(store: &Store, fixture: &Fixture, session: &str) -> Clone {
        let clone = add(store, fixture, session).await;
        set(store, &clone, State::Idle).await;
        clone
    }

    async fn set(store: &Store, clone: &Clone, state: State) {
        store.set_clone_state(clone.id, state, None).await.unwrap();
    }

    /// Adds an event of `clone` at `at` that ends its session, with the handoff that is due with it out of the way.
    async fn end_session(store: &Store, fixture: &Fixture, clone: &Clone, at: i64) {
        record(store, clone, "SessionEnd", at).await;
        skip_handoff(store, fixture).await;
    }

    async fn skip_handoff(store: &Store, fixture: &Fixture) {
        let due = store.due_handoff(fixture.node).await.unwrap().unwrap();
        store
            .end_handoff(due.id, HandoffEnd::Skipped, Usage::default())
            .await
            .unwrap();
    }

    async fn due(store: &Store, fixture: &Fixture) -> Option<DueSearch> {
        store.due_search(fixture.node).await.unwrap()
    }

    /// Ends the newest due search with `end`, and gives how many decisions it added.
    async fn end(store: &Store, fixture: &Fixture, end: SearchEnd) -> usize {
        let due = due(store, fixture).await.unwrap();
        store.end_search(due.id, end, USED).await.unwrap()
    }

    fn failed(reason: &str) -> SearchEnd {
        SearchEnd::Failed {
            reason: reason.to_owned(),
        }
    }

    pub(crate) fn found(text: &str, supersedes: Option<u32>) -> Found {
        Found {
            text: text.to_owned(),
            said: "by offset, like everywhere".to_owned(),
            repo_only: false,
            supersedes: supersedes.map(Number::new),
        }
    }

    /// The time of the event, the state and the reason of each search.
    fn states(dir: &TempDir) -> Vec<(i64, String, Option<String>)> {
        sql(dir)
            .prepare(
                "SELECT hook_event.at, decision_search.state, decision_search.reason \
                 FROM decision_search JOIN hook_event ON hook_event.id = decision_search.event_id \
                 ORDER BY hook_event.seq",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    async fn decisions(store: &Store, fixture: &Fixture) -> Vec<Decision> {
        let listed = store.decisions(fixture.node, None, true).await.unwrap();
        listed.unwrap().decisions
    }

    async fn decide(store: &Store, fixture: &Fixture, text: &str) {
        store
            .add_decision(fixture.node, None, None, text.to_owned())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_session_that_ends_or_is_compacted_makes_a_search_due_once_its_handoff_has_ended() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        record(&store, &clone, "UserPromptSubmit", 1).await;
        let none = store.has_due_search(fixture.node).await.unwrap();
        record(&store, &clone, "PreCompact", 2).await;

        let before_the_handoff = due(&store, &fixture).await;
        let waiting = store.has_due_search(fixture.node).await.unwrap();
        skip_handoff(&store, &fixture).await;
        let after = due(&store, &fixture).await.unwrap();
        let elsewhere = store.due_search(Ulid::generate()).await.unwrap();

        assert_eq!((none, waiting), (false, true));
        assert_eq!((before_the_handoff, elsewhere), (None, None));
        assert_eq!(
            after,
            DueSearch {
                id: after.id,
                handle: clone.handle,
                events: events(&[("UserPromptSubmit", 1), ("PreCompact", 2)]),
                known: Vec::new(),
                several_repos: false,
            }
        );
        let logged = change_log(&dir)
            .into_iter()
            .find(|row| row.entity == "decision_search")
            .unwrap();
        assert_eq!(logged.entity_id, after.id.to_string());
        assert_eq!(logged.fields["state"], json!("due"));
    }

    #[tokio::test]
    async fn a_search_waits_for_every_clone_in_a_turn_on_its_account_and_for_no_other_account() {
        let dir = TempDir::new().unwrap();
        let (store, app, clone) = with_clone(&dir).await;
        let work = store
            .add_account(app.node, "work", Provider::ClaudeCode, "/data/work")
            .await
            .unwrap()
            .unwrap();
        let on_work = Fixture {
            account: work.id,
            ..app
        };
        add(&store, &on_work, "on the other account").await;
        let second = add(&store, &app, "second").await;
        end_session(&store, &app, &clone, 1).await;
        set(&store, &clone, State::Done).await;

        let mut found = Vec::new();
        for state in [
            State::Working,
            State::Blocked,
            State::Idle,
            State::Done,
            State::Error,
        ] {
            set(&store, &second, state).await;
            found.push(due(&store, &app).await.is_some());
        }

        assert_eq!(found, [false, false, true, true, true]);
    }

    #[tokio::test]
    async fn the_newest_search_comes_first_and_has_the_events_since_the_last_one_that_is_done() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        let other = add_idle(&store, &fixture, "other").await;
        end_session(&store, &fixture, &clone, 1).await;
        end(&store, &fixture, SearchEnd::Done(Vec::new())).await;
        end_session(&store, &fixture, &other, 2).await;
        end_session(&store, &fixture, &clone, 3).await;
        end(&store, &fixture, failed("Not logged in")).await;
        record(&store, &clone, "UserPromptSubmit", 4).await;
        end_session(&store, &fixture, &clone, 5).await;

        let newest = due(&store, &fixture).await.unwrap();
        end(&store, &fixture, SearchEnd::Done(Vec::new())).await;
        let next = due(&store, &fixture).await.unwrap();

        assert_eq!(newest.handle, clone.handle);
        assert_eq!(
            newest.events,
            events(&[
                ("SessionEnd", 3),
                ("UserPromptSubmit", 4),
                ("SessionEnd", 5)
            ])
        );
        assert_eq!(next.handle, other.handle);
        let state = |at, state: &str| (at, state.to_owned(), None);
        assert_eq!(
            states(&dir),
            [
                state(1, "done"),
                state(2, "due"),
                state(3, "skipped"),
                state(5, "done")
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_search_keeps_its_reason_and_leaves_the_older_ones_due() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        end_session(&store, &fixture, &clone, 1).await;
        end_session(&store, &fixture, &clone, 2).await;

        end(&store, &fixture, failed("Not logged in")).await;
        end(&store, &fixture, SearchEnd::Skipped).await;

        assert_eq!(
            states(&dir),
            [
                (1, "skipped".to_owned(), None),
                (2, "failed".to_owned(), Some("Not logged in".to_owned())),
            ]
        );
        let (turns, cost): (i64, i64) = sql(&dir)
            .query_row(
                "SELECT count(*), sum(cost_usd_micros) FROM own_turn WHERE kind = 'decisions'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((turns, cost), (2, 2_824));
    }

    #[tokio::test]
    async fn a_retry_makes_the_last_failed_search_of_each_clone_due_and_keeps_why_it_failed() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        let other = add_idle(&store, &fixture, "second").await;
        let done = add_idle(&store, &fixture, "third").await;
        let untried = add_idle(&store, &fixture, "fourth").await;
        for (clone, at, ended) in [
            (&clone, 1, failed("Not logged in")),
            (&clone, 2, failed("no answer in 60 seconds")),
            (&other, 3, failed("Not logged in")),
            (&done, 4, SearchEnd::Done(Vec::new())),
        ] {
            end_session(&store, &fixture, clone, at).await;
            end(&store, &fixture, ended).await;
        }
        end_session(&store, &fixture, &other, 5).await;
        end_session(&store, &fixture, &untried, 6).await;

        let retried = store.retry_searches(fixture.node, None).await.unwrap();

        let waiting = |clone: &Clone, reason: Option<&str>| Unsearched {
            clone: clone.handle,
            reason: reason.map(str::to_owned),
        };
        assert_eq!(
            retried,
            Ok(SearchResult {
                project: "app".to_owned(),
                due: vec![
                    waiting(&clone, Some("no answer in 60 seconds")),
                    waiting(&other, Some("Not logged in")),
                    waiting(&untried, None),
                ],
            })
        );
        let state = |at, state: &str, reason: Option<&str>| {
            (at, state.to_owned(), reason.map(str::to_owned))
        };
        assert_eq!(
            states(&dir),
            [
                state(1, "failed", Some("Not logged in")),
                state(2, "due", Some("no answer in 60 seconds")),
                state(3, "failed", Some("Not logged in")),
                state(4, "done", None),
                state(5, "due", None),
                state(6, "due", None),
            ]
        );
    }

    #[tokio::test]
    async fn a_retry_in_a_project_that_does_not_exist_names_it() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, _) = with_clone(&dir).await;

        let retried = store
            .retry_searches(fixture.node, Some("crm".to_owned()))
            .await
            .unwrap();

        assert_eq!(
            retried,
            Err(ListError::UnknownProject {
                name: "crm".to_owned()
            })
        );
    }

    #[tokio::test]
    async fn what_a_search_found_is_proposed_with_its_clone_session_time_and_quote() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        decide(&store, &fixture, "Lists page by cursor.").await;
        store
            .add_repo(fixture.node, "app", new_repo("/code/web"))
            .await
            .unwrap()
            .unwrap();
        end_session(&store, &fixture, &clone, 7).await;
        store.add_session(clone.id, "a later one").await.unwrap();
        let search = due(&store, &fixture).await.unwrap();
        let for_the_repo = Found {
            repo_only: true,
            ..found("Tabs, not spaces.", None)
        };

        let added = end(
            &store,
            &fixture,
            SearchEnd::Done(vec![
                found("Lists page by offset.", Some(1)),
                for_the_repo,
                found("Dates are UTC.", Some(9)),
            ]),
        )
        .await;

        assert_eq!(
            (search.known.len(), search.several_repos, added),
            (1, true, 3)
        );
        let decisions = decisions(&store, &fixture).await;
        assert_eq!(
            decisions[1],
            Decision {
                id: decisions[1].id,
                number: Number::new(2),
                project: "app".to_owned(),
                repo: None,
                text: "Lists page by offset.".to_owned(),
                said: Some("by offset, like everywhere".to_owned()),
                status: Status::Proposed,
                clone: Some(clone.handle),
                session: Some("first".to_owned()),
                at: 7,
                supersedes: Some(Number::new(1)),
                superseded_by: None,
            }
        );
        let others: Vec<_> = decisions[2..]
            .iter()
            .map(|decision| (decision.repo.as_deref(), decision.supersedes))
            .collect();
        assert_eq!(others, [(Some("app"), None), (None, None)]);
        let logged = change_log(&dir)
            .into_iter()
            .find(|row| row.entity_id == decisions[1].id.to_string())
            .unwrap();
        assert_eq!(logged.fields["said"], json!("by offset, like everywhere"));
    }

    #[tokio::test]
    async fn a_change_is_left_out_when_a_proposed_or_a_rejected_decision_makes_it_already() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        for text in ["Lists page by cursor.", "Dates are local.", "Tabs."] {
            decide(&store, &fixture, text).await;
        }
        let change = |number| found("Another.", Some(number));
        end_session(&store, &fixture, &clone, 1).await;
        let first = SearchEnd::Done(vec![change(1), change(1), change(2)]);
        let first = end(&store, &fixture, first).await;
        store
            .reject_decision(fixture.node, None, Number::new(5))
            .await
            .unwrap()
            .unwrap();
        end_session(&store, &fixture, &clone, 2).await;

        let known: Vec<_> = due(&store, &fixture)
            .await
            .unwrap()
            .known
            .iter()
            .map(|decision| (decision.number.get(), decision.status))
            .collect();
        let second = SearchEnd::Done(vec![change(1), change(2), change(3)]);
        let second = end(&store, &fixture, second).await;

        assert_eq!((first, second), (2, 1));
        assert_eq!(
            known,
            [
                (1, Status::Accepted),
                (2, Status::Accepted),
                (3, Status::Accepted),
                (4, Status::Proposed),
                (5, Status::Rejected),
            ]
        );
    }

    #[tokio::test]
    async fn a_superseded_decision_is_not_known_any_more() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        decide(&store, &fixture, "Lists page by cursor.").await;
        store
            .supersede_decision(fixture.node, None, Number::new(1), "By offset.".to_owned())
            .await
            .unwrap()
            .unwrap();
        end_session(&store, &fixture, &clone, 1).await;

        let known = due(&store, &fixture).await.unwrap().known;

        let known: Vec<u32> = known.iter().map(|known| known.number.get()).collect();
        assert_eq!(known, [2]);
    }

    #[tokio::test]
    async fn names_the_search_when_it_ends_one_that_does_not_exist() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let id = Ulid::generate();

        let error = store
            .end_search(id, SearchEnd::Skipped, Usage::default())
            .await
            .unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            format!("cannot record the end of search {id} for decisions: no decision_search {id}")
        );
    }
}
