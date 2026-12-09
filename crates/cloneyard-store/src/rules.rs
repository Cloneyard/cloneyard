use anyhow::Context as _;
use cloneyard_api::rules::{LayerError, LayerKind};
use rusqlite::{Connection, OptionalExtension as _, params_from_iter};
use serde_json::json;
use ulid::Ulid;

use crate::store::Store;
use crate::write::{Changes, Entity};

/// The rules of one layer, as they were set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    pub kind: LayerKind,
    /// The name of the project or the repo, or `None` for the profile.
    pub name: Option<String>,
    /// Empty when the layer has no rules.
    pub text: String,
}

impl Store {
    /// The rules of the profile, of project `project` when one is given, and of its repo `repo` when that is given too, or which of the two names no project or repo has.
    ///
    /// # Errors
    ///
    /// When the database can't be read.
    pub async fn rules(
        &self,
        project: Option<String>,
        repo: Option<String>,
    ) -> anyhow::Result<Result<Vec<Rules>, LayerError>> {
        self.call(move |connection| {
            let find = |sql: &str, params: &[&str]| first(connection, sql, params);
            match layers(find, project, repo)? {
                Ok(layers) => Ok(Ok(read(find, layers)?)),
                Err(error) => Ok(Err(error)),
            }
        })
        .await
        .context("cannot read the rules")
    }

    /// Sets the rules of repo `repo` in project `project`, of the project when no repo is given, or of the profile when no project is either, to `text`, and gives the rules of the layers that `rules` gives for the same names; or writes nothing and gives which of the two names no project or repo has.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn set_rules(
        &self,
        project: Option<String>,
        repo: Option<String>,
        text: String,
    ) -> anyhow::Result<Result<Vec<Rules>, LayerError>> {
        self.write(move |changes| {
            let layers = match layers(
                |sql, params| first_in_write(changes, sql, params),
                project,
                repo,
            )? {
                Ok(layers) => layers,
                Err(error) => return Ok(Err(error)),
            };
            let layer = layers.last().context("no layer to set")?;
            let (condition, params) = layer.row();
            let id = first_in_write(
                changes,
                &format!("SELECT id FROM rules WHERE {condition}"),
                &params,
            )?;
            if let Some(id) = id {
                changes.update(Entity::Rules, &[("id", json!(id)), ("text", json!(text))])?;
            } else {
                let mut fields = vec![("id", json!(Ulid::generate()))];
                if let (Some(column), Some(id)) = (layer.column(), &layer.id) {
                    fields.push((column, json!(id)));
                }
                fields.push(("text", json!(text)));
                changes.insert(Entity::Rules, &fields)?;
            }
            Ok(Ok(read(
                |sql, params| first_in_write(changes, sql, params),
                layers,
            )?))
        })
        .await
        .context("cannot set the rules")
    }
}

/// The first column of the first row of a query, if it gives a row.
fn first(connection: &Connection, sql: &str, params: &[&str]) -> rusqlite::Result<Option<String>> {
    connection
        .query_row(sql, params_from_iter(params), |row| row.get(0))
        .optional()
}

/// `first` inside a write.
fn first_in_write(
    changes: &Changes<'_>,
    sql: &str,
    params: &[&str],
) -> rusqlite::Result<Option<String>> {
    changes
        .query_row(sql, params_from_iter(params), |row| row.get(0))
        .optional()
}

/// A layer asked for, with the id of its project or repo.
struct Layer {
    kind: LayerKind,
    name: Option<String>,
    id: Option<String>,
}

impl Layer {
    /// The column of `rules` that holds the layer's project or repo, or `None` for the profile's.
    fn column(&self) -> Option<&'static str> {
        match self.kind {
            LayerKind::Profile => None,
            LayerKind::Project => Some("project_id"),
            LayerKind::Repo => Some("repo_id"),
        }
    }

    /// The condition on `rules` that picks the layer's row, and its params.
    fn row(&self) -> (String, Vec<&str>) {
        match (self.column(), &self.id) {
            (Some(column), Some(id)) => (format!("{column} = ?1"), vec![id.as_str()]),
            _ => (
                "project_id IS NULL AND repo_id IS NULL".to_owned(),
                Vec::new(),
            ),
        }
    }
}

/// The rules of `layers`, an empty text for a layer without a row; `find` gives the first column of the first row of a query.
fn read(
    find: impl Fn(&str, &[&str]) -> rusqlite::Result<Option<String>>,
    layers: Vec<Layer>,
) -> rusqlite::Result<Vec<Rules>> {
    layers
        .into_iter()
        .map(|layer| {
            let (condition, params) = layer.row();
            let text = find(
                &format!("SELECT text FROM rules WHERE {condition}"),
                &params,
            )?;
            Ok(Rules {
                kind: layer.kind,
                name: layer.name,
                text: text.unwrap_or_default(),
            })
        })
        .collect()
}

/// The profile's layer, then project `project`'s when one is given, then its repo `repo`'s when that is given too; `find` gives the first column of the first row of a query, if any.
fn layers(
    find: impl Fn(&str, &[&str]) -> rusqlite::Result<Option<String>>,
    project: Option<String>,
    repo: Option<String>,
) -> rusqlite::Result<Result<Vec<Layer>, LayerError>> {
    let mut layers = vec![Layer {
        kind: LayerKind::Profile,
        name: None,
        id: None,
    }];
    let Some(project) = project else {
        return Ok(Ok(layers));
    };
    let Some(project_id) = find("SELECT id FROM project WHERE name = ?1", &[&project])? else {
        return Ok(Err(LayerError::UnknownProject { name: project }));
    };
    layers.push(Layer {
        kind: LayerKind::Project,
        name: Some(project.clone()),
        id: Some(project_id.clone()),
    });
    if let Some(repo) = repo {
        let Some(repo_id) = find(
            "SELECT id FROM repo WHERE project_id = ?1 AND name = ?2",
            &[&project_id, &repo],
        )?
        else {
            return Ok(Err(LayerError::UnknownRepo {
                project,
                name: repo,
            }));
        };
        layers.push(Layer {
            kind: LayerKind::Repo,
            name: Some(repo),
            id: Some(repo_id),
        });
    }
    Ok(Ok(layers))
}

#[cfg(test)]
mod tests {
    use cloneyard_api::rules::{LayerError, LayerKind};
    use rusqlite::Connection;
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::Rules;
    use crate::store::Store;
    use crate::store::tests::{change_log, new_repo, open, sql};

    fn rows(dir: &TempDir) -> Vec<(String, Option<String>, Option<String>, String)> {
        sql(dir)
            .prepare("SELECT id, project_id, repo_id, text FROM rules ORDER BY rowid")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn rules(kind: LayerKind, name: Option<&str>, text: &str) -> Rules {
        Rules {
            kind,
            name: name.map(str::to_owned),
            text: text.to_owned(),
        }
    }

    fn insert(
        connection: &Connection,
        project_id: Option<&str>,
        repo_id: Option<&str>,
        text: &str,
    ) -> rusqlite::Result<usize> {
        connection.execute(
            "INSERT INTO rules (id, project_id, repo_id, text) VALUES (?1, ?2, ?3, ?4)",
            (Ulid::generate().to_string(), project_id, repo_id, text),
        )
    }

    async fn with_app(dir: &TempDir) -> (Store, String, String) {
        let store = open(dir).await;
        let node_id = store.node_id().await.unwrap();
        let mut web = new_repo("/code/web");
        web.name = "web".to_owned();
        let app = store
            .add_project(node_id, "app", Some(web))
            .await
            .unwrap()
            .unwrap();
        (store, app.id.to_string(), app.repos[0].id.to_string())
    }

    #[tokio::test]
    async fn reads_the_layers_asked_for_from_the_profile_to_the_repo() {
        let dir = TempDir::new().unwrap();
        let (store, project_id, repo_id) = with_app(&dir).await;
        let connection = sql(&dir);
        insert(&connection, None, None, "Answer in Polish.").unwrap();
        insert(&connection, Some(&project_id), None, "Read docs/api.md.").unwrap();
        insert(&connection, None, Some(&repo_id), "Tests: `npm test`.").unwrap();

        let profile = store.rules(None, None).await.unwrap().unwrap();
        let project = store
            .rules(Some("app".to_owned()), None)
            .await
            .unwrap()
            .unwrap();
        let repo = store
            .rules(Some("app".to_owned()), Some("web".to_owned()))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            profile,
            [rules(LayerKind::Profile, None, "Answer in Polish.")]
        );
        assert_eq!(project, repo[..2]);
        assert_eq!(
            repo,
            [
                rules(LayerKind::Profile, None, "Answer in Polish."),
                rules(LayerKind::Project, Some("app"), "Read docs/api.md."),
                rules(LayerKind::Repo, Some("web"), "Tests: `npm test`."),
            ]
        );
    }

    #[tokio::test]
    async fn a_layer_without_rules_has_an_empty_text() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;

        let layers = store
            .rules(Some("app".to_owned()), Some("web".to_owned()))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            layers,
            [
                rules(LayerKind::Profile, None, ""),
                rules(LayerKind::Project, Some("app"), ""),
                rules(LayerKind::Repo, Some("web"), ""),
            ]
        );
    }

    #[tokio::test]
    async fn names_the_project_or_the_repo_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;

        let project = store.rules(Some("crm".to_owned()), None).await.unwrap();
        let repo = store
            .rules(Some("app".to_owned()), Some("api".to_owned()))
            .await
            .unwrap();

        assert_eq!(
            project,
            Err(LayerError::UnknownProject {
                name: "crm".to_owned()
            })
        );
        assert_eq!(
            repo,
            Err(LayerError::UnknownRepo {
                project: "app".to_owned(),
                name: "api".to_owned()
            })
        );
    }

    #[tokio::test]
    async fn sets_the_rules_of_each_layer_and_reads_them_back_after_reopening() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;

        let profile = store
            .set_rules(None, None, "Answer in Polish.".to_owned())
            .await
            .unwrap()
            .unwrap();
        store
            .set_rules(Some("app".to_owned()), None, "Read docs/api.md.".to_owned())
            .await
            .unwrap()
            .unwrap();
        let repo = store
            .set_rules(
                Some("app".to_owned()),
                Some("web".to_owned()),
                "Tests: `npm test`.".to_owned(),
            )
            .await
            .unwrap()
            .unwrap();
        drop(store);
        let read = open(&dir)
            .await
            .rules(Some("app".to_owned()), Some("web".to_owned()))
            .await
            .unwrap()
            .unwrap();

        let all = [
            rules(LayerKind::Profile, None, "Answer in Polish."),
            rules(LayerKind::Project, Some("app"), "Read docs/api.md."),
            rules(LayerKind::Repo, Some("web"), "Tests: `npm test`."),
        ];
        assert_eq!(profile, all[..1]);
        assert_eq!(repo, all);
        assert_eq!(read, all);
    }

    #[tokio::test]
    async fn a_second_set_updates_the_row_of_the_first_and_each_logs_its_text() {
        let dir = TempDir::new().unwrap();
        let (store, project_id, _) = with_app(&dir).await;
        for text in ["Read docs/api.md.", ""] {
            store
                .set_rules(Some("app".to_owned()), None, text.to_owned())
                .await
                .unwrap()
                .unwrap();
        }

        let rows = rows(&dir);

        let [(id, project, repo, text)] = rows.as_slice() else {
            panic!("{rows:?}");
        };
        assert_eq!(
            (project.as_deref(), repo, text.as_str()),
            (Some(project_id.as_str()), &None, "")
        );
        let logged: Vec<(String, String, serde_json::Value)> = change_log(&dir)
            .into_iter()
            .filter(|row| row.entity == "rules")
            .map(|row| (row.entity_id, row.op, row.fields["text"].clone()))
            .collect();
        assert_eq!(
            logged,
            [
                (id.clone(), "upsert".to_owned(), "Read docs/api.md.".into()),
                (id.clone(), "upsert".to_owned(), "".into()),
            ]
        );
    }

    #[tokio::test]
    async fn setting_the_rules_of_an_unknown_project_or_repo_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;
        let logged = change_log(&dir).len();

        let project = store
            .set_rules(Some("crm".to_owned()), None, "Answer in Polish.".to_owned())
            .await
            .unwrap();
        let repo = store
            .set_rules(
                Some("app".to_owned()),
                Some("api".to_owned()),
                "Answer in Polish.".to_owned(),
            )
            .await
            .unwrap();

        assert_eq!(
            project,
            Err(LayerError::UnknownProject {
                name: "crm".to_owned()
            })
        );
        assert_eq!(
            repo,
            Err(LayerError::UnknownRepo {
                project: "app".to_owned(),
                name: "api".to_owned()
            })
        );
        assert_eq!(rows(&dir), []);
        assert_eq!(change_log(&dir).len(), logged);
    }

    #[tokio::test]
    async fn a_rules_row_belongs_to_the_profile_a_project_or_a_repo_and_the_profile_has_one() {
        let dir = TempDir::new().unwrap();
        let (_store, project_id, repo_id) = with_app(&dir).await;
        let connection = sql(&dir);
        insert(&connection, None, None, "Answer in Polish.").unwrap();

        let both = insert(&connection, Some(&project_id), Some(&repo_id), "").unwrap_err();
        let second_profile = insert(&connection, None, None, "").unwrap_err();
        insert(&connection, Some(&project_id), None, "").unwrap();
        let second_project = insert(&connection, Some(&project_id), None, "").unwrap_err();

        assert_eq!(
            [both, second_profile, second_project].map(|error| error.to_string()),
            [
                "CHECK constraint failed: project_id IS NULL OR repo_id IS NULL",
                "UNIQUE constraint failed: index 'rules_of_the_profile'",
                "UNIQUE constraint failed: rules.project_id",
            ]
        );
    }
}
