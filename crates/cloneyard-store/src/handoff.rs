use std::collections::BTreeMap;

use anyhow::Context as _;
use cloneyard_api::clone::{Handle, Usage};
use cloneyard_api::handoff::{Handoff, Item, State};
use rusqlite::{Connection, OptionalExtension as _, Params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ulid::Ulid;

use crate::own_turn::{Kind, add_own_turn};
use crate::removal::repo_is_removed;
use crate::store::{Store, ulid};
use crate::write::Entity;

/// What a handoff says: what was done, and what is still open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandoffLists {
    pub done: Vec<String>,
    pub in_progress: Vec<HandoffItem>,
    pub next_steps: Vec<HandoffItem>,
    pub open_questions: Vec<HandoffItem>,
}

/// Something that is still open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffItem {
    pub text: String,
    /// The clone that left it.
    pub clone: Ulid,
}

/// A handoff to write, with what it is written from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueHandoff {
    pub id: Ulid,
    pub clone_id: Ulid,
    pub handle: Handle,
    /// The clone's own last written handoff, or else the one the clone started with, and whose it is.
    pub previous: Option<(Ulid, HandoffLists)>,
    /// The hooks and payloads of the clone's events since its own last written handoff and up to the event this one is due at, oldest first.
    pub events: Vec<(String, String)>,
}

/// A handoff with the clone that left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftHandoff {
    pub handoff: Handoff,
    /// The clone's handle.
    pub handle: Handle,
    /// The name of the clone's repo.
    pub repo: String,
    /// The clone's branch.
    pub branch: String,
    /// The name of the repo of each other clone that an item names.
    pub repos: BTreeMap<Handle, String>,
}

/// Whose handoffs to look through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffsOf {
    Clone(Ulid),
    /// Those of every clone with a checkout of the repo.
    Repo(Ulid),
}

/// What became of a due handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffEnd {
    Written(HandoffLists),
    Failed {
        reason: String,
    },
    /// There was nothing to write.
    Skipped,
}

impl Store {
    /// The due handoff of a clone of node `node_id` whose event is the newest, or `None` when none is due.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn due_handoff(&self, node_id: Ulid) -> anyhow::Result<Option<DueHandoff>> {
        self.call(move |connection| due(connection, node_id))
            .await
            .context("cannot read the handoff that is due")
    }

    /// Records what became of due handoff `id` and what its turn used; one that is written also covers the older ones its clone has due, which become skipped. Of a clone whose repo is removed, only what the turn used is recorded.
    ///
    /// # Errors
    ///
    /// When there is no such handoff, or the database can't be read or written.
    pub async fn end_handoff(&self, id: Ulid, end: HandoffEnd, used: Usage) -> anyhow::Result<()> {
        self.write(move |changes| {
            let turn: Option<(String, String)> = changes
                .query_row(
                    "SELECT handoff.event_id, clone.repo_id FROM handoff \
                     JOIN clone ON clone.id = handoff.clone_id WHERE handoff.id = ?1",
                    [id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (event, repo_id) = turn.with_context(|| format!("no handoff {id}"))?;
            add_own_turn(changes, Kind::Handoff, &event, used)?;
            if repo_is_removed(changes, &repo_id)? {
                return Ok(());
            }
            let mut fields = vec![("id", json!(id))];
            let written = matches!(end, HandoffEnd::Written(_));
            match end {
                HandoffEnd::Written(lists) => fields.extend([
                    ("state", json!("written")),
                    ("done", json!(lists.done)),
                    ("in_progress", json!(lists.in_progress)),
                    ("next_steps", json!(lists.next_steps)),
                    ("open_questions", json!(lists.open_questions)),
                    ("cost_usd_micros", json!(used.cost_usd_micros)),
                ]),
                HandoffEnd::Failed { reason } => {
                    fields.extend([("state", json!("failed")), ("reason", json!(reason))]);
                }
                HandoffEnd::Skipped => fields.push(("state", json!("skipped"))),
            }
            changes.update(Entity::Handoff, &fields)?;
            if !written {
                return Ok(());
            }
            let covered: Vec<String> = changes.query_rows(
                "SELECT handoff.id FROM handoff \
                 JOIN hook_event ON hook_event.id = handoff.event_id \
                 JOIN handoff AS written ON written.id = ?1 \
                 JOIN hook_event AS last ON last.id = written.event_id \
                 WHERE handoff.clone_id = written.clone_id AND handoff.state = 'due' \
                 AND hook_event.seq < last.seq ORDER BY hook_event.seq",
                [id.to_string()],
                |row| row.get(0),
            )?;
            for id in covered {
                changes.update(
                    Entity::Handoff,
                    &[("id", json!(id)), ("state", json!("skipped"))],
                )?;
            }
            Ok(())
        })
        .await
        .with_context(|| format!("cannot record the end of handoff {id}"))
    }

    /// The last handoff of `of`, by the time of its event, among those in one of `states`, or `None` when it has none.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn last_handoff(
        &self,
        of: HandoffsOf,
        states: &[State],
    ) -> anyhow::Result<Option<LeftHandoff>> {
        let (whose, id) = match of {
            HandoffsOf::Clone(id) => ("clone.id", id),
            HandoffsOf::Repo(id) => ("clone.repo_id", id),
        };
        let states = json!(states).to_string();
        self.call(move |connection| {
            let condition =
                format!("{whose} = ?1 AND handoff.state IN (SELECT value FROM json_each(?2))");
            last(connection, &condition, (id.to_string(), states))
        })
        .await
        .context("cannot read the last handoff")
    }

    /// The handoff that clone `clone_id` started with, or `None` when it started without one.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn starting_handoff(&self, clone_id: Ulid) -> anyhow::Result<Option<LeftHandoff>> {
        self.call(move |connection| {
            let condition =
                "handoff.id = (SELECT started.handoff_id FROM clone AS started WHERE started.id = ?1)";
            last(connection, condition, [clone_id.to_string()])
        })
        .await
        .with_context(|| format!("cannot read the handoff that clone {clone_id} started with"))
    }

    /// Makes failed handoff `id` due again, without its reason; one in any other state stays as it is.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn retry_handoff(&self, id: Ulid) -> anyhow::Result<()> {
        self.write(move |changes| {
            let failed: bool = changes.query_row(
                "SELECT EXISTS (SELECT 1 FROM handoff WHERE id = ?1 AND state = 'failed')",
                [id.to_string()],
                |row| row.get(0),
            )?;
            if !failed {
                return Ok(());
            }
            changes.update(
                Entity::Handoff,
                &[
                    ("id", json!(id)),
                    ("state", json!(State::Due)),
                    ("reason", Value::Null),
                ],
            )
        })
        .await
        .with_context(|| format!("cannot make handoff {id} due again"))
    }
}

fn due(connection: &Connection, node_id: Ulid) -> anyhow::Result<Option<DueHandoff>> {
    let due: Option<(String, String, u32, i64)> = connection
        .query_row(
            "SELECT handoff.id, clone.id, clone.handle, hook_event.seq FROM handoff \
             JOIN clone ON clone.id = handoff.clone_id \
             JOIN hook_event ON hook_event.id = handoff.event_id \
             WHERE clone.node_id = ?1 AND handoff.state = 'due' \
             ORDER BY hook_event.at DESC, hook_event.seq DESC LIMIT 1",
            [node_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((id, clone, handle, last)) = due else {
        return Ok(None);
    };
    let clone_id = ulid(&clone)?;
    let previous: Option<(String, i64, [String; 4])> = connection
        .query_row(
            "SELECT handoff.clone_id, hook_event.seq, handoff.done, handoff.in_progress, \
             handoff.next_steps, handoff.open_questions FROM handoff \
             JOIN hook_event ON hook_event.id = handoff.event_id \
             WHERE handoff.state = 'written' \
             AND (handoff.clone_id = ?1 AND hook_event.seq < ?2 \
             OR handoff.id = (SELECT handoff_id FROM clone WHERE id = ?1)) \
             ORDER BY handoff.clone_id = ?1 DESC, hook_event.seq DESC LIMIT 1",
            (&clone, last),
            |row| {
                let lists = [row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?];
                Ok((row.get(0)?, row.get(1)?, lists))
            },
        )
        .optional()?;
    let mut since = 0;
    let previous = previous
        .map(|(owner, seq, lists)| {
            if owner == clone {
                since = seq;
            }
            anyhow::Ok((ulid(&owner)?, lists_of(&lists)?))
        })
        .transpose()?;
    let events = connection
        .prepare(
            "SELECT hook, payload FROM hook_event \
             WHERE clone_id = ?1 AND seq > ?2 AND seq <= ?3 ORDER BY seq",
        )?
        .query_map((&clone, since, last), |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(DueHandoff {
        id: ulid(&id)?,
        clone_id,
        handle: Handle::new(handle),
        previous,
        events,
    }))
}

/// The handoff that `condition` holds for whose event is the newest.
fn last(
    connection: &Connection,
    condition: &str,
    params: impl Params,
) -> anyhow::Result<Option<LeftHandoff>> {
    let found = connection
        .query_row(
            &format!(
                "SELECT handoff.id, handoff.clone_id, session.provider_id, hook_event.at, \
                 hook_event.hook = 'PreCompact', handoff.state, handoff.reason, \
                 handoff.cost_usd_micros, handoff.done, handoff.in_progress, handoff.next_steps, \
                 handoff.open_questions, clone.handle, \
                 COALESCE(repo.removed_name, repo.name), clone.branch FROM handoff \
                 JOIN clone ON clone.id = handoff.clone_id \
                 JOIN repo ON repo.id = clone.repo_id \
                 JOIN hook_event ON hook_event.id = handoff.event_id \
                 JOIN session ON session.id = hook_event.session_id \
                 WHERE {condition} ORDER BY hook_event.at DESC, hook_event.seq DESC LIMIT 1"
            ),
            params,
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    [row.get(8)?, row.get(9)?, row.get(10)?, row.get(11)?],
                    (row.get(12)?, row.get(13)?, row.get(14)?),
                ))
            },
        )
        .optional()?;
    let Some((id, owner, session, at, compacted, state, reason, cost, lists, left_by)) = found
    else {
        return Ok(None);
    };
    let (owner_handle, repo, branch) = left_by;
    let owner = ulid(&owner)?;
    let HandoffLists {
        done,
        in_progress,
        next_steps,
        open_questions,
    } = lists_of(&lists)?;
    let mut repos = BTreeMap::new();
    let mut items = |items: Vec<HandoffItem>| -> anyhow::Result<Vec<Item>> {
        items
            .into_iter()
            .map(|HandoffItem { text, clone }| {
                if clone == owner {
                    return Ok(Item { text, from: None });
                }
                let (handle, repo) = handle_and_repo(connection, clone)?;
                repos.insert(handle, repo);
                Ok(Item {
                    text,
                    from: Some(handle),
                })
            })
            .collect()
    };
    let handoff = Handoff {
        id: ulid(&id)?,
        session,
        at,
        compacted,
        state: state_of(&state)?,
        reason,
        cost_usd_micros: cost
            .map(|cost| u64::try_from(cost).with_context(|| format!("invalid cost {cost}")))
            .transpose()?,
        done,
        in_progress: items(in_progress)?,
        next_steps: items(next_steps)?,
        open_questions: items(open_questions)?,
    };
    Ok(Some(LeftHandoff {
        handoff,
        handle: Handle::new(owner_handle),
        repo,
        branch,
        repos,
    }))
}

fn handle_and_repo(connection: &Connection, clone: Ulid) -> anyhow::Result<(Handle, String)> {
    connection
        .query_row(
            "SELECT clone.handle, COALESCE(repo.removed_name, repo.name) FROM clone \
             JOIN repo ON repo.id = clone.repo_id WHERE clone.id = ?1",
            [clone.to_string()],
            |row| Ok((Handle::new(row.get(0)?), row.get(1)?)),
        )
        .with_context(|| format!("cannot read the handle and the repo of clone {clone}"))
}

fn state_of(text: &str) -> anyhow::Result<State> {
    serde_json::from_value(Value::String(text.to_owned()))
        .with_context(|| format!("invalid state {text:?} of a handoff"))
}

fn lists_of(
    [done, in_progress, next_steps, questions]: &[String; 4],
) -> anyhow::Result<HandoffLists> {
    Ok(HandoffLists {
        done: list(done)?,
        in_progress: list(in_progress)?,
        next_steps: list(next_steps)?,
        open_questions: list(questions)?,
    })
}

fn list<T: DeserializeOwned>(json: &str) -> anyhow::Result<Vec<T>> {
    serde_json::from_str(json).with_context(|| format!("invalid list {json:?} of a handoff"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use cloneyard_api::clone::{Clone, Usage};
    use cloneyard_api::handoff::{Handoff, Item, State};
    use serde_json::json;
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::{HandoffEnd, HandoffItem, HandoffLists, HandoffsOf, LeftHandoff};
    use crate::clone::tests::{Fixture, add, add_new, fixture, new_clone};
    use crate::hook::tests::{add_event, event};
    use crate::store::tests::{NOW, change_log, new_repo, open, open_at, sql};
    use crate::{NewClone, Store};

    /// Adds an event of `clone` at `at`, which is its payload too, with a handoff and a search due when the session ends or is compacted.
    pub(crate) async fn record(store: &Store, clone: &Clone, hook: &str, at: i64) {
        let session = &clone.sessions[0].provider_id;
        let mut event = event(clone, session, hook, &at.to_string());
        event.at = at;
        event.payload = at.to_string();
        event.hands_off = matches!(hook, "SessionEnd" | "PreCompact");
        add_event(store, event).await.unwrap();
    }

    /// The hook and the state of each handoff, in the order of their events, with the reason of a failed one.
    fn states(dir: &TempDir) -> Vec<(String, String, Option<String>)> {
        sql(dir)
            .prepare(
                "SELECT hook_event.hook, handoff.state, handoff.reason FROM handoff \
                 JOIN hook_event ON hook_event.id = handoff.event_id ORDER BY hook_event.seq",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn state(hook: &str, state: &str) -> (String, String, Option<String>) {
        (hook.to_owned(), state.to_owned(), None)
    }

    pub(crate) fn events(events: &[(&str, i64)]) -> Vec<(String, String)> {
        events
            .iter()
            .map(|(hook, at)| ((*hook).to_owned(), at.to_string()))
            .collect()
    }

    fn lists(clone: &Clone, step: &str) -> HandoffLists {
        HandoffLists {
            done: vec!["Added the export.".to_owned()],
            next_steps: vec![HandoffItem {
                text: step.to_owned(),
                clone: clone.id,
            }],
            ..HandoffLists::default()
        }
    }

    fn written(lists: &HandoffLists) -> HandoffEnd {
        HandoffEnd::Written(lists.clone())
    }

    pub(crate) const USED: Usage = Usage {
        input_tokens: 9_122,
        output_tokens: 150,
        cache_read_tokens: 930,
        cache_creation_tokens: 8_597,
        cost_usd_micros: 1_412,
    };

    #[tokio::test]
    async fn a_session_that_ends_or_is_compacted_makes_a_handoff_due_together_with_its_event() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let clone = add(&store, &fixture(&store).await, "first").await;
        let before = change_log(&dir).len();

        for (at, hook) in [(1, "Stop"), (2, "PreCompact"), (3, "SessionEnd")] {
            record(&store, &clone, hook, at).await;
        }

        assert_eq!(
            states(&dir),
            [state("PreCompact", "due"), state("SessionEnd", "due")]
        );
        let (id, event_id): (String, String) = sql(&dir)
            .query_row(
                "SELECT handoff.id, hook_event.id FROM handoff \
                 JOIN hook_event ON hook_event.id = handoff.event_id WHERE hook_event.at = 3",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let logged: Vec<_> = change_log(&dir)
            .into_iter()
            .skip(before)
            .filter(|row| row.entity == "handoff")
            .map(|row| row.fields)
            .collect();
        assert_eq!(logged.len(), 2);
        assert_eq!(
            logged[1],
            json!({"id": id, "clone_id": clone.id, "event_id": event_id, "state": "due"})
        );
    }

    #[tokio::test]
    async fn a_file_read_twice_makes_one_handoff_due_and_a_refused_event_none() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "first").await;
        add(&store, &fixture, "other").await;
        let mut foreign = event(&clone, "other", "SessionEnd", "2");
        foreign.hands_off = true;

        record(&store, &clone, "SessionEnd", 1).await;
        record(&store, &clone, "SessionEnd", 1).await;
        add_event(&store, foreign).await.unwrap_err();

        assert_eq!(states(&dir), [state("SessionEnd", "due")]);
    }

    #[tokio::test]
    async fn the_newest_due_handoff_of_the_node_comes_first_with_the_events_up_to_its_own() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let last_ended = add(&store, &fixture, "a").await;
        let last_recorded = add(&store, &fixture, "b").await;
        record(&store, &last_ended, "UserPromptSubmit", 1).await;
        record(&store, &last_ended, "SessionEnd", 5).await;
        record(&store, &last_ended, "SessionStart", 6).await;
        record(&store, &last_recorded, "SessionEnd", 4).await;

        let due = store.due_handoff(fixture.node).await.unwrap().unwrap();
        let elsewhere = store.due_handoff(Ulid::generate()).await.unwrap();

        assert_eq!(
            (due.clone_id, due.handle, due.previous),
            (last_ended.id, last_ended.handle, None)
        );
        assert_eq!(
            due.events,
            events(&[("UserPromptSubmit", 1), ("SessionEnd", 5)])
        );
        assert_eq!(elsewhere, None);
    }

    #[tokio::test]
    async fn a_handoff_goes_on_from_the_last_written_one_of_its_clone_with_the_events_since() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "first").await;
        let lists = lists(&clone, "Add the tests.");
        record(&store, &clone, "UserPromptSubmit", 1).await;
        record(&store, &clone, "PreCompact", 2).await;
        let first = store.due_handoff(fixture.node).await.unwrap().unwrap();
        store
            .end_handoff(first.id, written(&lists), USED)
            .await
            .unwrap();
        record(&store, &clone, "Stop", 3).await;
        record(&store, &clone, "SessionEnd", 4).await;

        let due = store.due_handoff(fixture.node).await.unwrap().unwrap();

        assert_eq!(due.previous, Some((clone.id, lists)));
        assert_eq!(due.events, events(&[("Stop", 3), ("SessionEnd", 4)]));
    }

    #[tokio::test]
    async fn the_first_handoff_of_a_clone_goes_on_from_the_one_it_started_with_with_all_its_events()
    {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let first = add(&store, &fixture, "first").await;
        let lists = lists(&first, "Add the tests.");
        record(&store, &first, "SessionEnd", 1).await;
        let handoff = store.due_handoff(fixture.node).await.unwrap().unwrap().id;
        store
            .end_handoff(handoff, written(&lists), USED)
            .await
            .unwrap();
        let second = NewClone {
            handoff: Some(handoff),
            ..new_clone(&fixture, "second")
        };
        let second = add_new(&store, &fixture, second).await;
        record(&store, &second, "Stop", 2).await;
        record(&store, &second, "SessionEnd", 3).await;

        let due = store.due_handoff(fixture.node).await.unwrap().unwrap();

        assert_eq!(due.previous, Some((first.id, lists)));
        assert_eq!(due.events, events(&[("Stop", 2), ("SessionEnd", 3)]));
    }

    #[tokio::test]
    async fn a_failed_and_a_skipped_handoff_leave_their_events_to_the_next_one() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "first").await;
        for (at, end) in [(1, failed("Not logged in")), (2, HandoffEnd::Skipped)] {
            record(&store, &clone, "PreCompact", at).await;
            let due = store.due_handoff(fixture.node).await.unwrap().unwrap();
            store.end_handoff(due.id, end, USED).await.unwrap();
        }
        let none_due = store.due_handoff(fixture.node).await.unwrap();
        record(&store, &clone, "SessionEnd", 3).await;

        let due = store.due_handoff(fixture.node).await.unwrap().unwrap();

        assert_eq!((none_due, due.previous), (None, None));
        assert_eq!(
            due.events,
            events(&[("PreCompact", 1), ("PreCompact", 2), ("SessionEnd", 3)])
        );
        assert_eq!(
            states(&dir),
            [
                (
                    "PreCompact".to_owned(),
                    "failed".to_owned(),
                    Some("Not logged in".to_owned())
                ),
                state("PreCompact", "skipped"),
                state("SessionEnd", "due"),
            ]
        );
    }

    #[tokio::test]
    async fn a_written_handoff_skips_the_older_ones_that_its_clone_has_due() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let other = add(&store, &fixture, "other").await;
        let clone = add(&store, &fixture, "first").await;
        record(&store, &other, "SessionEnd", 1).await;
        record(&store, &clone, "PreCompact", 2).await;
        record(&store, &clone, "SessionEnd", 3).await;
        let newest = store.due_handoff(fixture.node).await.unwrap().unwrap();

        store
            .end_handoff(newest.id, written(&lists(&clone, "Add the tests.")), USED)
            .await
            .unwrap();

        let next = store.due_handoff(fixture.node).await.unwrap().unwrap();
        assert_eq!(next.clone_id, other.id);
        assert_eq!(
            states(&dir),
            [
                state("SessionEnd", "due"),
                state("PreCompact", "skipped"),
                state("SessionEnd", "written"),
            ]
        );
    }

    const ANY: [State; 3] = [State::Due, State::Written, State::Failed];

    /// Ends the due handoffs of the node with `ends`, the one of the newest event first.
    async fn end_all(store: &Store, fixture: &Fixture, ends: impl IntoIterator<Item = HandoffEnd>) {
        for end in ends {
            let due = store.due_handoff(fixture.node).await.unwrap().unwrap();
            store.end_handoff(due.id, end, USED).await.unwrap();
        }
    }

    fn failed(reason: &str) -> HandoffEnd {
        HandoffEnd::Failed {
            reason: reason.to_owned(),
        }
    }

    #[tokio::test]
    async fn the_last_handoff_of_a_clone_is_the_one_of_its_newest_event_also_when_an_older_one_is_written_later()
     {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "first").await;
        let other = add(&store, &fixture, "other").await;
        let of = HandoffsOf::Clone(clone.id);
        let none = store.last_handoff(of, &ANY).await.unwrap();
        record(&store, &clone, "PreCompact", 1).await;
        record(&store, &clone, "SessionEnd", 2).await;
        record(&store, &other, "SessionEnd", 3).await;
        let ends = [
            HandoffEnd::Skipped,
            failed("Not logged in"),
            written(&lists(&clone, "Add the tests.")),
        ];
        end_all(&store, &fixture, ends).await;

        let last = store.last_handoff(of, &ANY).await.unwrap().unwrap();
        let last_written = store.last_handoff(of, &[State::Written]).await.unwrap();
        let of_other = HandoffsOf::Clone(other.id);
        let skipped = store.last_handoff(of_other, &ANY).await.unwrap();

        assert_eq!((none, skipped), (None, None));
        assert_eq!(
            last,
            LeftHandoff {
                handoff: Handoff {
                    id: last.handoff.id,
                    session: "first".to_owned(),
                    at: 2,
                    compacted: false,
                    state: State::Failed,
                    reason: Some("Not logged in".to_owned()),
                    cost_usd_micros: None,
                    done: Vec::new(),
                    in_progress: Vec::new(),
                    next_steps: Vec::new(),
                    open_questions: Vec::new(),
                },
                handle: clone.handle,
                repo: "app".to_owned(),
                branch: clone.branch,
                repos: BTreeMap::new(),
            }
        );
        assert_eq!(last_written.unwrap().handoff.at, 1);
    }

    #[tokio::test]
    async fn the_last_handoff_of_a_repo_is_the_one_of_the_newest_event_of_any_clone_in_it() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let web = store
            .add_repo(fixture.node, "app", new_repo("/code/web"))
            .await
            .unwrap()
            .unwrap();
        let first = add(&store, &fixture, "first").await;
        let second = add(&store, &fixture, "second").await;
        let in_web = NewClone {
            repo_id: web.id,
            ..new_clone(&fixture, "in web")
        };
        let in_web = add_new(&store, &fixture, in_web).await;
        record(&store, &second, "SessionEnd", 1).await;
        record(&store, &first, "SessionEnd", 2).await;
        record(&store, &second, "SessionStart", 3).await;
        record(&store, &second, "SessionEnd", 4).await;
        record(&store, &in_web, "SessionEnd", 5).await;
        let ends = [&in_web, &second, &first].map(|clone| written(&lists(clone, "Go on.")));
        end_all(&store, &fixture, ends).await;

        let mut last = Vec::new();
        for repo in [fixture.repo, web.id, Ulid::generate()] {
            let left = store
                .last_handoff(HandoffsOf::Repo(repo), &[State::Written])
                .await
                .unwrap();
            last.push(left.map(|left| (left.handle, left.repo, left.handoff.at)));
        }

        assert_eq!(
            last,
            [
                Some((second.handle, "app".to_owned(), 4)),
                Some((in_web.handle, "web".to_owned(), 5)),
                None,
            ]
        );
    }

    #[tokio::test]
    async fn a_clone_keeps_the_handoff_it_started_with_and_names_the_clone_that_left_it() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let first = add(&store, &fixture, "first").await;
        record(&store, &first, "PreCompact", 1).await;
        let ends = [written(&lists(&first, "Add the tests."))];
        end_all(&store, &fixture, ends).await;
        let of = HandoffsOf::Clone(first.id);
        let left = store.last_handoff(of, &[State::Written]).await.unwrap();
        let second = NewClone {
            handoff: left.as_ref().map(|left| left.handoff.id),
            ..new_clone(&fixture, "second")
        };
        let second = add_new(&store, &fixture, second).await;
        record(&store, &first, "SessionEnd", 2).await;
        let ends = [written(&lists(&first, "Describe the export."))];
        end_all(&store, &fixture, ends).await;

        assert_eq!((first.from, second.from), (None, Some(first.handle)));
        assert_eq!(store.starting_handoff(first.id).await.unwrap(), None);
        assert!(left.is_some());
        assert_eq!(store.starting_handoff(second.id).await.unwrap(), left);
    }

    #[tokio::test]
    async fn a_failed_handoff_can_be_due_again_and_a_written_one_cannot() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "first").await;
        let other = add(&store, &fixture, "other").await;
        record(&store, &clone, "SessionEnd", 1).await;
        record(&store, &other, "SessionEnd", 2).await;
        let ends = [
            written(&lists(&other, "Add the tests.")),
            failed("Not logged in"),
        ];
        end_all(&store, &fixture, ends).await;

        for clone in [&clone, &other] {
            let of = HandoffsOf::Clone(clone.id);
            let last = store.last_handoff(of, &ANY).await.unwrap().unwrap();
            store.retry_handoff(last.handoff.id).await.unwrap();
        }

        assert_eq!(
            states(&dir),
            [state("SessionEnd", "due"), state("SessionEnd", "written")]
        );
    }

    #[tokio::test]
    async fn an_item_of_the_last_handoff_that_another_clone_left_has_its_handle_and_the_repo_of_that_clone()
     {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let web = store
            .add_repo(fixture.node, "app", new_repo("/code/web"))
            .await
            .unwrap()
            .unwrap();
        let in_web = NewClone {
            repo_id: web.id,
            ..new_clone(&fixture, "in web")
        };
        let in_web = add_new(&store, &fixture, in_web).await;
        let first = add(&store, &fixture, "first").await;
        let second = add(&store, &fixture, "second").await;
        record(&store, &second, "PreCompact", 1).await;
        let due = store.due_handoff(fixture.node).await.unwrap().unwrap();
        let mut lists = lists(&in_web, "Show the total.");
        for (text, clone) in [
            ("Add the tests.", &first),
            ("Describe the export.", &second),
        ] {
            lists.next_steps.push(HandoffItem {
                text: text.to_owned(),
                clone: clone.id,
            });
        }

        store
            .end_handoff(due.id, written(&lists), USED)
            .await
            .unwrap();

        let of = HandoffsOf::Clone(second.id);
        let left = store.last_handoff(of, &ANY).await.unwrap().unwrap();
        let last = left.handoff;
        assert_eq!(
            (last.compacted, last.state, last.cost_usd_micros, last.done),
            (true, State::Written, Some(1_412), lists.done)
        );
        let steps = [
            ("Show the total.", Some(in_web.handle)),
            ("Add the tests.", Some(first.handle)),
            ("Describe the export.", None),
        ];
        assert_eq!(
            last.next_steps,
            steps.map(|(text, from)| Item {
                text: text.to_owned(),
                from,
            })
        );
        assert_eq!(
            left.repos,
            BTreeMap::from([
                (in_web.handle, "web".to_owned()),
                (first.handle, "app".to_owned()),
            ])
        );
    }

    #[tokio::test]
    async fn each_turn_that_used_something_is_kept_with_its_session_and_time_also_a_failed_one() {
        let dir = TempDir::new().unwrap();
        let now = Arc::new(AtomicI64::new(NOW));
        let store = open_at(&dir, &now).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "first").await;
        record(&store, &clone, "SessionEnd", 1).await;
        let id = store.due_handoff(fixture.node).await.unwrap().unwrap().id;
        let logged = change_log(&dir).len();
        for (at, end, used) in [
            (NOW + 1, failed("Not logged in"), Usage::default()),
            (NOW + 2, failed("no answer"), USED),
            (NOW + 3, written(&lists(&clone, "Add the tests.")), USED),
        ] {
            now.store(at, Ordering::SeqCst);
            store.end_handoff(id, end, used).await.unwrap();
        }

        let turns: Vec<(String, String, String, i64, [i64; 5])> = sql(&dir)
            .prepare(
                "SELECT clone_id, session_id, kind, at, input_tokens, output_tokens, \
                 cache_read_tokens, cache_creation_tokens, cost_usd_micros FROM own_turn \
                 ORDER BY seq",
            )
            .unwrap()
            .query_map([], |row| {
                let used = [
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ];
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, used))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();

        let turn = |at| {
            (
                clone.id.to_string(),
                clone.sessions[0].id.to_string(),
                "handoff".to_owned(),
                at,
                [9_122, 150, 930, 8_597, 1_412],
            )
        };
        assert_eq!(turns, [turn(NOW + 2), turn(NOW + 3)]);
        assert_eq!(change_log(&dir).len(), logged + 3);
    }

    #[tokio::test]
    async fn names_the_handoff_when_it_ends_one_that_does_not_exist() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let id = Ulid::generate();

        let error = store
            .end_handoff(id, HandoffEnd::Skipped, USED)
            .await
            .unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            format!("cannot record the end of handoff {id}: no handoff {id}")
        );
    }
}
