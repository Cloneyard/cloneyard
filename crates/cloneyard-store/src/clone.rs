use anyhow::{Context as _, bail};
use cloneyard_api::clone::{Clone, Handle, Mode, Session, State, Usage};
use rusqlite::{Connection, OptionalExtension as _, Params};
use serde_json::{Value, json};
use ulid::Ulid;

use crate::hook::Refused;
use crate::removal::repo_is_removed;
use crate::store::{Store, ulid};
use crate::write::{Changes, Entity};

/// The SQL of the sessions of a clone, each with the sums of what its model requests used, those that are no longer kept included.
fn sessions_sql() -> String {
    // A join with the union of both tables would build that union again for every clone.
    let used = |join: &str, table: &str| {
        format!(
            "SELECT session.id, session.rowid AS started, session.provider_id, {} FROM session \
             {join} {table} ON {table}.session_id = session.id WHERE session.clone_id = ?1",
            USAGE.join(", ")
        )
    };
    format!(
        "SELECT id, provider_id, {} FROM ({} UNION ALL {}) AS used GROUP BY id ORDER BY started",
        sums("used"),
        used("LEFT JOIN", "api_request"),
        used("JOIN", "usage_day")
    )
}

/// A clone to add, without its handle and its branch, which the node's next handle decides.
#[derive(Debug, Clone)]
pub struct NewClone {
    pub id: Ulid,
    pub project_id: Ulid,
    pub repo_id: Ulid,
    pub account_id: Ulid,
    pub mode: Mode,
    /// The path of its checkout on the node.
    pub checkout: String,
    /// The provider's id of its first session.
    pub session: String,
    /// Whether it runs without the sandbox.
    pub unsandboxed: bool,
    /// The handoff it starts with.
    pub handoff: Option<Ulid>,
}

impl Store {
    /// Adds a `working` clone on node `node_id` with the node's next handle, the branch that `branch` names for that handle, and its first session, or nothing and gives `None` when its repo is removed.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn add_clone(
        &self,
        node_id: Ulid,
        clone: NewClone,
        branch: impl FnOnce(Handle) -> String + Send + 'static,
    ) -> anyhow::Result<Option<Clone>> {
        let id = clone.id;
        let added = self
            .write(move |changes| {
                if repo_is_removed(changes, &clone.repo_id.to_string())? {
                    return Ok(false);
                }
                let number = changes.next_number("clone_handle")?;
                let handle = Handle::new(
                    u32::try_from(number)
                        .with_context(|| format!("no handle left after {number}"))?,
                );
                changes.insert(
                    Entity::Clone,
                    &[
                        ("id", json!(clone.id)),
                        ("node_id", json!(node_id)),
                        ("handle", json!(number)),
                        ("project_id", json!(clone.project_id)),
                        ("repo_id", json!(clone.repo_id)),
                        ("account_id", json!(clone.account_id)),
                        ("mode", json!(clone.mode)),
                        ("state", json!(State::Working)),
                        ("reason", Value::Null),
                        ("branch", json!(branch(handle))),
                        ("checkout", json!(clone.checkout)),
                        ("unsandboxed", json!(clone.unsandboxed)),
                        ("handoff_id", json!(clone.handoff)),
                    ],
                )?;
                changes.insert(
                    Entity::Session,
                    &[
                        ("id", json!(Ulid::generate())),
                        ("clone_id", json!(clone.id)),
                        ("provider_id", json!(clone.session)),
                    ],
                )?;
                Ok(true)
            })
            .await
            .context("cannot add a clone")?;
        if !added {
            return Ok(None);
        }
        let clone = self
            .call(move |connection| read(connection, "clone.id = ?1", [id.to_string()]))
            .await
            .with_context(|| format!("cannot read clone {id}"))?;
        clone
            .into_iter()
            .next()
            .with_context(|| format!("no clone {id}"))
            .map(Some)
    }

    /// Sets the state of clone `id`, with `reason` for `error`.
    ///
    /// # Errors
    ///
    /// When there is no such clone, or the database can't be written.
    pub async fn set_clone_state(
        &self,
        id: Ulid,
        state: State,
        reason: Option<String>,
    ) -> anyhow::Result<()> {
        self.write(move |changes| {
            changes.update(
                Entity::Clone,
                &[
                    ("id", json!(id)),
                    ("state", json!(state)),
                    ("reason", json!(reason)),
                ],
            )
        })
        .await
        .with_context(|| format!("cannot set the state of clone {id}"))
    }

    /// Starts a turn of clone `id`: sets it to `working`, without a reason, when it is `idle` or `error`, and gives the state it is in when it is in any other.
    ///
    /// # Errors
    ///
    /// When there is no such clone, or the database can't be read or written.
    pub async fn start_turn(&self, id: Ulid) -> anyhow::Result<Result<(), State>> {
        self.write(move |changes| {
            let state: Option<String> = changes
                .query_row(
                    "SELECT state FROM clone WHERE id = ?1",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            let state = state_of(&state.with_context(|| format!("no clone {id}"))?)?;
            if !matches!(state, State::Idle | State::Error) {
                return Ok(Err(state));
            }
            changes.update(
                Entity::Clone,
                &[
                    ("id", json!(id)),
                    ("state", json!(State::Working)),
                    ("reason", Value::Null),
                ],
            )?;
            Ok(Ok(()))
        })
        .await
        .with_context(|| format!("cannot start a turn of clone {id}"))
    }

    /// Gives clone `id` a state that its terminal reported, without a reason, over `error` too, unless it has ended.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn set_terminal_state(
        &self,
        id: Ulid,
        state: State,
    ) -> anyhow::Result<Result<(), Refused>> {
        self.write(move |changes| {
            let current: Option<(String, Option<String>)> = changes
                .query_row(
                    "SELECT state, reason FROM clone WHERE id = ?1",
                    [id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((current, reason)) = current else {
                return Ok(Err(Refused::UnknownClone(id)));
            };
            let current = state_of(&current)?;
            if !current.ended() && (current != state || reason.is_some()) {
                changes.update(
                    Entity::Clone,
                    &[
                        ("id", json!(id)),
                        ("state", json!(state)),
                        ("reason", Value::Null),
                    ],
                )?;
            }
            Ok(Ok(()))
        })
        .await
        .with_context(|| format!("cannot set the state of clone {id}"))
    }

    /// Sets clone `id` to `error` with `reason` when it is in a turn, `working` or `blocked`, and tells whether it was.
    ///
    /// # Errors
    ///
    /// When there is no such clone, or the database can't be read or written.
    pub async fn cut_turn(&self, id: Ulid, reason: String) -> anyhow::Result<bool> {
        self.write(move |changes| {
            let state: Option<String> = changes
                .query_row(
                    "SELECT state FROM clone WHERE id = ?1",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            let state = state_of(&state.with_context(|| format!("no clone {id}"))?)?;
            if !state.in_turn() {
                return Ok(false);
            }
            changes.update(
                Entity::Clone,
                &[
                    ("id", json!(id)),
                    ("state", json!(State::Error)),
                    ("reason", json!(reason)),
                ],
            )?;
            Ok(true)
        })
        .await
        .with_context(|| format!("cannot cut the turn of clone {id}"))
    }

    /// Adds a session with the provider's id `provider_id` to clone `clone_id`, unless the clone has it already.
    ///
    /// # Errors
    ///
    /// When there is no such clone, another clone has the session, or the database can't be written.
    pub async fn add_session(&self, clone_id: Ulid, provider_id: &str) -> anyhow::Result<()> {
        let provider_id = provider_id.to_owned();
        self.write(
            move |changes| match session(changes, clone_id, &provider_id)? {
                Ok(_) => Ok(()),
                Err(owner) => bail!("session {provider_id} belongs to clone {owner}"),
            },
        )
        .await
        .with_context(|| format!("cannot add a session to clone {clone_id}"))
    }

    /// Marks clone `id` as removed when it has ended, so that `clones` and `clone_by_handle` leave it out, and gives the state it is in when it hasn't.
    ///
    /// # Errors
    ///
    /// When there is no such clone, or the database can't be read or written.
    pub async fn remove_clone(&self, id: Ulid) -> anyhow::Result<Result<(), State>> {
        self.write(move |changes| {
            let state: Option<String> = changes
                .query_row(
                    "SELECT state FROM clone WHERE id = ?1",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            let state = state_of(&state.with_context(|| format!("no clone {id}"))?)?;
            if !state.ended() {
                return Ok(Err(state));
            }
            let now = changes.now();
            changes.update(
                Entity::Clone,
                &[("id", json!(id)), ("removed_at", json!(now))],
            )?;
            Ok(Ok(()))
        })
        .await
        .with_context(|| format!("cannot remove clone {id}"))
    }

    /// The ids of the removed clones of node `node_id`.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid id.
    pub async fn removed_clones(&self, node_id: Ulid) -> anyhow::Result<Vec<Ulid>> {
        self.call(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id FROM clone WHERE node_id = ?1 AND removed_at IS NOT NULL ORDER BY handle",
            )?;
            let ids = statement.query_map([node_id.to_string()], |row| row.get::<_, String>(0))?;
            ids.map(|id| ulid(&id?)).collect()
        })
        .await
        .context("cannot list the removed clones")
    }

    /// The clones of node `node_id` that aren't removed, sorted by handle.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn clones(&self, node_id: Ulid) -> anyhow::Result<Vec<Clone>> {
        self.call(move |connection| {
            read(
                connection,
                "clone.node_id = ?1 AND clone.removed_at IS NULL",
                [node_id.to_string()],
            )
        })
        .await
        .context("cannot list the clones")
    }

    /// The clone of node `node_id` with `handle`, or `None` when it has none or the clone is removed.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn clone_by_handle(
        &self,
        node_id: Ulid,
        handle: Handle,
    ) -> anyhow::Result<Option<Clone>> {
        self.with_handle(node_id, handle, " AND clone.removed_at IS NULL")
            .await
    }

    /// The clone of node `node_id` with `handle`, also when it is removed, or `None` when the node never had it or its project is removed too: for what outlives the clone's files, such as its handoff.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn clone_or_removed(
        &self,
        node_id: Ulid,
        handle: Handle,
    ) -> anyhow::Result<Option<Clone>> {
        self.with_handle(node_id, handle, " AND project.removed_name IS NULL")
            .await
    }

    async fn with_handle(
        &self,
        node_id: Ulid,
        handle: Handle,
        condition: &'static str,
    ) -> anyhow::Result<Option<Clone>> {
        self.call(move |connection| {
            read(
                connection,
                &format!("clone.node_id = ?1 AND clone.handle = ?2{condition}"),
                (node_id.to_string(), handle.number()),
            )
        })
        .await
        .map(|clones| clones.into_iter().next())
        .with_context(|| format!("cannot read clone {handle}"))
    }

    /// Sets every clone of node `node_id` that is in a turn, `working` or `blocked`, to `error` with `reason`, except those in `kept`, and gives their handles.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn cut_turns(
        &self,
        node_id: Ulid,
        reason: &str,
        kept: &[Ulid],
    ) -> anyhow::Result<Vec<Handle>> {
        let reason = reason.to_owned();
        let kept: Vec<String> = kept.iter().map(ToString::to_string).collect();
        self.write(move |changes| {
            let in_turn: Vec<(String, u32)> = changes.query_rows(
                "SELECT id, handle FROM clone WHERE node_id = ?1 AND state IN (?2, ?3) \
                 ORDER BY handle",
                (
                    node_id.to_string(),
                    State::Working.to_string(),
                    State::Blocked.to_string(),
                ),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let in_turn: Vec<(String, u32)> = in_turn
                .into_iter()
                .filter(|(id, _)| !kept.contains(id))
                .collect();
            for (id, _) in &in_turn {
                changes.update(
                    Entity::Clone,
                    &[
                        ("id", json!(id)),
                        ("state", json!(State::Error)),
                        ("reason", json!(reason)),
                    ],
                )?;
            }
            Ok(in_turn
                .into_iter()
                .map(|(_, number)| Handle::new(number))
                .collect())
        })
        .await
        .context("cannot cut the turns of the clones")
    }
}

/// The id of session `provider_id` of clone `clone_id`, which it adds when the session is new, or the clone the session belongs to instead.
pub(crate) fn session(
    changes: &mut Changes<'_>,
    clone_id: Ulid,
    provider_id: &str,
) -> anyhow::Result<Result<String, Ulid>> {
    let known: Option<(String, String)> = changes
        .query_row(
            "SELECT id, clone_id FROM session WHERE provider_id = ?1",
            [provider_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((id, owner)) = known {
        let owner = ulid(&owner)?;
        return Ok(if owner == clone_id {
            Ok(id)
        } else {
            Err(owner)
        });
    }
    let id = Ulid::generate().to_string();
    changes.insert(
        Entity::Session,
        &[
            ("id", json!(id)),
            ("clone_id", json!(clone_id)),
            ("provider_id", json!(provider_id)),
        ],
    )?;
    Ok(Ok(id))
}

pub(crate) fn state_of(text: &str) -> anyhow::Result<State> {
    serde_json::from_value(Value::String(text.to_owned()))
        .with_context(|| format!("invalid state {text:?}"))
}

fn read(
    connection: &Connection,
    condition: &str,
    params: impl Params,
) -> anyhow::Result<Vec<Clone>> {
    let mut statement = connection.prepare(&format!(
        "SELECT clone.id, clone.handle, project.name, account.name, clone.mode, clone.state, \
         clone.reason, clone.branch, clone.checkout, clone.unsandboxed, \
         COALESCE(repo.removed_name, repo.name), \
         (SELECT left_by.handle FROM handoff JOIN clone AS left_by ON left_by.id = handoff.clone_id \
         WHERE handoff.id = clone.handoff_id) FROM clone \
         JOIN project ON project.id = clone.project_id \
         JOIN repo ON repo.id = clone.repo_id \
         JOIN account ON account.id = clone.account_id \
         WHERE {condition} ORDER BY clone.handle"
    ))?;
    let rows = statement.query_map(params, |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, u32>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, String>(8)?,
            row.get::<_, bool>(9)?,
            row.get::<_, String>(10)?,
            row.get::<_, Option<u32>>(11)?,
        ))
    })?;
    let mut sessions = connection.prepare(&sessions_sql())?;
    rows.map(|row| {
        let (
            id,
            handle,
            project,
            account,
            mode,
            state,
            reason,
            branch,
            checkout,
            unsandboxed,
            repo,
            from,
        ) = row?;
        let sessions: Vec<Session> = sessions
            .query_map([&id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    [
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ],
                ))
            })?
            .map(|session| {
                let (id, provider_id, sums) = session?;
                Ok(Session {
                    id: ulid(&id)?,
                    provider_id,
                    usage: usage(sums),
                })
            })
            .collect::<anyhow::Result<_>>()?;
        let usage = sessions.iter().map(|session| session.usage).sum();
        Ok(Clone {
            id: ulid(&id)?,
            handle: Handle::new(handle),
            project,
            repo,
            account,
            mode: mode_of(&mode)?,
            state: state_of(&state)?,
            reason,
            branch,
            checkout,
            unsandboxed,
            from: from.map(Handle::new),
            sessions,
            usage,
        })
    })
    .collect()
}

/// The columns of what something used, in the order that `usage` takes their sums.
pub(crate) const USAGE: [&str; 5] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_creation_tokens",
    "cost_usd_micros",
];

/// The SQL of the sums over the rows of `table` that `usage` takes; a cast of `TOTAL` stops at the largest integer, where `SUM` fails.
pub(crate) fn sums(table: &str) -> String {
    USAGE
        .map(|column| format!("CAST(TOTAL({table}.{column}) AS INTEGER)"))
        .join(", ")
}

/// The usage from its `sums`, where a negative one counts as none.
pub(crate) fn usage(sums: [i64; 5]) -> Usage {
    let [
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        cost_usd_micros,
    ] = sums.map(|sum| u64::try_from(sum).unwrap_or(0));
    Usage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        cost_usd_micros,
    }
}

pub(crate) fn mode_of(text: &str) -> anyhow::Result<Mode> {
    serde_json::from_value(Value::String(text.to_owned()))
        .with_context(|| format!("invalid mode {text:?}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicI64;

    use cloneyard_api::account::Provider;
    use cloneyard_api::clone::{Clone, Handle, Mode, Session, State};
    use serde_json::json;
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::{NewClone, sessions_sql};
    use crate::Store;
    use crate::hook::Refused;
    use crate::store::tests::{Logged, NOW, change_log, new_repo, open, open_at, sql};

    pub(crate) struct Fixture {
        pub(crate) node: Ulid,
        pub(crate) project: Ulid,
        pub(crate) repo: Ulid,
        pub(crate) account: Ulid,
    }

    pub(crate) async fn fixture(store: &Store) -> Fixture {
        let node_id = store.node_id().await.unwrap();
        let project = store
            .add_project(node_id, "app", Some(new_repo("/code/app")))
            .await
            .unwrap()
            .unwrap();
        let account = store
            .add_account(node_id, "personal", Provider::ClaudeCode, "/data/personal")
            .await
            .unwrap()
            .unwrap();
        Fixture {
            node: node_id,
            project: project.id,
            repo: project.repos[0].id,
            account: account.id,
        }
    }

    pub(crate) async fn add(store: &Store, fixture: &Fixture, session: &str) -> Clone {
        add_in(store, fixture, session, Mode::Headless).await
    }

    pub(crate) async fn add_in(
        store: &Store,
        fixture: &Fixture,
        session: &str,
        mode: Mode,
    ) -> Clone {
        let clone = NewClone {
            mode,
            ..new_clone(fixture, session)
        };
        add_new(store, fixture, clone).await
    }

    pub(crate) fn new_clone(fixture: &Fixture, session: &str) -> NewClone {
        let id = Ulid::generate();
        NewClone {
            id,
            project_id: fixture.project,
            repo_id: fixture.repo,
            account_id: fixture.account,
            mode: Mode::Headless,
            checkout: format!("/data/clones/{id}/checkout"),
            session: session.to_owned(),
            unsandboxed: false,
            handoff: None,
        }
    }

    pub(crate) async fn add_new(store: &Store, fixture: &Fixture, clone: NewClone) -> Clone {
        store
            .add_clone(fixture.node, clone, |handle| format!("branch-{handle}"))
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn adds_a_working_clone_with_its_handle_branch_and_first_session_and_keeps_it_after_reopening()
     {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;

        let clone = add(&store, &fixture, "2f6c").await;
        drop(store);
        let listed = open(&dir).await.clones(fixture.node).await.unwrap();

        let [Session { provider_id, .. }] = clone.sessions.as_slice() else {
            panic!("{clone:?}");
        };
        assert_eq!(
            (
                clone.handle,
                clone.project.as_str(),
                clone.account.as_str(),
                clone.mode,
                clone.state,
                clone.reason.as_deref(),
                clone.branch.as_str(),
                provider_id.as_str()
            ),
            (
                Handle::new(1),
                "app",
                "personal",
                Mode::Headless,
                State::Working,
                None,
                "branch-CT-0001",
                "2f6c"
            )
        );
        assert_eq!(
            clone.checkout,
            format!("/data/clones/{}/checkout", clone.id)
        );
        assert_eq!(listed, [clone]);
    }

    #[tokio::test]
    async fn a_clone_added_unsandboxed_reads_back_unsandboxed() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = NewClone {
            unsandboxed: true,
            ..new_clone(&fixture, "2f6c")
        };

        let added = add_new(&store, &fixture, clone).await;

        assert!(added.unsandboxed);
        assert_eq!(store.clones(fixture.node).await.unwrap(), [added]);
    }

    #[tokio::test]
    async fn hands_out_the_next_handle_also_after_reopening_and_lists_only_the_clones_of_the_node()
    {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        add(&store, &fixture, "a").await;
        add(&store, &fixture, "b").await;
        drop(store);
        let store = open(&dir).await;

        let third = add(&store, &fixture, "c").await;

        let handles: Vec<Handle> = store
            .clones(fixture.node)
            .await
            .unwrap()
            .into_iter()
            .map(|clone| clone.handle)
            .collect();
        assert_eq!(third.handle, Handle::new(3));
        assert_eq!(handles, [1, 2, 3].map(Handle::new));
        assert_eq!(store.clones(Ulid::generate()).await.unwrap(), []);
    }

    #[tokio::test]
    async fn logs_a_clone_and_its_first_session_as_upserts() {
        let dir = TempDir::new().unwrap();
        let now = Arc::new(AtomicI64::new(NOW));
        let store = open_at(&dir, &now).await;
        let fixture = fixture(&store).await;

        let clone = add(&store, &fixture, "2f6c").await;

        let logged: Vec<Logged> = change_log(&dir).into_iter().skip(5).collect();
        let id = clone.id.to_string();
        let session = clone.sessions[0].id.to_string();
        let node = fixture.node.to_string();
        assert_eq!(
            logged,
            [
                Logged {
                    node_id: node.clone(),
                    hlc: (NOW << 16) + 5,
                    entity: "clone".to_owned(),
                    entity_id: id.clone(),
                    op: "upsert".to_owned(),
                    fields: json!({
                        "id": id,
                        "node_id": node,
                        "handle": 1,
                        "project_id": fixture.project,
                        "repo_id": fixture.repo,
                        "account_id": fixture.account,
                        "mode": "headless",
                        "state": "working",
                        "reason": null,
                        "branch": "branch-CT-0001",
                        "checkout": clone.checkout,
                        "unsandboxed": false,
                        "handoff_id": null,
                    }),
                },
                Logged {
                    node_id: node,
                    hlc: (NOW << 16) + 6,
                    entity: "session".to_owned(),
                    entity_id: session.clone(),
                    op: "upsert".to_owned(),
                    fields: json!({"id": session, "clone_id": id, "provider_id": "2f6c"}),
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_new_state_logs_only_the_id_and_the_fields_it_set() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "2f6c").await;

        store
            .set_clone_state(clone.id, State::Error, Some("api_error: boom".to_owned()))
            .await
            .unwrap();

        let last = change_log(&dir).pop().unwrap();
        let shown = store
            .clone_by_handle(fixture.node, clone.handle)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                last.entity.as_str(),
                last.entity_id,
                last.op.as_str(),
                last.fields
            ),
            (
                "clone",
                clone.id.to_string(),
                "upsert",
                json!({"id": clone.id, "state": "error", "reason": "api_error: boom"})
            )
        );
        assert_eq!(
            (shown.state, shown.reason.as_deref()),
            (State::Error, Some("api_error: boom"))
        );
    }

    #[tokio::test]
    async fn names_the_clone_when_it_sets_the_state_of_one_that_does_not_exist_and_writes_nothing()
    {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let id = Ulid::generate();

        let error = store
            .set_clone_state(id, State::Done, None)
            .await
            .unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            format!("cannot set the state of clone {id}: no clone {id}")
        );
        assert_eq!(change_log(&dir), []);
    }

    #[tokio::test]
    async fn starts_a_turn_of_an_idle_or_error_clone_and_gives_the_state_of_any_other() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let mut started = Vec::new();
        for (session, state, reason) in [
            ("a", State::Idle, None),
            ("b", State::Error, Some("max_turns")),
            ("c", State::Working, None),
            ("d", State::Blocked, None),
            ("e", State::Stopped, None),
            ("f", State::Done, None),
        ] {
            let clone = add(&store, &fixture, session).await;
            store
                .set_clone_state(clone.id, state, reason.map(str::to_owned))
                .await
                .unwrap();
            started.push(store.start_turn(clone.id).await.unwrap());
        }
        let last = change_log(&dir).pop().unwrap();
        let unknown = Ulid::generate();

        let error = store.start_turn(unknown).await.unwrap_err();

        let clones = store.clones(fixture.node).await.unwrap();
        let states: Vec<(State, Option<&str>)> = clones
            .iter()
            .map(|clone| (clone.state, clone.reason.as_deref()))
            .collect();
        assert_eq!(
            started,
            [
                Ok(()),
                Ok(()),
                Err(State::Working),
                Err(State::Blocked),
                Err(State::Stopped),
                Err(State::Done),
            ]
        );
        assert_eq!(
            states,
            [
                (State::Working, None),
                (State::Working, None),
                (State::Working, None),
                (State::Blocked, None),
                (State::Stopped, None),
                (State::Done, None),
            ]
        );
        assert_eq!(
            (last.entity.as_str(), last.fields),
            (
                "clone",
                json!({"id": clones[5].id, "state": "done", "reason": null})
            )
        );
        assert_eq!(
            format!("{error:#}"),
            format!("cannot start a turn of clone {unknown}: no clone {unknown}")
        );
    }

    #[tokio::test]
    async fn a_started_turn_logs_the_state_and_the_reason_it_cleared() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "2f6c").await;
        store
            .set_clone_state(clone.id, State::Error, Some("max_turns".to_owned()))
            .await
            .unwrap();

        let again = [
            store.start_turn(clone.id).await.unwrap(),
            store.start_turn(clone.id).await.unwrap(),
        ];

        let last = change_log(&dir).pop().unwrap();
        assert_eq!(again, [Ok(()), Err(State::Working)]);
        assert_eq!(
            (last.entity.as_str(), last.op.as_str(), last.fields),
            (
                "clone",
                "upsert",
                json!({"id": clone.id, "state": "working", "reason": null})
            )
        );
    }

    #[tokio::test]
    async fn cuts_the_turn_of_a_working_or_blocked_clone_and_leaves_any_other_as_it_is() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let mut cut = Vec::new();
        for (session, state) in [
            ("a", State::Working),
            ("b", State::Blocked),
            ("c", State::Idle),
            ("d", State::Done),
            ("e", State::Stopped),
        ] {
            let clone = add(&store, &fixture, session).await;
            store.set_clone_state(clone.id, state, None).await.unwrap();
            cut.push(
                store
                    .cut_turn(clone.id, "claude ended".to_owned())
                    .await
                    .unwrap(),
            );
        }
        let logged = change_log(&dir).len();
        let unknown = Ulid::generate();

        let error = store
            .cut_turn(unknown, "claude ended".to_owned())
            .await
            .unwrap_err();

        let states: Vec<(State, Option<String>)> = store
            .clones(fixture.node)
            .await
            .unwrap()
            .into_iter()
            .map(|clone| (clone.state, clone.reason))
            .collect();
        let reason = Some("claude ended".to_owned());
        assert_eq!(cut, [true, true, false, false, false]);
        assert_eq!(
            states,
            [
                (State::Error, reason.clone()),
                (State::Error, reason),
                (State::Idle, None),
                (State::Done, None),
                (State::Stopped, None),
            ]
        );
        assert_eq!(
            format!("{error:#}"),
            format!("cannot cut the turn of clone {unknown}: no clone {unknown}")
        );
        assert_eq!(change_log(&dir).len(), logged);
    }

    #[tokio::test]
    async fn lists_the_sessions_of_a_clone_in_the_order_they_started() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "first").await;

        for session in ["second", "third"] {
            store.add_session(clone.id, session).await.unwrap();
        }

        let shown = store
            .clone_by_handle(fixture.node, clone.handle)
            .await
            .unwrap()
            .unwrap();
        let sessions: Vec<&str> = shown
            .sessions
            .iter()
            .map(|session| session.provider_id.as_str())
            .collect();
        assert_eq!(sessions, ["first", "second", "third"]);
    }

    #[tokio::test]
    async fn finds_the_sessions_of_a_clone_and_their_requests_by_index() {
        let dir = TempDir::new().unwrap();
        drop(open(&dir).await);

        let plan: Vec<String> = sql(&dir)
            .prepare(&format!("EXPLAIN QUERY PLAN {}", sessions_sql()))
            .unwrap()
            .query_map(["clone"], |row| row.get("detail"))
            .unwrap()
            .map(Result::unwrap)
            .collect();

        let reads: Vec<&str> = plan
            .iter()
            .map(String::as_str)
            .filter(|step| step.starts_with("SEARCH") || step.starts_with("SCAN"))
            .collect();
        assert_eq!(
            reads,
            [
                "SEARCH session USING INDEX session_clone (clone_id=?)",
                "SEARCH api_request USING INDEX api_request_session (session_id=?) LEFT-JOIN",
                "SEARCH session USING INDEX session_clone (clone_id=?)",
                "SEARCH usage_day USING INDEX usage_day_session (session_id=?)",
                "SCAN used",
            ]
        );
    }

    #[tokio::test]
    async fn finds_no_clone_for_a_handle_the_node_never_gave_out() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        add(&store, &fixture, "2f6c").await;

        let found = store
            .clone_by_handle(fixture.node, Handle::new(2))
            .await
            .unwrap();

        assert_eq!(found, None);
    }

    #[tokio::test]
    async fn a_removed_clone_is_found_only_when_asked_for_and_its_handle_is_not_given_out_again() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let kept = add(&store, &fixture, "s1").await;
        let removed = add(&store, &fixture, "s2").await;
        store
            .set_clone_state(removed.id, State::Done, None)
            .await
            .unwrap();

        store.remove_clone(removed.id).await.unwrap().unwrap();

        let next = add(&store, &fixture, "s3").await;
        let by_handle = store.clone_by_handle(fixture.node, removed.handle).await;
        let asked_for = store.clone_or_removed(fixture.node, removed.handle).await;
        let elsewhere = store.removed_clones(Ulid::generate()).await.unwrap();
        assert_eq!(next.handle, Handle::new(3));
        assert_eq!(store.clones(fixture.node).await.unwrap(), [kept, next]);
        assert_eq!(by_handle.unwrap(), None);
        assert_eq!(
            asked_for.unwrap(),
            Some(Clone {
                state: State::Done,
                ..removed.clone()
            })
        );
        assert_eq!(
            (store.removed_clones(fixture.node).await.unwrap(), elsewhere),
            (vec![removed.id], Vec::new())
        );
    }

    #[tokio::test]
    async fn only_an_ended_clone_is_removed_and_any_other_gives_its_state() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let mut removed = Vec::new();
        for (session, state) in [
            ("a", State::Working),
            ("b", State::Blocked),
            ("c", State::Idle),
            ("d", State::Error),
            ("e", State::Done),
            ("f", State::Stopped),
        ] {
            let clone = add(&store, &fixture, session).await;
            store.set_clone_state(clone.id, state, None).await.unwrap();
            removed.push(store.remove_clone(clone.id).await.unwrap());
        }

        let unknown = Ulid::generate();
        let error = store.remove_clone(unknown).await.unwrap_err();

        assert_eq!(
            removed,
            [
                Err(State::Working),
                Err(State::Blocked),
                Err(State::Idle),
                Err(State::Error),
                Ok(()),
                Ok(()),
            ]
        );
        assert_eq!(store.clones(fixture.node).await.unwrap().len(), 4);
        assert_eq!(
            format!("{error:#}"),
            format!("cannot remove clone {unknown}: no clone {unknown}")
        );
    }

    #[tokio::test]
    async fn a_removal_logs_the_time_it_happened_and_no_delete() {
        let dir = TempDir::new().unwrap();
        let store = open_at(&dir, &Arc::new(AtomicI64::new(NOW))).await;
        let fixture = fixture(&store).await;
        let clone = add(&store, &fixture, "2f6c").await;
        store
            .set_clone_state(clone.id, State::Stopped, None)
            .await
            .unwrap();

        store.remove_clone(clone.id).await.unwrap().unwrap();

        let last = change_log(&dir).pop().unwrap();
        assert_eq!(
            (last.entity.as_str(), last.op.as_str(), last.fields),
            (
                "clone",
                "upsert",
                json!({"id": clone.id, "removed_at": NOW})
            )
        );
    }

    #[tokio::test]
    async fn cuts_the_turns_of_the_clones_of_the_node_but_those_it_keeps_and_leaves_the_others_as_they_are()
     {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let mut kept = Vec::new();
        for (session, state) in [
            ("a", State::Done),
            ("b", State::Working),
            ("c", State::Blocked),
            ("d", State::Idle),
            ("e", State::Stopped),
            ("f", State::Working),
        ] {
            let clone = add(&store, &fixture, session).await;
            store.set_clone_state(clone.id, state, None).await.unwrap();
            if session == "f" {
                kept.push(clone.id);
            }
        }

        let cut = store
            .cut_turns(fixture.node, "the daemon stopped during its turn", &kept)
            .await
            .unwrap();
        let other_node = store.cut_turns(Ulid::generate(), "cut", &[]).await.unwrap();

        let states: Vec<(State, Option<String>)> = store
            .clones(fixture.node)
            .await
            .unwrap()
            .into_iter()
            .map(|clone| (clone.state, clone.reason))
            .collect();
        let reason = Some("the daemon stopped during its turn".to_owned());
        assert_eq!(cut, [2, 3].map(Handle::new));
        assert_eq!(other_node, []);
        assert_eq!(
            states,
            [
                (State::Done, None),
                (State::Error, reason.clone()),
                (State::Error, reason),
                (State::Idle, None),
                (State::Stopped, None),
                (State::Working, None),
            ]
        );
    }

    #[tokio::test]
    async fn names_the_state_when_the_database_holds_an_unknown_one() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        add(&store, &fixture, "2f6c").await;
        sql(&dir)
            .execute("UPDATE clone SET state = 'paused'", [])
            .unwrap();

        let error = store.clones(fixture.node).await.unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            "cannot list the clones: invalid state \"paused\": unknown variant `paused`, \
             expected one of `working`, `blocked`, `idle`, `done`, `error`, `stopped`"
        );
    }

    #[tokio::test]
    async fn a_terminal_state_holds_over_any_state_and_clears_the_reason_but_never_over_an_end() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let mut taken = Vec::new();
        for (session, state, reason) in [
            ("a", State::Working, None),
            ("b", State::Blocked, None),
            ("c", State::Idle, None),
            (
                "d",
                State::Error,
                Some("the daemon stopped during its turn"),
            ),
            ("e", State::Stopped, None),
            ("f", State::Done, None),
        ] {
            let clone = add_in(&store, &fixture, session, Mode::Interactive).await;
            store
                .set_clone_state(clone.id, state, reason.map(str::to_owned))
                .await
                .unwrap();
            for reported in [State::Blocked, State::Working] {
                store
                    .set_terminal_state(clone.id, reported)
                    .await
                    .unwrap()
                    .unwrap();
            }
            let shown = store
                .clone_by_handle(fixture.node, clone.handle)
                .await
                .unwrap()
                .unwrap();
            taken.push((shown.state, shown.reason));
        }
        let unknown = Ulid::generate();

        let refused = store
            .set_terminal_state(unknown, State::Idle)
            .await
            .unwrap();

        assert_eq!(
            taken,
            [
                (State::Working, None),
                (State::Working, None),
                (State::Working, None),
                (State::Working, None),
                (State::Stopped, None),
                (State::Done, None),
            ]
        );
        assert_eq!(refused, Err(Refused::UnknownClone(unknown)));
    }

    #[tokio::test]
    async fn a_terminal_state_the_clone_is_in_logs_nothing() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = fixture(&store).await;
        let clone = add_in(&store, &fixture, "2f6c", Mode::Interactive).await;
        let logged = change_log(&dir).len();

        store
            .set_terminal_state(clone.id, State::Working)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(change_log(&dir).len(), logged);
    }
}
