use anyhow::Context as _;
use cloneyard_api::rules::{LayerError, LayerKind};
use rusqlite::{OptionalExtension as _, params_from_iter};

use crate::store::Store;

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
            let find = |sql: &str, params: &[&str]| {
                connection
                    .query_row(sql, params_from_iter(params), |row| row.get(0))
                    .optional()
            };
            let layers = match layers(find, project, repo)? {
                Ok(layers) => layers,
                Err(error) => return Ok(Err(error)),
            };
            let rules = layers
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
                .collect::<rusqlite::Result<_>>()?;
            Ok(Ok(rules))
        })
        .await
        .context("cannot read the rules")
    }
}

/// A layer asked for, with the id of its project or repo.
struct Layer {
    kind: LayerKind,
    name: Option<String>,
    id: Option<String>,
}

impl Layer {
    /// The condition on `rules` that picks the layer's row, and its params.
    fn row(&self) -> (&'static str, Vec<&str>) {
        let id = self.id.as_deref().into_iter().collect();
        match self.kind {
            LayerKind::Profile => ("project_id IS NULL AND repo_id IS NULL", id),
            LayerKind::Project => ("project_id = ?1", id),
            LayerKind::Repo => ("repo_id = ?1", id),
        }
    }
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
    use crate::store::tests::{new_repo, open, sql};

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
