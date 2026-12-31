//! What the node no longer keeps: the hook events and telemetry of old days, of which only the usage stays.

use anyhow::Context as _;
use serde_json::{Value, json};
use ulid::Ulid;

use crate::clone::{USAGE, sums};
use crate::store::Store;
use crate::usage::DAY;
use crate::write::Changes;

/// The most rows of a table that one transaction drops, as the database's other work waits for it.
const LIMIT: u16 = 1_000;

/// The hook events from before `?1` that nothing reads any more, the oldest `?2` of them. A clone's events are read by its due handoffs and searches for decisions and, until it has ended, by those still to come: each from the last one that was written or done. The event that a handoff or a search is about stays.
const READ_EVENTS: &str = "\
    WITH clone_read AS MATERIALIZED ( \
        SELECT clone.id AS clone_id, CASE \
            WHEN clone.state IN ('stopped', 'done') \
                AND NOT EXISTS (SELECT 1 FROM handoff \
                    WHERE handoff.clone_id = clone.id AND handoff.state = 'due') \
                AND NOT EXISTS (SELECT 1 FROM decision_search \
                    WHERE decision_search.clone_id = clone.id AND decision_search.state = 'due') \
            THEN 9223372036854775807 \
            ELSE MIN( \
                COALESCE((SELECT MAX(last.seq) FROM handoff \
                    JOIN hook_event AS last ON last.id = handoff.event_id \
                    WHERE handoff.clone_id = clone.id AND handoff.state = 'written'), 0), \
                COALESCE((SELECT MAX(last.seq) FROM decision_search \
                    JOIN hook_event AS last ON last.id = decision_search.event_id \
                    WHERE decision_search.clone_id = clone.id AND decision_search.state = 'done'), 0)) \
            END AS up_to FROM clone \
    ) \
    SELECT hook_event.seq FROM hook_event \
    JOIN clone_read ON clone_read.clone_id = hook_event.clone_id \
    WHERE hook_event.at < ?1 AND hook_event.seq <= clone_read.up_to \
    AND NOT EXISTS (SELECT 1 FROM handoff WHERE handoff.event_id = hook_event.id) \
    AND NOT EXISTS (SELECT 1 FROM decision_search WHERE decision_search.event_id = hook_event.id) \
    ORDER BY hook_event.seq LIMIT ?2";

impl Store {
    /// Drops hook events and telemetry from before day `day`, counted from the Unix epoch in UTC, and keeps what the dropped model requests used per session and day; a clone's hook events stay while a handoff or a search for decisions still has to read them. One call drops some of them, in one transaction, and gives how many, so 0 says that none is left.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn drop_before(&self, day: i64) -> anyhow::Result<usize> {
        self.write(move |changes| {
            let old = (day.saturating_mul(DAY), LIMIT);
            let mut dropped = drop_requests(changes, old)?;
            for table in ["api_error", "tool_result", "tool_decision"] {
                dropped += changes.drop_rows(table, &oldest(table), old)?;
            }
            // Last, as a tool call takes its command or path from its hook event.
            dropped += changes.drop_rows("hook_event", READ_EVENTS, old)?;
            Ok(dropped)
        })
        .await
        .context("cannot drop old hook events and telemetry")
    }
}

/// The SQL of the oldest `?2` rows of `table` from before `?1`.
fn oldest(table: &str) -> String {
    format!("SELECT seq FROM {table} WHERE at < ?1 ORDER BY seq LIMIT ?2")
}

fn drop_requests(changes: &mut Changes<'_>, old: (i64, u16)) -> anyhow::Result<usize> {
    let oldest = oldest("api_request");
    let days: Vec<(String, String, i64, [i64; 5])> = changes.query_rows(
        &format!(
            "SELECT clone_id, session_id, at / {DAY} AS day, {} FROM api_request \
             WHERE seq IN ({oldest}) GROUP BY session_id, day",
            sums("api_request")
        ),
        old,
        |row| {
            let sums = [
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ];
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, sums))
        },
    )?;
    for (clone_id, session_id, day, sums) in days {
        let mut fields: Vec<(&str, Value)> = vec![
            ("id", json!(Ulid::generate())),
            ("clone_id", json!(clone_id)),
            ("session_id", json!(session_id)),
            ("day", json!(day)),
        ];
        fields.extend(USAGE.into_iter().zip(sums.map(|sum| json!(sum))));
        changes.append("usage_day", &fields)?;
    }
    Ok(changes.drop_rows("api_request", &oldest, old)?)
}

#[cfg(test)]
mod tests {
    use cloneyard_api::clone::{Clone, State, Usage};
    use tempfile::TempDir;

    use super::LIMIT;
    use crate::clone::tests::{Fixture, add, fixture};
    use crate::handoff::tests::{events, record};
    use crate::store::tests::{change_log, open, sql};
    use crate::usage::DAY;
    use crate::{
        ApiError, ApiRequest, HandoffEnd, HandoffLists, NewTelemetry, SearchEnd, Store,
        TelemetryEvent, ToolDecision, ToolResult,
    };

    async fn drop_all(store: &Store, day: i64) -> usize {
        let mut dropped = 0;
        loop {
            match store.drop_before(day).await.unwrap() {
                0 => return dropped,
                more => dropped += more,
            }
        }
    }

    fn request(session: &str, at: i64, tokens: i64) -> NewTelemetry {
        NewTelemetry {
            session: session.to_owned(),
            at,
            event: TelemetryEvent::ApiRequest(ApiRequest {
                request_id: None,
                model: None,
                input_tokens: tokens,
                output_tokens: 2,
                cache_read_tokens: 3,
                cache_creation_tokens: 4,
                cost_usd_micros: 5,
                duration_ms: None,
            }),
        }
    }

    async fn send(store: &Store, clone: &Clone, records: Vec<NewTelemetry>) {
        assert_eq!(store.add_telemetry(clone.id, records).await.unwrap(), []);
    }

    async fn totals(store: &Store, fixture: &Fixture) -> (Vec<Clone>, Usage) {
        let projects = store.project_usage(fixture.node, 0, None).await.unwrap();
        (
            store.clones(fixture.node).await.unwrap(),
            projects[0].clones,
        )
    }

    fn count(dir: &TempDir, table: &str) -> i64 {
        sql(dir)
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn the_requests_of_old_days_go_and_the_usage_stays_also_that_of_a_late_one() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "s1").await;
        let other = add(&store, &fixture, "s3").await;
        let requests = [("s1", 0), ("s1", 1), ("s1", DAY), ("s2", 2 * DAY - 1)]
            .map(|(session, at)| request(session, at, 10 + at))
            .to_vec();
        send(&store, &clone, requests).await;
        send(&store, &clone, vec![request("s2", 2 * DAY, 7)]).await;
        send(&store, &other, vec![request("s3", 5, 1)]).await;
        let before = totals(&store, &fixture).await;
        let logged = change_log(&dir).len();

        let dropped = drop_all(&store, 2).await;

        assert_eq!(dropped, 5);
        assert_eq!(totals(&store, &fixture).await, before);
        assert_eq!(count(&dir, "api_request"), 1);
        assert_eq!(count(&dir, "usage_day"), 4);
        assert_eq!(change_log(&dir).len(), logged);

        send(&store, &clone, vec![request("s1", 2, 100)]).await;
        let before = totals(&store, &fixture).await;
        assert_eq!(drop_all(&store, 2).await, 1);
        assert_eq!(totals(&store, &fixture).await, before);
    }

    #[tokio::test]
    async fn sums_out_of_range_are_the_same_after_their_requests_go() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "s1").await;
        let requests = ["s1", "s1", "s2"].map(|session| request(session, 0, i64::MAX));
        send(&store, &clone, requests.to_vec()).await;
        sql(&dir)
            .execute("UPDATE api_request SET output_tokens = -5", [])
            .unwrap();
        let before = totals(&store, &fixture).await;

        assert_eq!(drop_all(&store, 1).await, 3);

        assert_eq!(totals(&store, &fixture).await, before);
    }

    #[tokio::test]
    async fn one_call_drops_a_limited_number_of_requests_and_the_next_ones_the_rest() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "s1").await;
        send(
            &store,
            &clone,
            vec![request("s1", 0, 1); usize::from(LIMIT) + 1],
        )
        .await;
        let before = totals(&store, &fixture).await;

        let mut dropped = Vec::new();
        for _ in 0..3 {
            dropped.push(store.drop_before(1).await.unwrap());
        }

        assert_eq!(dropped, [usize::from(LIMIT), 1, 0]);
        assert_eq!(totals(&store, &fixture).await, before);
    }

    #[tokio::test]
    async fn the_tool_calls_and_errors_of_old_days_go() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let clone = add(&store, &fixture(&store).await, "s1").await;
        let events = [
            TelemetryEvent::ApiError(ApiError {
                request_id: None,
                model: None,
                error: None,
                status_code: Some(529),
                attempt: None,
                duration_ms: None,
            }),
            TelemetryEvent::ToolResult(ToolResult {
                tool_use_id: None,
                tool_name: "Bash".to_owned(),
                success: true,
                duration_ms: None,
                error_type: None,
                input_size_bytes: None,
                result_size_bytes: None,
            }),
            TelemetryEvent::ToolDecision(ToolDecision {
                tool_use_id: None,
                tool_name: "Bash".to_owned(),
                decision: "accept".to_owned(),
                source: None,
            }),
        ];
        for at in [DAY - 1, DAY] {
            let records = events.clone().map(|event| NewTelemetry {
                session: "s1".to_owned(),
                at,
                event,
            });
            send(&store, &clone, records.to_vec()).await;
        }

        assert_eq!(drop_all(&store, 1).await, 3);

        let left = ["api_error", "tool_result", "tool_decision"].map(|table| count(&dir, table));
        assert_eq!(left, [1, 1, 1]);
    }

    /// The times of the hook events of `clone`.
    fn times(dir: &TempDir, clone: &Clone) -> Vec<i64> {
        sql(dir)
            .prepare("SELECT at FROM hook_event WHERE clone_id = ?1 ORDER BY seq")
            .unwrap()
            .query_map([clone.id.to_string()], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[tokio::test]
    async fn the_hook_events_of_old_days_go_once_every_handoff_and_search_has_read_them() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        // Each clone has a `Stop` at 1, 3, 5 and `DAY`, and at 2 and 4 an end of its session with the given handoff and search.
        let cases = [
            (
                State::Done,
                [("written", "done"), ("written", "done")],
                vec![2, 4, DAY],
            ),
            (
                State::Stopped,
                [("failed", "failed"), ("skipped", "skipped")],
                vec![2, 4, DAY],
            ),
            (
                State::Done,
                [("written", "done"), ("due", "done")],
                vec![2, 3, 4, 5, DAY],
            ),
            (
                State::Done,
                [("written", "done"), ("written", "due")],
                vec![2, 3, 4, 5, DAY],
            ),
            (
                State::Idle,
                [("written", "done"), ("written", "done")],
                vec![2, 4, 5, DAY],
            ),
            (
                State::Idle,
                [("written", "done"), ("written", "failed")],
                vec![2, 3, 4, 5, DAY],
            ),
            (
                State::Error,
                [("written", "skipped"), ("written", "failed")],
                vec![1, 2, 3, 4, 5, DAY],
            ),
            (
                State::Working,
                [("failed", "done"), ("skipped", "done")],
                vec![1, 2, 3, 4, 5, DAY],
            ),
        ];
        let mut clones = Vec::new();
        for (number, (state, ends, _)) in cases.iter().enumerate() {
            let clone = add(&store, &fixture, &number.to_string()).await;
            for at in 1..=5 {
                let hook = if at % 2 == 0 { "SessionEnd" } else { "Stop" };
                record(&store, &clone, hook, at).await;
            }
            record(&store, &clone, "Stop", DAY).await;
            for (at, (handoff, search)) in [2, 4].into_iter().zip(ends) {
                for (table, state) in [("handoff", handoff), ("decision_search", search)] {
                    sql(&dir)
                        .execute(
                            &format!(
                                "UPDATE {table} SET state = ?1 WHERE event_id = \
                                 (SELECT id FROM hook_event WHERE clone_id = ?2 AND at = ?3)"
                            ),
                            (state, clone.id.to_string(), at),
                        )
                        .unwrap();
                }
            }
            store.set_clone_state(clone.id, *state, None).await.unwrap();
            clones.push(clone);
        }

        drop_all(&store, 1).await;

        let left: Vec<_> = clones.iter().map(|clone| times(&dir, clone)).collect();
        assert_eq!(left, cases.map(|(_, _, left)| left));
    }

    #[tokio::test]
    async fn a_clone_that_was_idle_for_long_still_hands_off_its_whole_session_also_once_removed() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "s1").await;
        record(&store, &clone, "UserPromptSubmit", 1).await;
        record(&store, &clone, "Stop", 2).await;
        store
            .set_clone_state(clone.id, State::Idle, None)
            .await
            .unwrap();
        let session = events(&[("UserPromptSubmit", 1), ("Stop", 2), ("SessionEnd", DAY)]);

        drop_all(&store, 1).await;
        record(&store, &clone, "SessionEnd", DAY).await;
        store
            .set_clone_state(clone.id, State::Stopped, None)
            .await
            .unwrap();
        store.remove_clone(clone.id).await.unwrap().unwrap();
        drop_all(&store, 2).await;
        let handoff = store.due_handoff(fixture.node).await.unwrap().unwrap();
        let written = HandoffEnd::Written(HandoffLists::default());
        store
            .end_handoff(handoff.id, written, Usage::default())
            .await
            .unwrap();
        drop_all(&store, 2).await;
        let search = store.due_search(fixture.node).await.unwrap().unwrap();
        let done = SearchEnd::Done(Vec::new());
        store
            .end_search(search.id, done, Usage::default())
            .await
            .unwrap();
        drop_all(&store, 2).await;

        assert_eq!(handoff.events, session);
        assert_eq!(search.events, session);
        assert_eq!(times(&dir, &clone), [DAY]);
    }
}
