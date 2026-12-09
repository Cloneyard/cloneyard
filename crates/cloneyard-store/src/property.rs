use anyhow::Context as _;
use cloneyard_api::layer::LayerKind;
use cloneyard_api::property::{Key, Value};
use rusqlite::{Connection, params_from_iter};
use serde_json::json;
use ulid::Ulid;

use crate::layer::{Layer, UnknownLayer, first, first_in_write, layers};
use crate::store::Store;
use crate::write::{Changes, Entity};

/// A property that a layer sets, with its key and its value as they are stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredProperty {
    pub kind: LayerKind,
    /// The name of the project or the repo, or `None` for the profile.
    pub name: Option<String>,
    pub key: String,
    /// The text itself, or a JSON array for a key whose value is a list.
    pub value: String,
}

impl Store {
    /// The properties that the profile, project `project` when one is given, and its repo `repo` when that is given too set, layer by layer from the profile's, or which of the two names no project or repo has.
    ///
    /// # Errors
    ///
    /// When the database can't be read.
    pub async fn properties(
        &self,
        project: Option<String>,
        repo: Option<String>,
    ) -> anyhow::Result<Result<Vec<StoredProperty>, UnknownLayer>> {
        self.call(move |connection| {
            match layers(|sql, params| first(connection, sql, params), project, repo)? {
                Ok(layers) => Ok(Ok(read(
                    |sql, params| pairs(connection, sql, params),
                    layers,
                )?)),
                Err(unknown) => Ok(Err(unknown)),
            }
        })
        .await
        .context("cannot read the properties")
    }

    /// Sets property `key` of repo `repo` in project `project`, of the project when no repo is given, or of the profile when no project is either, to `value`, and gives the properties that the profile, the project and the repo named set, layer by layer; or writes nothing and gives which of the two names no project or repo has.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn set_property(
        &self,
        project: Option<String>,
        repo: Option<String>,
        key: Key,
        value: Value,
    ) -> anyhow::Result<Result<Vec<StoredProperty>, UnknownLayer>> {
        self.write(move |changes| {
            let layers = match layers(
                |sql, params| first_in_write(changes, sql, params),
                project,
                repo,
            )? {
                Ok(layers) => layers,
                Err(unknown) => return Ok(Err(unknown)),
            };
            let layer = layers.last().context("no layer to set")?;
            if let Some(id) = row_of(changes, layer, key)? {
                changes.update(
                    Entity::Property,
                    &[("id", json!(id)), ("value", json!(value))],
                )?;
            } else {
                let mut fields = vec![("id", json!(Ulid::generate()))];
                if let (Some(column), Some(id)) = (layer.column(), &layer.id) {
                    fields.push((column, json!(id)));
                }
                fields.push(("key", json!(key)));
                fields.push(("value", json!(value)));
                changes.insert(Entity::Property, &fields)?;
            }
            Ok(Ok(read(
                |sql, params| pairs_in_write(changes, sql, params),
                layers,
            )?))
        })
        .await
        .with_context(|| format!("cannot set property {key}"))
    }
}

impl Store {
    /// Removes property `key` of repo `repo` in project `project`, of the project when no repo is given, or of the profile when no project is either, when that layer sets it, and gives the properties that the profile, the project and the repo named set, layer by layer; or writes nothing and gives which of the two names no project or repo has.
    ///
    /// # Errors
    ///
    /// When the database can't be read or written.
    pub async fn unset_property(
        &self,
        project: Option<String>,
        repo: Option<String>,
        key: Key,
    ) -> anyhow::Result<Result<Vec<StoredProperty>, UnknownLayer>> {
        self.write(move |changes| {
            let layers = match layers(
                |sql, params| first_in_write(changes, sql, params),
                project,
                repo,
            )? {
                Ok(layers) => layers,
                Err(unknown) => return Ok(Err(unknown)),
            };
            let layer = layers.last().context("no layer to unset")?;
            if let Some(id) = row_of(changes, layer, key)? {
                changes.delete(Entity::Property, &[("id", json!(id))])?;
            }
            Ok(Ok(read(
                |sql, params| pairs_in_write(changes, sql, params),
                layers,
            )?))
        })
        .await
        .with_context(|| format!("cannot unset property {key}"))
    }
}

/// The id of the row of `layer` that sets `key`, if it has one.
fn row_of(changes: &Changes<'_>, layer: &Layer, key: Key) -> rusqlite::Result<Option<String>> {
    let (condition, mut params) = layer.row();
    let sql = format!(
        "SELECT id FROM property WHERE {condition} AND key = ?{}",
        params.len() + 1
    );
    params.push(key.as_str());
    first_in_write(changes, &sql, &params)
}

/// The properties that `layers` set, layer by layer; `pairs` gives the first two columns of the rows of a query.
fn read(
    pairs: impl Fn(&str, &[&str]) -> rusqlite::Result<Vec<(String, String)>>,
    layers: Vec<Layer>,
) -> rusqlite::Result<Vec<StoredProperty>> {
    let mut stored = Vec::new();
    for layer in layers {
        let (condition, params) = layer.row();
        let rows = pairs(
            &format!("SELECT key, value FROM property WHERE {condition} ORDER BY key"),
            &params,
        )?;
        stored.extend(rows.into_iter().map(|(key, value)| StoredProperty {
            kind: layer.kind,
            name: layer.name.clone(),
            key,
            value,
        }));
    }
    Ok(stored)
}

/// The first two columns of the rows of a query.
fn pairs(
    connection: &Connection,
    sql: &str,
    params: &[&str],
) -> rusqlite::Result<Vec<(String, String)>> {
    connection
        .prepare(sql)?
        .query_map(params_from_iter(params), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect()
}

/// `pairs` inside a write.
fn pairs_in_write(
    changes: &Changes<'_>,
    sql: &str,
    params: &[&str],
) -> rusqlite::Result<Vec<(String, String)>> {
    changes.query_rows(sql, params_from_iter(params), |row| {
        Ok((row.get(0)?, row.get(1)?))
    })
}

#[cfg(test)]
mod tests {
    use cloneyard_api::layer::LayerKind;
    use cloneyard_api::property::{Key, Value};
    use rusqlite::Connection;
    use serde_json::json;
    use tempfile::TempDir;
    use ulid::Ulid;

    use super::StoredProperty;
    use crate::UnknownLayer;
    use crate::store::Store;
    use crate::store::tests::{change_log, new_repo, open, sql};

    type Row = (String, Option<String>, Option<String>, String, String);

    fn rows(dir: &TempDir) -> Vec<Row> {
        sql(dir)
            .prepare("SELECT id, project_id, repo_id, key, value FROM property ORDER BY rowid")
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn stored(kind: LayerKind, name: Option<&str>, key: &str, value: &str) -> StoredProperty {
        StoredProperty {
            kind,
            name: name.map(str::to_owned),
            key: key.to_owned(),
            value: value.to_owned(),
        }
    }

    fn text(text: &str) -> Value {
        Value::Text(text.to_owned())
    }

    fn insert(
        connection: &Connection,
        project_id: Option<&str>,
        repo_id: Option<&str>,
        key: &str,
    ) -> rusqlite::Result<usize> {
        connection.execute(
            "INSERT INTO property (id, project_id, repo_id, key, value) VALUES (?1, ?2, ?3, ?4, 'x')",
            (Ulid::generate().to_string(), project_id, repo_id, key),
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
    async fn sets_a_property_of_each_layer_and_gives_those_of_the_layers_named() {
        let dir = TempDir::new().unwrap();
        let (store, project_id, repo_id) = with_app(&dir).await;

        let profile = store
            .set_property(None, None, Key::Account, text("personal"))
            .await
            .unwrap()
            .unwrap();
        let project = store
            .set_property(
                Some("app".to_owned()),
                None,
                Key::AllowedAccounts,
                Value::List(vec!["personal".to_owned(), "work".to_owned()]),
            )
            .await
            .unwrap()
            .unwrap();
        let repo = store
            .set_property(
                Some("app".to_owned()),
                Some("web".to_owned()),
                Key::Test,
                text("cargo test"),
            )
            .await
            .unwrap()
            .unwrap();

        let all = [
            stored(LayerKind::Profile, None, "account", "personal"),
            stored(
                LayerKind::Project,
                Some("app"),
                "allowed-accounts",
                r#"["personal","work"]"#,
            ),
            stored(LayerKind::Repo, Some("web"), "test", "cargo test"),
        ];
        assert_eq!(profile, all[..1]);
        assert_eq!(project, all[..2]);
        assert_eq!(repo, all);
        let rows: Vec<(Option<String>, Option<String>, String)> = rows(&dir)
            .into_iter()
            .map(|(_, project, repo, key, _)| (project, repo, key))
            .collect();
        assert_eq!(
            rows,
            [
                (None, None, "account".to_owned()),
                (Some(project_id), None, "allowed-accounts".to_owned()),
                (None, Some(repo_id), "test".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn reads_the_properties_of_the_layers_asked_for_also_after_reopening() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;
        for (project, repo, key, value) in [
            (None, None, Key::Test, "make test"),
            (Some("app"), None, Key::Branch, "main"),
            (Some("app"), Some("web"), Key::Test, "cargo test"),
            (Some("app"), Some("web"), Key::Lint, "cargo clippy"),
        ] {
            store
                .set_property(
                    project.map(str::to_owned),
                    repo.map(str::to_owned),
                    key,
                    text(value),
                )
                .await
                .unwrap()
                .unwrap();
        }
        drop(store);
        let store = open(&dir).await;

        let profile = store.properties(None, None).await.unwrap().unwrap();
        let project = store
            .properties(Some("app".to_owned()), None)
            .await
            .unwrap()
            .unwrap();
        let repo = store
            .properties(Some("app".to_owned()), Some("web".to_owned()))
            .await
            .unwrap()
            .unwrap();

        let all = [
            stored(LayerKind::Profile, None, "test", "make test"),
            stored(LayerKind::Project, Some("app"), "branch", "main"),
            stored(LayerKind::Repo, Some("web"), "lint", "cargo clippy"),
            stored(LayerKind::Repo, Some("web"), "test", "cargo test"),
        ];
        assert_eq!(profile, all[..1]);
        assert_eq!(project, all[..2]);
        assert_eq!(repo, all);
    }

    #[tokio::test]
    async fn reads_a_row_as_it_is_stored_also_with_a_key_it_has_no_type_for() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;
        insert(&sql(&dir), None, None, "budget").unwrap();

        let profile = store.properties(None, None).await.unwrap().unwrap();

        assert_eq!(profile, [stored(LayerKind::Profile, None, "budget", "x")]);
    }

    #[tokio::test]
    async fn names_the_project_or_the_repo_whose_properties_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;

        let project = store
            .properties(Some("crm".to_owned()), None)
            .await
            .unwrap();
        let repo = store
            .properties(Some("app".to_owned()), Some("api".to_owned()))
            .await
            .unwrap();

        assert_eq!(
            project,
            Err(UnknownLayer::Project {
                name: "crm".to_owned()
            })
        );
        assert_eq!(
            repo,
            Err(UnknownLayer::Repo {
                project: "app".to_owned(),
                name: "api".to_owned()
            })
        );
    }

    #[tokio::test]
    async fn a_second_set_updates_the_row_of_the_first_and_each_logs_its_value() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;
        let list = Value::List(vec!["personal".to_owned()]);
        for value in [text("npm test"), text("cargo test")] {
            store
                .set_property(None, None, Key::Test, value)
                .await
                .unwrap()
                .unwrap();
        }
        store
            .set_property(Some("app".to_owned()), None, Key::AllowedAccounts, list)
            .await
            .unwrap()
            .unwrap();

        let rows = rows(&dir);

        let [(test, None, None, _, value), (allowed, ..)] = rows.as_slice() else {
            panic!("{rows:?}");
        };
        assert_eq!(value, "cargo test");
        let logged: Vec<(String, String, serde_json::Value)> = change_log(&dir)
            .into_iter()
            .filter(|row| row.entity == "property")
            .map(|row| (row.entity_id, row.op, row.fields["value"].clone()))
            .collect();
        assert_eq!(
            logged,
            [
                (test.clone(), "upsert".to_owned(), json!("npm test")),
                (test.clone(), "upsert".to_owned(), json!("cargo test")),
                (allowed.clone(), "upsert".to_owned(), json!(["personal"])),
            ]
        );
    }

    #[tokio::test]
    async fn unset_removes_the_row_of_the_layer_logs_a_delete_and_gives_what_the_layers_set_now() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;
        for (project, key, value) in [
            (None, Key::Test, "make test"),
            (Some("app"), Key::Test, "npm test"),
            (Some("app"), Key::Install, "npm ci"),
        ] {
            store
                .set_property(project.map(str::to_owned), None, key, text(value))
                .await
                .unwrap()
                .unwrap();
        }
        let test = rows(&dir)[1].0.clone();

        let left = store
            .unset_property(Some("app".to_owned()), None, Key::Test)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            left,
            [
                stored(LayerKind::Profile, None, "test", "make test"),
                stored(LayerKind::Project, Some("app"), "install", "npm ci"),
            ]
        );
        let keys: Vec<String> = rows(&dir).into_iter().map(|row| row.3).collect();
        assert_eq!(keys, ["test", "install"]);
        let last = change_log(&dir).pop().unwrap();
        assert_eq!(
            (last.entity, last.entity_id, last.op, last.fields),
            (
                "property".to_owned(),
                test.clone(),
                "delete".to_owned(),
                json!({"id": test})
            )
        );
    }

    #[tokio::test]
    async fn unsetting_a_key_the_layer_does_not_set_changes_nothing() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;
        store
            .set_property(None, None, Key::Test, text("make test"))
            .await
            .unwrap()
            .unwrap();
        let logged = change_log(&dir).len();

        let left = store
            .unset_property(Some("app".to_owned()), Some("web".to_owned()), Key::Test)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            left,
            [stored(LayerKind::Profile, None, "test", "make test")]
        );
        assert_eq!(rows(&dir).len(), 1);
        assert_eq!(change_log(&dir).len(), logged);
    }

    #[tokio::test]
    async fn setting_or_unsetting_a_property_of_an_unknown_project_or_repo_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let (store, ..) = with_app(&dir).await;
        let logged = change_log(&dir).len();

        let project = store
            .set_property(Some("crm".to_owned()), None, Key::Test, text("npm test"))
            .await
            .unwrap();
        let repo = store
            .set_property(
                Some("app".to_owned()),
                Some("api".to_owned()),
                Key::Test,
                text("npm test"),
            )
            .await
            .unwrap();

        assert_eq!(
            project,
            Err(UnknownLayer::Project {
                name: "crm".to_owned()
            })
        );
        assert_eq!(
            repo,
            Err(UnknownLayer::Repo {
                project: "app".to_owned(),
                name: "api".to_owned()
            })
        );
        assert_eq!(
            store
                .unset_property(Some("crm".to_owned()), None, Key::Test)
                .await
                .unwrap(),
            project
        );
        assert_eq!(
            store
                .unset_property(Some("app".to_owned()), Some("api".to_owned()), Key::Test)
                .await
                .unwrap(),
            repo
        );
        assert_eq!(rows(&dir), []);
        assert_eq!(change_log(&dir).len(), logged);
    }

    #[tokio::test]
    async fn a_property_row_belongs_to_one_layer_which_sets_a_key_once() {
        let dir = TempDir::new().unwrap();
        let (_store, project_id, repo_id) = with_app(&dir).await;
        let connection = sql(&dir);
        insert(&connection, None, None, "test").unwrap();
        insert(&connection, Some(&project_id), None, "test").unwrap();
        insert(&connection, None, Some(&repo_id), "test").unwrap();
        insert(&connection, None, None, "lint").unwrap();

        let errors = [
            insert(&connection, Some(&project_id), Some(&repo_id), "build"),
            insert(&connection, None, None, "test"),
            insert(&connection, Some(&project_id), None, "test"),
            insert(&connection, None, Some(&repo_id), "test"),
        ]
        .map(|result| result.unwrap_err().to_string());

        assert_eq!(
            errors,
            [
                "CHECK constraint failed: project_id IS NULL OR repo_id IS NULL",
                "UNIQUE constraint failed: property.key",
                "UNIQUE constraint failed: property.project_id, property.key",
                "UNIQUE constraint failed: property.repo_id, property.key",
            ]
        );
    }
}
