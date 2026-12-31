use anyhow::Context as _;
use cloneyard_api::clone::{HookEvent, Mode, State};
use rusqlite::OptionalExtension as _;
use serde_json::json;
use ulid::Ulid;

use crate::clone::{mode_of, session, state_of};
use crate::store::{Store, ulid};
use crate::write::{Changes, Entity};

/// A hook event of a clone to add, as its spool holds it.
#[derive(Debug, Clone)]
pub struct NewHookEvent {
    pub clone_id: Ulid,
    /// The provider's id of the session the hook ran in.
    pub session: String,
    pub hook: String,
    pub tool: Option<String>,
    /// The provider's id of the tool call of a tool hook.
    pub tool_use_id: Option<String>,
    /// The command that the tool call runs, for a shell tool.
    pub command: Option<String>,
    /// The file that the tool call reads or changes, for a file tool.
    pub path: Option<String>,
    /// When the hook ran, in milliseconds since the Unix epoch.
    pub at: i64,
    /// The name of its file in the spool.
    pub file: String,
    pub payload: String,
    /// The state that the hook gives a clone that is working, blocked or idle.
    pub state: Option<State>,
    /// Whether a handoff of the clone and a search for decisions in its session are due with it.
    pub hands_off: bool,
}

/// Why a hook event was not added.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("no clone {0}")]
    UnknownClone(Ulid),
    #[error("session {session} belongs to clone {owner}")]
    ForeignSession { session: String, owner: Ulid },
}

impl Store {
    /// Adds hook events in order and in one transaction, and gives for each whether it was refused; an error leaves none of them.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn add_hook_events(
        &self,
        events: Vec<NewHookEvent>,
    ) -> anyhow::Result<Vec<Result<(), Refused>>> {
        self.write(move |changes| {
            events
                .into_iter()
                .map(|event| {
                    let (clone_id, file) = (event.clone_id, event.file.clone());
                    add(changes, event).with_context(|| {
                        format!("cannot add hook event {file:?} of clone {clone_id}")
                    })
                })
                .collect()
        })
        .await
        .context("cannot add hook events")
    }

    /// The last `limit` hook events of clone `clone_id`, oldest first.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid id.
    pub async fn hook_events(&self, clone_id: Ulid, limit: u32) -> anyhow::Result<Vec<HookEvent>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT hook_event.id, hook_event.at, session.provider_id, hook_event.hook, \
                 hook_event.tool FROM hook_event \
                 JOIN session ON session.id = hook_event.session_id \
                 WHERE hook_event.clone_id = ?1 ORDER BY hook_event.seq DESC LIMIT ?2",
            )?;
            let rows = statement.query_map((clone_id.to_string(), limit), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?;
            let mut events = rows
                .map(|row| {
                    let (id, at, session, hook, tool) = row?;
                    Ok(HookEvent {
                        id: ulid(&id)?,
                        at,
                        session,
                        hook,
                        tool,
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            events.reverse();
            Ok(events)
        })
        .await
        .with_context(|| format!("cannot read the hook events of clone {clone_id}"))
    }
}

/// Adds a hook event of a clone, with its session when that is new and the handoff and the search for decisions that are due with it, and gives a headless clone the event's state, unless it is `error` or has ended; a file the clone's events already have adds nothing.
fn add(changes: &mut Changes<'_>, event: NewHookEvent) -> anyhow::Result<Result<(), Refused>> {
    let NewHookEvent {
        clone_id,
        session: provider_id,
        hook,
        tool,
        tool_use_id,
        command,
        path,
        at,
        file,
        payload,
        state,
        hands_off,
    } = event;
    let current: Option<(String, String)> = changes
        .query_row(
            "SELECT state, mode FROM clone WHERE id = ?1",
            [clone_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((current, mode)) = current else {
        return Ok(Err(Refused::UnknownClone(clone_id)));
    };
    let taken: bool = changes.query_row(
        "SELECT EXISTS (SELECT 1 FROM hook_event WHERE clone_id = ?1 AND file = ?2)",
        (clone_id.to_string(), &file),
        |row| row.get(0),
    )?;
    if taken {
        return Ok(Ok(()));
    }
    let session_id = match session(changes, clone_id, &provider_id)? {
        Ok(id) => id,
        Err(owner) => {
            return Ok(Err(Refused::ForeignSession {
                session: provider_id,
                owner,
            }));
        }
    };
    let id = Ulid::generate();
    changes.append(
        "hook_event",
        &[
            ("id", json!(id)),
            ("clone_id", json!(clone_id)),
            ("session_id", json!(session_id)),
            ("hook", json!(hook)),
            ("tool", json!(tool)),
            ("tool_use_id", json!(tool_use_id)),
            ("command", json!(command)),
            ("path", json!(path)),
            ("at", json!(at)),
            ("file", json!(file)),
            ("payload", json!(payload)),
        ],
    )?;
    if hands_off {
        for entity in [Entity::Handoff, Entity::DecisionSearch] {
            changes.insert(
                entity,
                &[
                    ("id", json!(Ulid::generate())),
                    ("clone_id", json!(clone_id)),
                    ("event_id", json!(id)),
                    ("state", json!("due")),
                ],
            )?;
        }
    }
    let current = state_of(&current)?;
    // An interactive clone's terminal gives its state, as a rejected permission fires no `Stop`.
    if let Some(state) = state
        && mode_of(&mode)? == Mode::Headless
        && (current.in_turn() || current == State::Idle)
        && state != current
    {
        changes.update(
            Entity::Clone,
            &[("id", json!(clone_id)), ("state", json!(state))],
        )?;
    }
    Ok(Ok(()))
}

#[cfg(test)]
pub(crate) mod tests {
    use cloneyard_api::clone::{Clone, HookEvent, Mode, State};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::{NewHookEvent, Refused};
    use crate::Store;
    use crate::clone::tests::{Fixture, add, add_in, fixture};
    use crate::store::tests::{change_log, open, sql};

    pub(crate) fn event(clone: &Clone, session: &str, hook: &str, file: &str) -> NewHookEvent {
        NewHookEvent {
            clone_id: clone.id,
            session: session.to_owned(),
            hook: hook.to_owned(),
            tool: None,
            tool_use_id: None,
            command: None,
            path: None,
            at: 1_764_000_000_000,
            file: file.to_owned(),
            payload: json!({"session_id": session}).to_string(),
            state: None,
            hands_off: false,
        }
    }

    pub(crate) async fn add_event(store: &Store, event: NewHookEvent) -> Result<(), Refused> {
        let mut added = store.add_hook_events(vec![event]).await.unwrap();
        assert_eq!(added.len(), 1);
        added.remove(0)
    }

    async fn with_clone(dir: &TempDir) -> (Store, Fixture, Clone) {
        let store = open(dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "first").await;
        (store, fixture, clone)
    }

    fn hooks(events: &[HookEvent]) -> Vec<(&str, &str)> {
        events
            .iter()
            .map(|event| (event.hook.as_str(), event.session.as_str()))
            .collect()
    }

    #[tokio::test]
    async fn adds_events_with_their_session_and_tool_and_reads_the_last_ones_oldest_first() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        for (session, hook, file) in [
            ("first", "SessionStart", "1"),
            ("first", "PreToolUse", "2"),
            ("second", "SessionStart", "3"),
            ("second", "Stop", "4"),
        ] {
            let mut event = event(&clone, session, hook, file);
            event.tool = (hook == "PreToolUse").then(|| "Bash".to_owned());
            add_event(&store, event).await.unwrap();
        }

        let last = store.hook_events(clone.id, 3).await.unwrap();
        let all = store.hook_events(clone.id, 10).await.unwrap();

        let sessions: Vec<String> = store
            .clone_by_handle(fixture.node, clone.handle)
            .await
            .unwrap()
            .unwrap()
            .sessions
            .into_iter()
            .map(|session| session.provider_id)
            .collect();
        assert_eq!(
            hooks(&last),
            [
                ("PreToolUse", "first"),
                ("SessionStart", "second"),
                ("Stop", "second")
            ]
        );
        assert_eq!(all.len(), 4);
        assert_eq!(
            (all[1].tool.as_deref(), all[1].at),
            (Some("Bash"), 1_764_000_000_000)
        );
        assert_eq!(sessions, ["first", "second"]);
        let payload: String = sql(&dir)
            .query_row(
                "SELECT payload FROM hook_event WHERE file = '4'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&payload).unwrap(),
            json!({"session_id": "second"})
        );
    }

    #[tokio::test]
    async fn a_tool_hook_keeps_the_id_and_the_command_or_path_of_its_call() {
        let dir = TempDir::new().unwrap();
        let (store, _, clone) = with_clone(&dir).await;
        let mut bash = event(&clone, "first", "PreToolUse", "1");
        bash.tool_use_id = Some("toolu_01".to_owned());
        bash.command = Some("cargo test".to_owned());
        let mut read = event(&clone, "first", "PreToolUse", "2");
        read.tool_use_id = Some("toolu_02".to_owned());
        read.path = Some("/c/README.md".to_owned());

        for event in [bash, read, event(&clone, "first", "Stop", "3")] {
            add_event(&store, event).await.unwrap();
        }

        let connection = sql(&dir);
        let mut statement = connection
            .prepare("SELECT tool_use_id, command, path FROM hook_event ORDER BY seq")
            .unwrap();
        let calls: Vec<(Option<String>, Option<String>, Option<String>)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let text = |text: &str| Some(text.to_owned());
        assert_eq!(
            calls,
            [
                (text("toolu_01"), text("cargo test"), None),
                (text("toolu_02"), None, text("/c/README.md")),
                (None, None, None),
            ]
        );
    }

    #[tokio::test]
    async fn the_same_file_twice_adds_one_event() {
        let dir = TempDir::new().unwrap();
        let (store, _, clone) = with_clone(&dir).await;

        for _ in 0..2 {
            add_event(&store, event(&clone, "first", "Stop", "1"))
                .await
                .unwrap();
        }

        assert_eq!(store.hook_events(clone.id, 10).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn refuses_an_event_of_an_unknown_clone_or_with_another_clones_session_and_writes_nothing()
     {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        let other = add(&store, &fixture, "other").await;
        let unknown = Ulid::generate();
        let logged = change_log(&dir).len();

        let foreign = add_event(&store, event(&clone, "other", "Stop", "1")).await;
        let mut lost = event(&clone, "first", "Stop", "2");
        lost.clone_id = unknown;
        let lost = add_event(&store, lost).await;

        assert_eq!(
            foreign,
            Err(Refused::ForeignSession {
                session: "other".to_owned(),
                owner: other.id
            })
        );
        assert_eq!(lost, Err(Refused::UnknownClone(unknown)));
        assert_eq!(
            foreign.unwrap_err().to_string(),
            format!("session other belongs to clone {}", other.id)
        );
        assert_eq!(store.hook_events(clone.id, 10).await.unwrap(), []);
        assert_eq!(change_log(&dir).len(), logged);
    }

    #[tokio::test]
    async fn a_clone_takes_the_state_of_its_hooks_unless_it_is_error_or_has_ended() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        let mut states = Vec::new();
        for (file, state) in [
            ("1", Some(State::Blocked)),
            ("2", Some(State::Working)),
            ("3", None),
            ("4", Some(State::Idle)),
        ] {
            let mut event = event(&clone, "first", "Notification", file);
            event.state = state;
            add_event(&store, event).await.unwrap();
            let shown = store
                .clone_by_handle(fixture.node, clone.handle)
                .await
                .unwrap()
                .unwrap();
            states.push(shown.state);
        }
        let mut kept = Vec::new();
        for (file, state) in [
            ("5", State::Error),
            ("6", State::Done),
            ("7", State::Stopped),
        ] {
            store.set_clone_state(clone.id, state, None).await.unwrap();
            let mut late = event(&clone, "first", "Stop", file);
            late.state = Some(State::Idle);

            add_event(&store, late).await.unwrap();

            let shown = store
                .clone_by_handle(fixture.node, clone.handle)
                .await
                .unwrap()
                .unwrap();
            kept.push(shown.state);
        }
        assert_eq!(
            states,
            [State::Blocked, State::Working, State::Working, State::Idle]
        );
        assert_eq!(kept, [State::Error, State::Done, State::Stopped]);
    }

    #[tokio::test]
    async fn a_hook_of_an_interactive_clone_is_recorded_and_leaves_its_state() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, _) = with_clone(&dir).await;
        let clone = add_in(&store, &fixture, "terminal", Mode::Interactive).await;
        let mut stop = event(&clone, "terminal", "Stop", "1");
        stop.state = Some(State::Idle);

        add_event(&store, stop).await.unwrap();

        let shown = store
            .clone_by_handle(fixture.node, clone.handle)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(shown.state, State::Working);
        assert_eq!(
            hooks(&store.hook_events(clone.id, 10).await.unwrap()),
            [("Stop", "terminal")]
        );
    }

    #[tokio::test]
    async fn the_change_log_takes_the_new_session_and_state_but_not_the_event() {
        let dir = TempDir::new().unwrap();
        let (store, _, clone) = with_clone(&dir).await;
        let before = change_log(&dir).len();
        let mut stop = event(&clone, "second", "Stop", "1");
        stop.state = Some(State::Idle);

        add_event(&store, stop).await.unwrap();

        let logged: Vec<(String, Value)> = change_log(&dir)
            .into_iter()
            .skip(before)
            .map(|logged| (logged.entity, logged.fields))
            .collect();
        assert_eq!(logged.len(), 2);
        assert_eq!(logged[0].0, "session");
        assert_eq!(logged[0].1["provider_id"], json!("second"));
        assert_eq!(
            logged[1],
            ("clone".to_owned(), json!({"id": clone.id, "state": "idle"}))
        );
    }

    #[tokio::test]
    async fn adding_a_session_the_clone_has_adds_nothing_and_one_of_another_clone_is_an_error() {
        let dir = TempDir::new().unwrap();
        let (store, fixture, clone) = with_clone(&dir).await;
        let other = add(&store, &fixture, "other").await;

        store.add_session(clone.id, "first").await.unwrap();
        let error = store.add_session(clone.id, "other").await.unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            format!(
                "cannot add a session to clone {}: session other belongs to clone {}",
                clone.id, other.id
            )
        );
        let shown = store
            .clone_by_handle(fixture.node, clone.handle)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(shown.sessions.len(), 1);
    }
}
