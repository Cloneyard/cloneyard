use anyhow::Context as _;
use cloneyard_api::clone::Handle;
use cloneyard_api::decision::{
    AcceptError, AddError, Decision, ListError, ListResult, Number, RejectError, Status,
    SupersedeError,
};
use rusqlite::{Connection, OptionalExtension as _, Params};
use serde_json::{Value, json};
use ulid::Ulid;

use crate::hook::Refused;
use crate::store::{Store, ulid};
use crate::write::{Changes, Entity};

/// A decision that a clone proposes.
#[derive(Debug, Clone)]
pub struct Proposal {
    pub clone_id: Ulid,
    /// The file in the clone's spool, which makes one read twice add one decision.
    pub file: String,
    /// When the clone proposed it, in milliseconds since the Unix epoch.
    pub at: i64,
    pub text: String,
    /// The repo of the clone's project that it is about alone, unless it replaces a decision, whose repo it keeps.
    pub repo: Option<String>,
    /// The decision of the clone's project that it would replace.
    pub supersedes: Option<Number>,
}

/// What of a proposal its project doesn't have, so it was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LeftOut {
    pub repo: bool,
    pub supersedes: bool,
}

impl Store {
    /// Adds an accepted decision with `text` to project `project`, or to the only one when none is named, for its repo `repo` when one is given, with the next number of the project on node `node_id`; or writes nothing when there is no such project or repo.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn add_decision(
        &self,
        node_id: Ulid,
        project: Option<String>,
        repo: Option<String>,
        text: String,
    ) -> anyhow::Result<Result<Decision, AddError>> {
        let added = self
            .write(move |changes| {
                let project = match pick(projects_in_write(changes)?, project) {
                    Ok(project) => project,
                    Err(unpicked) => return Ok(Err(unpicked.into())),
                };
                let repo_id = match repo {
                    None => None,
                    Some(name) => match repo_id(changes, &project.id, &name)? {
                        Some(id) => Some(id),
                        None => {
                            return Ok(Err(AddError::UnknownRepo {
                                project: project.name,
                                name,
                            }));
                        }
                    },
                };
                let new = New {
                    project_id: project.id,
                    node_id: node_id.to_string(),
                    repo_id,
                    text,
                    status: Status::Accepted,
                    supersedes: None,
                    from: None,
                };
                Ok(Ok(insert(changes, new)?))
            })
            .await
            .context("cannot add a decision")?;
        match added {
            Ok(id) => self.decision(id).await.map(Ok),
            Err(error) => Ok(Err(error)),
        }
    }

    /// The decisions of node `node_id` that hold in project `project`, or in the only one when none is named, or with `all` every one of them, by number, and how many are proposed.
    ///
    /// # Errors
    ///
    /// When the database can't be read or holds an invalid value.
    pub async fn decisions(
        &self,
        node_id: Ulid,
        project: Option<String>,
        all: bool,
    ) -> anyhow::Result<Result<ListResult, ListError>> {
        self.call(move |connection| {
            let project = match pick(projects(connection)?, project) {
                Ok(project) => project,
                Err(unpicked) => return Ok(Err(unpicked.into())),
            };
            let params = (&project.id, node_id.to_string());
            let decisions = read(
                connection,
                if all {
                    "decision.project_id = ?1 AND decision.node_id = ?2"
                } else {
                    "decision.project_id = ?1 AND decision.node_id = ?2 \
                     AND decision.status = 'accepted'"
                },
                params.clone(),
            )?;
            let proposed: i64 = connection.query_row(
                "SELECT count(*) FROM decision \
                 WHERE project_id = ?1 AND node_id = ?2 AND status = 'proposed'",
                params,
                |row| row.get(0),
            )?;
            Ok(Ok(ListResult {
                project: project.name,
                decisions,
                proposed: u64::try_from(proposed)?,
            }))
        })
        .await
        .context("cannot list the decisions")
    }

    /// Accepts proposed decision `number` of project `project` on node `node_id`, or of the only project when none is named, in place of the one it replaces, which becomes superseded; or writes nothing when it isn't proposed or another one holds in that place already.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written, or holds an invalid value.
    pub async fn accept_decision(
        &self,
        node_id: Ulid,
        project: Option<String>,
        number: Number,
    ) -> anyhow::Result<Result<Decision, AcceptError>> {
        let accepted = self
            .write(move |changes| {
                let row = match find(changes, node_id, project, number)? {
                    Ok(row) => row,
                    Err(missing) => return Ok(Err(missing.into())),
                };
                if row.status != Status::Proposed {
                    let by = holder(changes, &row.id)?;
                    return Ok(Err(AcceptError::Settled {
                        number,
                        status: row.status,
                        by: by.filter(|by| *by != number),
                    }));
                }
                let ended = match &row.supersedes {
                    Some(replaced) => match ended_by_replacing(changes, replaced)? {
                        Ok(ended) => ended,
                        Err(Taken { replaces, by }) => {
                            return Ok(Err(AcceptError::Replaced {
                                number,
                                replaces,
                                by,
                            }));
                        }
                    },
                    None => Vec::new(),
                };
                for id in ended {
                    set_status(changes, &id, Status::Superseded)?;
                }
                set_status(changes, &row.id, Status::Accepted)?;
                Ok(Ok(ulid(&row.id)?))
            })
            .await
            .with_context(|| format!("cannot accept decision {number}"))?;
        match accepted {
            Ok(id) => self.decision(id).await.map(Ok),
            Err(error) => Ok(Err(error)),
        }
    }

    /// Rejects decision `number` of project `project` on node `node_id`, or of the only project when none is named, whether it is proposed or holds; or writes nothing when it is neither.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written, or holds an invalid value.
    pub async fn reject_decision(
        &self,
        node_id: Ulid,
        project: Option<String>,
        number: Number,
    ) -> anyhow::Result<Result<Decision, RejectError>> {
        let rejected = self
            .write(move |changes| {
                let row = match find(changes, node_id, project, number)? {
                    Ok(row) => row,
                    Err(missing) => return Ok(Err(missing.into())),
                };
                if !row.open() {
                    return Ok(Err(RejectError::Settled {
                        number,
                        status: row.status,
                        by: holder(changes, &row.id)?,
                    }));
                }
                set_status(changes, &row.id, Status::Rejected)?;
                Ok(Ok(ulid(&row.id)?))
            })
            .await
            .with_context(|| format!("cannot reject decision {number}"))?;
        match rejected {
            Ok(id) => self.decision(id).await.map(Ok),
            Err(error) => Ok(Err(error)),
        }
    }

    /// Adds an accepted decision with `text` in place of decision `number` of project `project` on node `node_id`, or of the only project when none is named, for the same repo; the old one becomes superseded, and so does the one that it would have replaced itself when it is only proposed. Writes nothing when the old one is neither accepted nor proposed, or another one holds in its place already.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written, or holds an invalid value.
    pub async fn supersede_decision(
        &self,
        node_id: Ulid,
        project: Option<String>,
        number: Number,
        text: String,
    ) -> anyhow::Result<Result<Decision, SupersedeError>> {
        let added = self
            .write(move |changes| {
                let row = match find(changes, node_id, project, number)? {
                    Ok(row) => row,
                    Err(missing) => return Ok(Err(missing.into())),
                };
                if !row.open() {
                    return Ok(Err(SupersedeError::Settled {
                        number,
                        status: row.status,
                        by: holder(changes, &row.id)?,
                    }));
                }
                let ended = match ended_by_replacing(changes, &row.id)? {
                    Ok(ended) => ended,
                    Err(Taken { replaces, by }) => {
                        return Ok(Err(SupersedeError::Replaced {
                            number,
                            replaces,
                            by,
                        }));
                    }
                };
                for id in ended {
                    set_status(changes, &id, Status::Superseded)?;
                }
                let new = New {
                    project_id: row.project_id,
                    node_id: node_id.to_string(),
                    repo_id: row.repo_id,
                    text,
                    status: Status::Accepted,
                    supersedes: Some(row.id),
                    from: None,
                };
                Ok(Ok(insert(changes, new)?))
            })
            .await
            .with_context(|| format!("cannot supersede decision {number}"))?;
        match added {
            Ok(id) => self.decision(id).await.map(Ok),
            Err(error) => Ok(Err(error)),
        }
    }

    /// Adds what a clone proposes to the clone's project, with the clone's last session, and gives what of it was left out; a file that a decision already has adds nothing.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn propose_decision(
        &self,
        proposal: Proposal,
    ) -> anyhow::Result<Result<LeftOut, Refused>> {
        let Proposal {
            clone_id,
            file,
            at,
            text,
            repo,
            supersedes,
        } = proposal;
        self.write(move |changes| {
            let clone = clone_id.to_string();
            let found: Option<(String, String, Option<String>, bool)> = changes
                .query_row(
                    "SELECT node_id, project_id, \
                     (SELECT id FROM session WHERE clone_id = clone.id ORDER BY rowid DESC LIMIT 1), \
                     EXISTS (SELECT 1 FROM decision WHERE clone_id = clone.id AND file = ?2) \
                     FROM clone WHERE id = ?1",
                    (&clone, &file),
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let Some((node_id, project_id, session_id, taken)) = found else {
                return Ok(Err(Refused::UnknownClone(clone_id)));
            };
            if taken {
                return Ok(Ok(LeftOut::default()));
            }
            let replaced: Option<(String, Option<String>)> = match supersedes {
                None => None,
                Some(number) => changes
                    .query_row(
                        "SELECT id, repo_id FROM decision \
                         WHERE project_id = ?1 AND node_id = ?2 AND number = ?3",
                        (&project_id, &node_id, number.get()),
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?,
            };
            let mut left_out = LeftOut {
                repo: false,
                supersedes: supersedes.is_some() && replaced.is_none(),
            };
            let (supersedes, repo_id) = match (replaced, repo) {
                (Some((id, repo_id)), _) => (Some(id), repo_id),
                (None, Some(name)) => {
                    let id = repo_id(changes, &project_id, &name)?;
                    left_out.repo = id.is_none();
                    (None, id)
                }
                (None, None) => (None, None),
            };
            let new = New {
                project_id,
                node_id,
                repo_id,
                text,
                status: Status::Proposed,
                supersedes,
                from: Some(Origin {
                    clone_id: clone,
                    session_id,
                    file: Some(file),
                    said: None,
                    at,
                }),
            };
            insert(changes, new)?;
            Ok(Ok(left_out))
        })
        .await
        .with_context(|| format!("cannot add a decision that clone {clone_id} proposed"))
    }

    async fn decision(&self, id: Ulid) -> anyhow::Result<Decision> {
        self.call(move |connection| read(connection, "decision.id = ?1", [id.to_string()]))
            .await
            .and_then(|decisions| decisions.into_iter().next().context("there is none"))
            .with_context(|| format!("cannot read decision {id}"))
    }
}

pub(crate) struct Project {
    pub(crate) id: String,
    pub(crate) name: String,
}

const PROJECTS: &str = "SELECT id, name FROM project WHERE removed_name IS NULL ORDER BY name";

fn project_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
    })
}

fn projects(connection: &Connection) -> rusqlite::Result<Vec<Project>> {
    connection
        .prepare(PROJECTS)?
        .query_map([], project_of)?
        .collect()
}

pub(crate) fn projects_in_write(changes: &Changes<'_>) -> rusqlite::Result<Vec<Project>> {
    changes.query_rows(PROJECTS, [], project_of)
}

/// Why no project was picked.
pub(crate) enum Unpicked {
    Unknown {
        name: String,
    },
    /// None was named, and these are not exactly one.
    Unnamed {
        projects: Vec<String>,
    },
}

/// The project of `projects` named `name`, or the only one when no name is given.
pub(crate) fn pick(mut projects: Vec<Project>, name: Option<String>) -> Result<Project, Unpicked> {
    if let Some(name) = name {
        return projects
            .into_iter()
            .find(|project| project.name == name)
            .ok_or(Unpicked::Unknown { name });
    }
    match projects.pop() {
        Some(only) if projects.is_empty() => Ok(only),
        last => Err(Unpicked::Unnamed {
            projects: projects
                .into_iter()
                .chain(last)
                .map(|project| project.name)
                .collect(),
        }),
    }
}

/// Gives each error of a method the two variants of `Unpicked`.
macro_rules! from_unpicked {
    ($($error:ident),+) => {$(
        impl From<Unpicked> for $error {
            fn from(unpicked: Unpicked) -> Self {
                match unpicked {
                    Unpicked::Unknown { name } => Self::UnknownProject { name },
                    Unpicked::Unnamed { projects } => Self::NoProject { projects },
                }
            }
        }
    )+};
}

from_unpicked!(
    AddError,
    ListError,
    AcceptError,
    RejectError,
    SupersedeError
);

/// Why no decision was found.
enum Missing {
    Unpicked(Unpicked),
    Decision { project: String, number: Number },
}

macro_rules! from_missing {
    ($($error:ident),+) => {$(
        impl From<Missing> for $error {
            fn from(missing: Missing) -> Self {
                match missing {
                    Missing::Unpicked(unpicked) => unpicked.into(),
                    Missing::Decision { project, number } => {
                        Self::UnknownDecision { project, number }
                    }
                }
            }
        }
    )+};
}

from_missing!(AcceptError, RejectError, SupersedeError);

/// A decision as its row has it.
struct Row {
    id: String,
    project_id: String,
    repo_id: Option<String>,
    status: Status,
    supersedes: Option<String>,
}

impl Row {
    /// Whether it is proposed or holds, so it can still end.
    fn open(&self) -> bool {
        matches!(self.status, Status::Proposed | Status::Accepted)
    }
}

/// Decision `number` of project `project` on node `node_id`, or of the only project when none is named.
fn find(
    changes: &Changes<'_>,
    node_id: Ulid,
    project: Option<String>,
    number: Number,
) -> anyhow::Result<Result<Row, Missing>> {
    let project = match pick(projects_in_write(changes)?, project) {
        Ok(project) => project,
        Err(unpicked) => return Ok(Err(Missing::Unpicked(unpicked))),
    };
    let found: Option<(String, Option<String>, String, Option<String>)> = changes
        .query_row(
            "SELECT id, repo_id, status, supersedes FROM decision \
             WHERE project_id = ?1 AND node_id = ?2 AND number = ?3",
            (&project.id, node_id.to_string(), number.get()),
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((id, repo_id, status, supersedes)) = found else {
        return Ok(Err(Missing::Decision {
            project: project.name,
            number,
        }));
    };
    Ok(Ok(Row {
        id,
        project_id: project.id,
        repo_id,
        status: status_of(&status)?,
        supersedes,
    }))
}

/// The decision that holds in place of a superseded one, through any that were superseded in between, or decision `id` itself when it holds.
fn holder(changes: &Changes<'_>, id: &str) -> rusqlite::Result<Option<Number>> {
    changes
        .query_row(
            "WITH RECURSIVE later (id) AS (SELECT ?1 UNION \
             SELECT decision.id FROM decision JOIN later ON decision.supersedes = later.id \
             WHERE decision.status IN ('accepted', 'superseded')) \
             SELECT decision.number FROM decision JOIN later ON later.id = decision.id \
             WHERE decision.status = 'accepted'",
            [id],
            |row| row.get(0).map(Number::new),
        )
        .optional()
}

/// Superseded decision `replaces`, in whose place `by` holds.
struct Taken {
    replaces: Number,
    by: Number,
}

/// The ids of the decisions that end when a new one takes the place of decision `id`: that one, and, while it is only proposed, the one that it would have replaced itself, and so on.
fn ended_by_replacing(
    changes: &Changes<'_>,
    id: &str,
) -> anyhow::Result<Result<Vec<String>, Taken>> {
    let mut ended = Vec::new();
    let mut next = Some(id.to_owned());
    while let Some(id) = next.take() {
        let (number, status, supersedes): (u32, String, Option<String>) = changes.query_row(
            "SELECT number, status, supersedes FROM decision WHERE id = ?1",
            [&id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        match status_of(&status)? {
            Status::Accepted => ended.push(id),
            Status::Proposed => {
                ended.push(id);
                next = supersedes;
            }
            Status::Superseded => {
                if let Some(by) = holder(changes, &id)? {
                    return Ok(Err(Taken {
                        replaces: Number::new(number),
                        by,
                    }));
                }
            }
            Status::Rejected => {}
        }
    }
    Ok(Ok(ended))
}

fn set_status(changes: &mut Changes<'_>, id: &str, status: Status) -> anyhow::Result<()> {
    changes.update(
        Entity::Decision,
        &[("id", json!(id)), ("status", json!(status))],
    )
}

fn repo_id(
    changes: &Changes<'_>,
    project_id: &str,
    name: &str,
) -> rusqlite::Result<Option<String>> {
    changes
        .query_row(
            "SELECT id FROM repo WHERE project_id = ?1 AND name = ?2 AND removed_name IS NULL",
            [project_id, name],
            |row| row.get(0),
        )
        .optional()
}

/// A decision to add; its fields are those of the table.
pub(crate) struct New {
    pub(crate) project_id: String,
    pub(crate) node_id: String,
    pub(crate) repo_id: Option<String>,
    pub(crate) text: String,
    pub(crate) status: Status,
    pub(crate) supersedes: Option<String>,
    /// `None` for one of the user's, which is from now.
    pub(crate) from: Option<Origin>,
}

/// The clone that a proposed decision comes from, and when.
pub(crate) struct Origin {
    pub(crate) clone_id: String,
    pub(crate) session_id: Option<String>,
    /// The file in the clone's spool, for one that the clone proposed itself.
    pub(crate) file: Option<String>,
    /// The user's words, for one that a search found.
    pub(crate) said: Option<String>,
    pub(crate) at: i64,
}

/// Adds `new` with the next number of its project on its node, above those of the decisions that went with a removed repo.
pub(crate) fn insert(changes: &mut Changes<'_>, new: New) -> anyhow::Result<Ulid> {
    let New {
        project_id,
        node_id,
        repo_id,
        text,
        status,
        supersedes,
        from,
    } = new;
    let number: i64 = changes.query_row(
        "SELECT MAX( \
             COALESCE((SELECT MAX(number) FROM decision \
                 WHERE project_id = ?1 AND node_id = ?2), 0), \
             COALESCE((SELECT MAX(last_decision) FROM repo WHERE project_id = ?1), 0) \
         ) + 1",
        [&project_id, &node_id],
        |row| row.get(0),
    )?;
    let id = Ulid::generate();
    let at = from.as_ref().map_or_else(|| changes.now(), |from| from.at);
    let mut fields = vec![
        ("id", json!(id)),
        ("project_id", json!(project_id)),
        ("node_id", json!(node_id)),
        ("number", json!(number)),
        ("repo_id", json!(repo_id)),
        ("text", json!(text)),
        ("status", json!(status)),
        ("at", json!(at)),
        ("supersedes", json!(supersedes)),
    ];
    if let Some(Origin {
        clone_id,
        session_id,
        file,
        said,
        ..
    }) = from
    {
        fields.extend([
            ("clone_id", json!(clone_id)),
            ("session_id", json!(session_id)),
            ("file", json!(file)),
            ("said", json!(said)),
        ]);
    }
    changes.insert(Entity::Decision, &fields)?;
    Ok(id)
}

/// The decisions that `condition` holds for, by number.
pub(crate) fn read(
    connection: &Connection,
    condition: &str,
    params: impl Params,
) -> anyhow::Result<Vec<Decision>> {
    let mut statement = connection.prepare(&format!(
        "SELECT decision.id, decision.number, project.name, repo.name, decision.text, \
         decision.status, clone.handle, session.provider_id, decision.at, replaced.number, \
         (SELECT later.number FROM decision AS later WHERE later.supersedes = decision.id \
         AND decision.status = 'superseded' AND later.status IN ('accepted', 'superseded') \
         ORDER BY later.status, later.number DESC LIMIT 1), decision.said FROM decision \
         JOIN project ON project.id = decision.project_id \
         LEFT JOIN repo ON repo.id = decision.repo_id \
         LEFT JOIN clone ON clone.id = decision.clone_id \
         LEFT JOIN session ON session.id = decision.session_id \
         LEFT JOIN decision AS replaced ON replaced.id = decision.supersedes \
         WHERE {condition} ORDER BY decision.number"
    ))?;
    let rows = statement.query_map(params, |row| {
        let id: String = row.get(0)?;
        let status: String = row.get(5)?;
        let decision = Decision {
            id: Ulid::nil(),
            number: Number::new(row.get(1)?),
            project: row.get(2)?,
            repo: row.get(3)?,
            text: row.get(4)?,
            said: row.get(11)?,
            status: Status::Proposed,
            clone: row.get::<_, Option<u32>>(6)?.map(Handle::new),
            session: row.get(7)?,
            at: row.get(8)?,
            supersedes: row.get::<_, Option<u32>>(9)?.map(Number::new),
            superseded_by: row.get::<_, Option<u32>>(10)?.map(Number::new),
        };
        Ok((id, status, decision))
    })?;
    rows.map(|row| {
        let (id, status, decision) = row?;
        Ok(Decision {
            id: ulid(&id)?,
            status: status_of(&status)?,
            ..decision
        })
    })
    .collect()
}

fn status_of(text: &str) -> anyhow::Result<Status> {
    serde_json::from_value(Value::String(text.to_owned()))
        .with_context(|| format!("invalid status {text:?} of a decision"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicI64;

    use cloneyard_api::decision::{
        AcceptError, AddError, Decision, ListError, Number, RejectError, Status, SupersedeError,
    };
    use serde_json::json;
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::{LeftOut, Proposal};
    use crate::Store;
    use crate::clone::tests as clones;
    use crate::store::tests::{NOW, change_log, new_repo, open, open_at, sql};

    /// A store with project `app` and its repo `web`, and the id of its node.
    async fn with_app(dir: &TempDir) -> (Store, Ulid) {
        let store = open(dir).await;
        let node = store.node_id().await.unwrap();
        add_project(&store, node, "app", "web").await;
        (store, node)
    }

    async fn add_project(store: &Store, node: Ulid, name: &str, repo: &str) {
        let mut new = new_repo(&format!("/code/{repo}"));
        new.name = repo.to_owned();
        store
            .add_project(node, name, Some(new))
            .await
            .unwrap()
            .unwrap();
    }

    async fn add(store: &Store, node: Ulid, project: &str, text: &str) -> Decision {
        store
            .add_decision(node, Some(project.to_owned()), None, text.to_owned())
            .await
            .unwrap()
            .unwrap()
    }

    /// Proposes decision `number` of project `app`, in place of decision `replaces` when one is given.
    async fn propose(dir: &TempDir, store: &Store, node: Ulid, number: u32, replaces: Option<u32>) {
        let project = store.projects(node).await.unwrap()[0].id.to_string();
        sql(dir)
            .execute(
                "INSERT INTO decision \
                 (id, project_id, node_id, number, text, status, at, supersedes) \
                 VALUES (?1, ?2, ?3, ?4, 'Proposed.', 'proposed', 1, \
                 (SELECT id FROM decision WHERE number = ?5))",
                (
                    Ulid::generate().to_string(),
                    project,
                    node.to_string(),
                    number,
                    replaces,
                ),
            )
            .unwrap();
    }

    async fn accept(store: &Store, node: Ulid, number: u32) -> Result<Decision, AcceptError> {
        store
            .accept_decision(node, None, Number::new(number))
            .await
            .unwrap()
    }

    async fn reject(store: &Store, node: Ulid, number: u32) -> Result<Decision, RejectError> {
        store
            .reject_decision(node, None, Number::new(number))
            .await
            .unwrap()
    }

    async fn supersede(store: &Store, node: Ulid, number: u32) -> Result<Decision, SupersedeError> {
        store
            .supersede_decision(node, None, Number::new(number), "Another.".to_owned())
            .await
            .unwrap()
    }

    /// The number and status of each decision, and the number of the one that replaced it.
    async fn states(store: &Store, node: Ulid) -> Vec<(u32, Status, Option<u32>)> {
        store
            .decisions(node, None, true)
            .await
            .unwrap()
            .unwrap()
            .decisions
            .iter()
            .map(|decision| {
                (
                    decision.number.get(),
                    decision.status,
                    decision.superseded_by.map(Number::get),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn adds_accepted_decisions_numbered_per_project_and_keeps_them_after_reopening() {
        let dir = TempDir::new().unwrap();
        let store = open_at(&dir, &Arc::new(AtomicI64::new(NOW))).await;
        let node = store.node_id().await.unwrap();
        add_project(&store, node, "app", "web").await;
        add_project(&store, node, "crm", "api").await;

        let dates = add(&store, node, "app", "Dates in the API are UTC.").await;
        let of_crm = add(&store, node, "crm", "Lists page by offset.").await;
        let forms = store
            .add_decision(
                node,
                Some("app".to_owned()),
                Some("web".to_owned()),
                "Forms check a field when it loses focus.".to_owned(),
            )
            .await
            .unwrap()
            .unwrap();
        drop(store);
        let listed = open(&dir)
            .await
            .decisions(node, Some("app".to_owned()), false)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            dates,
            Decision {
                id: dates.id,
                number: Number::new(1),
                project: "app".to_owned(),
                repo: None,
                text: "Dates in the API are UTC.".to_owned(),
                said: None,
                status: Status::Accepted,
                clone: None,
                session: None,
                at: NOW,
                supersedes: None,
                superseded_by: None,
            }
        );
        assert_eq!(of_crm.number, Number::new(1));
        assert_eq!(
            (forms.number, forms.repo.as_deref()),
            (Number::new(2), Some("web"))
        );
        assert_eq!((listed.project.as_str(), listed.proposed), ("app", 0));
        assert_eq!(listed.decisions, [dates, forms]);
    }

    #[tokio::test]
    async fn logs_an_added_decision_as_an_upsert() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;

        let added = add(&store, node, "app", "Dates in the API are UTC.").await;

        let logged = change_log(&dir).pop().unwrap();
        let project = store.projects(node).await.unwrap()[0].id;
        assert_eq!(
            (logged.entity.as_str(), logged.op.as_str(), logged.entity_id),
            ("decision", "upsert", added.id.to_string())
        );
        assert_eq!(
            logged.fields,
            json!({
                "id": added.id,
                "project_id": project,
                "node_id": node,
                "number": 1,
                "repo_id": null,
                "text": "Dates in the API are UTC.",
                "status": "accepted",
                "at": added.at,
                "supersedes": null,
            })
        );
    }

    #[tokio::test]
    async fn takes_the_only_project_when_none_is_named_and_names_them_when_there_are_more_or_none()
    {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let node = store.node_id().await.unwrap();
        let add_unnamed = async || {
            store
                .add_decision(node, None, None, "Dates in the API are UTC.".to_owned())
                .await
                .unwrap()
        };

        let without = add_unnamed().await;
        add_project(&store, node, "crm", "api").await;
        let only = add_unnamed().await.unwrap();
        add_project(&store, node, "app", "web").await;
        let several = add_unnamed().await;
        let listed = store.decisions(node, None, false).await.unwrap();

        assert_eq!(only.project, "crm");
        assert_eq!(
            without,
            Err(AddError::NoProject {
                projects: Vec::new()
            })
        );
        let projects = vec!["app".to_owned(), "crm".to_owned()];
        assert_eq!(
            several,
            Err(AddError::NoProject {
                projects: projects.clone()
            })
        );
        assert_eq!(listed, Err(ListError::NoProject { projects }));
    }

    #[tokio::test]
    async fn refuses_an_unknown_project_or_a_repo_of_another_one_and_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add_project(&store, node, "crm", "api").await;
        let logged = change_log(&dir).len();

        let mut errors = Vec::new();
        for (project, repo) in [("web", None), ("app", Some("api"))] {
            let added = store
                .add_decision(
                    node,
                    Some(project.to_owned()),
                    repo.map(str::to_owned),
                    "Dates in the API are UTC.".to_owned(),
                )
                .await
                .unwrap();
            errors.push(added.unwrap_err().to_string());
        }
        let listed = store
            .decisions(node, Some("web".to_owned()), true)
            .await
            .unwrap()
            .unwrap_err();

        assert_eq!(errors, ["no project web", "no repo api in project app"]);
        assert_eq!(listed.to_string(), "no project web");
        assert_eq!(change_log(&dir).len(), logged);
    }

    #[tokio::test]
    async fn lists_only_the_decisions_of_the_node_asked_about() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        let other = Ulid::generate();
        add(&store, node, "app", "Dates in the API are UTC.").await;
        let elsewhere = add(&store, other, "app", "Lists page by offset.").await;

        let listed = store.decisions(other, None, true).await.unwrap().unwrap();

        assert_eq!(elsewhere.number, Number::new(1));
        assert_eq!(listed.decisions, [elsewhere]);
    }

    #[tokio::test]
    async fn names_the_status_when_the_database_holds_an_unknown_one() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add(&store, node, "app", "Dates in the API are UTC.").await;
        sql(&dir)
            .execute("UPDATE decision SET status = 'gone'", [])
            .unwrap();

        let error = store.decisions(node, None, true).await.unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            "cannot list the decisions: invalid status \"gone\" of a decision: unknown variant \
             `gone`, expected one of `proposed`, `accepted`, `superseded`, `rejected`"
        );
    }

    #[tokio::test]
    async fn accepts_or_rejects_a_proposed_decision_and_lists_only_what_holds() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        propose(&dir, &store, node, 1, None).await;
        propose(&dir, &store, node, 2, None).await;
        propose(&dir, &store, node, 3, None).await;

        let accepted = accept(&store, node, 1).await.unwrap();
        let rejected = reject(&store, node, 2).await.unwrap();
        let listed = store.decisions(node, None, false).await.unwrap().unwrap();

        assert_eq!(accepted.status, Status::Accepted);
        assert_eq!(rejected.status, Status::Rejected);
        assert_eq!(listed.decisions, [accepted]);
        assert_eq!(listed.proposed, 1);
    }

    #[tokio::test]
    async fn rejects_a_decision_that_holds() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add(&store, node, "app", "Dates in the API are UTC.").await;

        let rejected = reject(&store, node, 1).await.unwrap();

        assert_eq!(rejected.status, Status::Rejected);
    }

    #[tokio::test]
    async fn supersedes_a_decision_that_holds_for_the_same_repo_and_logs_both_changes() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        let old = store
            .add_decision(node, None, Some("web".to_owned()), "Tabs.".to_owned())
            .await
            .unwrap()
            .unwrap();
        let logged = change_log(&dir).len();

        let new = supersede(&store, node, 1).await.unwrap();

        assert_eq!(
            (new.text.as_str(), new.repo.as_deref(), new.supersedes),
            ("Another.", Some("web"), Some(Number::new(1)))
        );
        assert_eq!(
            states(&store, node).await,
            [
                (1, Status::Superseded, Some(2)),
                (2, Status::Accepted, None)
            ]
        );
        let changes: Vec<_> = change_log(&dir)
            .drain(logged..)
            .map(|change| (change.entity_id, change.fields["status"].clone()))
            .collect();
        assert_eq!(
            changes,
            [
                (old.id.to_string(), json!("superseded")),
                (new.id.to_string(), json!("accepted")),
            ]
        );
    }

    #[tokio::test]
    async fn a_proposal_ends_the_decision_it_replaces_only_once_accepted() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add(&store, node, "app", "Dates in the API are UTC.").await;
        propose(&dir, &store, node, 2, Some(1)).await;

        let before = states(&store, node).await;
        accept(&store, node, 2).await.unwrap();

        assert_eq!(
            before,
            [(1, Status::Accepted, None), (2, Status::Proposed, None)]
        );
        assert_eq!(
            states(&store, node).await,
            [
                (1, Status::Superseded, Some(2)),
                (2, Status::Accepted, None)
            ]
        );
    }

    #[tokio::test]
    async fn a_rejected_proposal_leaves_the_decision_it_would_replace() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add(&store, node, "app", "Dates in the API are UTC.").await;
        propose(&dir, &store, node, 2, Some(1)).await;

        reject(&store, node, 2).await.unwrap();

        assert_eq!(
            states(&store, node).await,
            [(1, Status::Accepted, None), (2, Status::Rejected, None)]
        );
    }

    #[tokio::test]
    async fn superseding_a_proposal_also_ends_the_decision_it_would_replace() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add(&store, node, "app", "Dates in the API are UTC.").await;
        propose(&dir, &store, node, 2, Some(1)).await;

        supersede(&store, node, 2).await.unwrap();

        assert_eq!(
            states(&store, node).await,
            [
                (1, Status::Superseded, Some(2)),
                (2, Status::Superseded, Some(3)),
                (3, Status::Accepted, None),
            ]
        );
    }

    #[tokio::test]
    async fn refuses_to_change_a_rejected_or_superseded_decision_and_names_the_one_that_holds() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add(&store, node, "app", "Dates in the API are UTC.").await;
        supersede(&store, node, 1).await.unwrap();
        supersede(&store, node, 2).await.unwrap();
        propose(&dir, &store, node, 4, None).await;
        reject(&store, node, 4).await.unwrap();
        let before = (states(&store, node).await, change_log(&dir).len());

        let mut errors = Vec::new();
        for number in [1, 4] {
            errors.extend([
                accept(&store, node, number).await.unwrap_err().to_string(),
                reject(&store, node, number).await.unwrap_err().to_string(),
                supersede(&store, node, number)
                    .await
                    .unwrap_err()
                    .to_string(),
            ]);
        }
        errors.push(accept(&store, node, 3).await.unwrap_err().to_string());

        let superseded = "decision D-1 is superseded already, by D-3";
        let rejected = "decision D-4 is rejected already";
        assert_eq!(
            errors,
            [
                superseded,
                superseded,
                superseded,
                rejected,
                rejected,
                rejected,
                "decision D-3 is accepted already",
            ]
        );
        assert_eq!((states(&store, node).await, change_log(&dir).len()), before);
    }

    #[tokio::test]
    async fn refuses_a_proposal_whose_old_decision_was_replaced_meanwhile() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add(&store, node, "app", "Dates in the API are UTC.").await;
        propose(&dir, &store, node, 2, Some(1)).await;
        supersede(&store, node, 1).await.unwrap();
        let before = states(&store, node).await;

        let accepted = accept(&store, node, 2).await.unwrap_err();
        let superseded = supersede(&store, node, 2).await.unwrap_err();

        let text = "decision D-2 would replace D-1, which D-3 has replaced already; reject D-2, \
                    or supersede D-3";
        assert_eq!([accepted.to_string(), superseded.to_string()], [text, text]);
        assert_eq!(states(&store, node).await, before);
    }

    #[tokio::test]
    async fn accepts_a_proposal_once_the_decision_that_replaced_its_old_one_is_rejected() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;
        add(&store, node, "app", "Dates in the API are UTC.").await;
        propose(&dir, &store, node, 2, Some(1)).await;
        supersede(&store, node, 1).await.unwrap();
        reject(&store, node, 3).await.unwrap();

        accept(&store, node, 2).await.unwrap();

        assert_eq!(
            states(&store, node).await,
            [
                (1, Status::Superseded, Some(2)),
                (2, Status::Accepted, None),
                (3, Status::Rejected, None),
            ]
        );
    }

    #[tokio::test]
    async fn refuses_a_number_that_the_project_does_not_have() {
        let dir = TempDir::new().unwrap();
        let (store, node) = with_app(&dir).await;

        let errors = [
            accept(&store, node, 7).await.unwrap_err().to_string(),
            reject(&store, node, 7).await.unwrap_err().to_string(),
            supersede(&store, node, 7).await.unwrap_err().to_string(),
        ];

        assert_eq!(errors, ["no decision D-7 in project app"; 3]);
    }

    fn proposal(clone_id: Ulid, file: &str) -> Proposal {
        Proposal {
            clone_id,
            file: file.to_owned(),
            at: 1_764_000_000_000,
            text: "Lists page by offset.".to_owned(),
            repo: None,
            supersedes: None,
        }
    }

    #[tokio::test]
    async fn a_clones_proposal_has_its_handle_and_last_session_and_is_added_once_per_file() {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = clones::fixture(&store).await;
        let clone = clones::add(&store, &fixture, "first").await;
        store.add_session(clone.id, "second").await.unwrap();

        for _ in 0..2 {
            let left_out = store
                .propose_decision(proposal(clone.id, "1.json"))
                .await
                .unwrap();
            assert_eq!(left_out, Ok(LeftOut::default()));
        }
        let holding = store.decisions(fixture.node, None, false).await.unwrap();
        let all = store.decisions(fixture.node, None, true).await.unwrap();

        assert_eq!(holding.unwrap().decisions, []);
        let all = all.unwrap();
        assert_eq!(all.proposed, 1);
        let [decision] = all.decisions.as_slice() else {
            panic!("{all:?}");
        };
        assert_eq!(
            *decision,
            Decision {
                id: decision.id,
                number: Number::new(1),
                project: "app".to_owned(),
                repo: None,
                text: "Lists page by offset.".to_owned(),
                said: None,
                status: Status::Proposed,
                clone: Some(clone.handle),
                session: Some("second".to_owned()),
                at: 1_764_000_000_000,
                supersedes: None,
                superseded_by: None,
            }
        );
        let logged = change_log(&dir).pop().unwrap();
        assert_eq!(logged.entity_id, decision.id.to_string());
        assert_eq!(logged.fields["clone_id"], json!(clone.id));
        assert_eq!(logged.fields["file"], json!("1.json"));
    }

    #[tokio::test]
    async fn a_proposal_that_replaces_a_decision_keeps_its_repo_and_one_its_project_lacks_is_left_out()
     {
        let dir = TempDir::new().unwrap();
        let store = open(&dir).await;
        let fixture = clones::fixture(&store).await;
        let clone = clones::add(&store, &fixture, "first").await;
        add_project(&store, fixture.node, "crm", "api").await;
        let app = || Some("app".to_owned());
        store
            .add_decision(fixture.node, app(), app(), "Tabs.".to_owned())
            .await
            .unwrap()
            .unwrap();
        let mut left_out = Vec::new();

        for (file, repo, supersedes) in [
            ("1.json", None, Some(1)),
            ("2.json", Some("api"), None),
            ("3.json", app().as_deref(), Some(9)),
        ] {
            let proposal = Proposal {
                repo: repo.map(str::to_owned),
                supersedes: supersedes.map(Number::new),
                ..proposal(clone.id, file)
            };
            let LeftOut { repo, supersedes } =
                store.propose_decision(proposal).await.unwrap().unwrap();
            left_out.push((repo, supersedes));
        }
        let listed = store.decisions(fixture.node, app(), true).await.unwrap();

        assert_eq!(left_out, [(false, false), (true, false), (false, true)]);
        let kept: Vec<_> = listed.unwrap().decisions[1..]
            .iter()
            .map(|decision| (decision.repo.clone(), decision.supersedes.map(Number::get)))
            .collect();
        assert_eq!(kept, [(app(), Some(1)), (None, None), (app(), None)]);
    }

    #[tokio::test]
    async fn refuses_a_proposal_of_an_unknown_clone() {
        let dir = TempDir::new().unwrap();
        let (store, _) = with_app(&dir).await;
        let unknown = Ulid::generate();

        let refused = store
            .propose_decision(proposal(unknown, "1.json"))
            .await
            .unwrap();

        assert_eq!(refused, Err(crate::Refused::UnknownClone(unknown)));
    }
}
