use anyhow::Context as _;
use cloneyard_api::clone::Handle;
use cloneyard_api::decision::{AddError, Decision, ListError, ListResult, Number, Status};
use rusqlite::{Connection, OptionalExtension as _, Params};
use serde_json::{Value, json};
use ulid::Ulid;

use crate::store::{Store, ulid};
use crate::write::{Changes, Entity};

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

    async fn decision(&self, id: Ulid) -> anyhow::Result<Decision> {
        self.call(move |connection| read(connection, "decision.id = ?1", [id.to_string()]))
            .await
            .and_then(|decisions| decisions.into_iter().next().context("there is none"))
            .with_context(|| format!("cannot read decision {id}"))
    }
}

struct Project {
    id: String,
    name: String,
}

const PROJECTS: &str = "SELECT id, name FROM project ORDER BY name";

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

fn projects_in_write(changes: &Changes<'_>) -> rusqlite::Result<Vec<Project>> {
    changes.query_rows(PROJECTS, [], project_of)
}

/// Why no project was picked.
enum Unpicked {
    Unknown {
        name: String,
    },
    /// None was named, and these are not exactly one.
    Unnamed {
        projects: Vec<String>,
    },
}

/// The project of `projects` named `name`, or the only one when no name is given.
fn pick(mut projects: Vec<Project>, name: Option<String>) -> Result<Project, Unpicked> {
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

from_unpicked!(AddError, ListError);

fn repo_id(
    changes: &Changes<'_>,
    project_id: &str,
    name: &str,
) -> rusqlite::Result<Option<String>> {
    changes
        .query_row(
            "SELECT id FROM repo WHERE project_id = ?1 AND name = ?2",
            [project_id, name],
            |row| row.get(0),
        )
        .optional()
}

/// A decision to add; its fields are those of the table.
struct New {
    project_id: String,
    node_id: String,
    repo_id: Option<String>,
    text: String,
    status: Status,
    supersedes: Option<String>,
}

/// Adds `new` with the next number of its project on its node.
fn insert(changes: &mut Changes<'_>, new: New) -> anyhow::Result<Ulid> {
    let New {
        project_id,
        node_id,
        repo_id,
        text,
        status,
        supersedes,
    } = new;
    let number: i64 = changes.query_row(
        "SELECT COALESCE(MAX(number), 0) + 1 FROM decision WHERE project_id = ?1 AND node_id = ?2",
        [&project_id, &node_id],
        |row| row.get(0),
    )?;
    let id = Ulid::generate();
    let at = changes.now();
    changes.insert(
        Entity::Decision,
        &[
            ("id", json!(id)),
            ("project_id", json!(project_id)),
            ("node_id", json!(node_id)),
            ("number", json!(number)),
            ("repo_id", json!(repo_id)),
            ("text", json!(text)),
            ("status", json!(status)),
            ("at", json!(at)),
            ("supersedes", json!(supersedes)),
        ],
    )?;
    Ok(id)
}

/// The decisions that `condition` holds for, by number.
fn read(
    connection: &Connection,
    condition: &str,
    params: impl Params,
) -> anyhow::Result<Vec<Decision>> {
    let mut statement = connection.prepare(&format!(
        "SELECT decision.id, decision.number, project.name, repo.name, decision.text, \
         decision.status, clone.handle, session.provider_id, decision.at, replaced.number, \
         (SELECT later.number FROM decision AS later WHERE later.supersedes = decision.id \
         AND decision.status = 'superseded' AND later.status IN ('accepted', 'superseded') \
         ORDER BY later.status, later.number DESC LIMIT 1) FROM decision \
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

    use cloneyard_api::decision::{AddError, Decision, ListError, Number, Status};
    use serde_json::json;
    use tempfile::TempDir;
    use ulid::Ulid;

    use crate::Store;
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
}
