use anyhow::Context as _;
use cloneyard_api::clone::Handle;
use rusqlite::{Connection, OptionalExtension as _};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use ulid::Ulid;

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

/// What became of a due handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffEnd {
    Written {
        lists: HandoffLists,
        cost_usd_micros: i64,
    },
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

    /// Records what became of due handoff `id`; one that is written also covers the older ones its clone has due, which become skipped.
    ///
    /// # Errors
    ///
    /// When there is no such handoff, or the database can't be read or written.
    pub async fn end_handoff(&self, id: Ulid, end: HandoffEnd) -> anyhow::Result<()> {
        self.write(move |changes| {
            let mut fields = vec![("id", json!(id))];
            let written = matches!(end, HandoffEnd::Written { .. });
            match end {
                HandoffEnd::Written {
                    lists,
                    cost_usd_micros,
                } => fields.extend([
                    ("state", json!("written")),
                    ("done", json!(lists.done)),
                    ("in_progress", json!(lists.in_progress)),
                    ("next_steps", json!(lists.next_steps)),
                    ("open_questions", json!(lists.open_questions)),
                    ("cost_usd_micros", json!(cost_usd_micros)),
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
mod tests {
    use cloneyard_api::clone::Clone;
    use serde_json::json;
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::{HandoffEnd, HandoffItem, HandoffLists};
    use crate::clone::tests::{add, add_new, fixture, new_clone};
    use crate::hook::tests::event;
    use crate::store::tests::{change_log, open, sql};
    use crate::{NewClone, Store};

    /// Adds an event of `clone` at `at`, which is its payload too, and hands off when the session ends or is compacted.
    async fn record(store: &Store, clone: &Clone, hook: &str, at: i64) {
        let session = &clone.sessions[0].provider_id;
        let mut event = event(clone, session, hook, &at.to_string());
        event.at = at;
        event.payload = at.to_string();
        event.hands_off = matches!(hook, "SessionEnd" | "PreCompact");
        store.add_hook_event(event).await.unwrap().unwrap();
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

    fn events(events: &[(&str, i64)]) -> Vec<(String, String)> {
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
        HandoffEnd::Written {
            lists: lists.clone(),
            cost_usd_micros: 1_412,
        }
    }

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
        let logged = change_log(&dir);
        assert_eq!(logged.len(), before + 2);
        assert_eq!(
            (
                logged[before + 1].entity.as_str(),
                &logged[before + 1].fields
            ),
            (
                "handoff",
                &json!({"id": id, "clone_id": clone.id, "event_id": event_id, "state": "due"})
            )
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
        store.add_hook_event(foreign).await.unwrap().unwrap_err();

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
        store.end_handoff(first.id, written(&lists)).await.unwrap();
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
        store.end_handoff(handoff, written(&lists)).await.unwrap();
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
        let failed = HandoffEnd::Failed {
            reason: "Not logged in".to_owned(),
        };
        for (at, end) in [(1, failed), (2, HandoffEnd::Skipped)] {
            record(&store, &clone, "PreCompact", at).await;
            let due = store.due_handoff(fixture.node).await.unwrap().unwrap();
            store.end_handoff(due.id, end).await.unwrap();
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
            .end_handoff(newest.id, written(&lists(&clone, "Add the tests.")))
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

    #[tokio::test]
    async fn names_the_handoff_when_it_ends_one_that_does_not_exist() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let id = Ulid::generate();

        let error = store
            .end_handoff(id, HandoffEnd::Skipped)
            .await
            .unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            format!("cannot record the end of handoff {id}: no handoff {id}")
        );
    }
}
