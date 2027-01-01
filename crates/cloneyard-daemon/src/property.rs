use anyhow::bail;
use cloneyard_api::layer::LayerKind;
use cloneyard_api::property::{
    Key, Properties, Property, SetError, SetParams, ShowError, ShowParams, Source, UnsetError,
    UnsetParams, Value,
};
use cloneyard_store::{StoredProperty, UnknownLayer};

use crate::node::Node;

/// Every property of repo `repo` in project `project`, as its layers and those of the project and the profile resolve it.
pub(crate) async fn of_repo(
    node: &Node,
    project: &str,
    repo: &str,
) -> anyhow::Result<Vec<Property>> {
    match node
        .store
        .properties(Some(project.to_owned()), Some(repo.to_owned()))
        .await?
    {
        Ok(stored) => Ok(resolve(stored)),
        Err(UnknownLayer::Project { name }) => bail!("no project {name}"),
        Err(UnknownLayer::Repo { project, name }) => bail!("no repo {name} in project {project}"),
    }
}

/// The text of `key` in `properties`, if a layer sets it.
pub(crate) fn text(properties: &[Property], key: Key) -> Option<&str> {
    match value(properties, key)? {
        Value::Text(text) => Some(text),
        Value::List(_) => None,
    }
}

/// The list of `key` in `properties`, if a layer sets it.
pub(crate) fn list(properties: &[Property], key: Key) -> Option<&[String]> {
    match value(properties, key)? {
        Value::List(list) => Some(list),
        Value::Text(_) => None,
    }
}

fn value(properties: &[Property], key: Key) -> Option<&Value> {
    properties
        .iter()
        .find(|property| property.key == key)?
        .value
        .as_ref()
}

pub(crate) async fn show(
    node: &Node,
    params: ShowParams,
) -> anyhow::Result<Result<Properties, ShowError>> {
    let ShowParams { project, repo } = params;
    Ok(node
        .store
        .properties(project, repo)
        .await?
        .map(properties)
        .map_err(|unknown| match unknown {
            UnknownLayer::Project { name } => ShowError::UnknownProject { name },
            UnknownLayer::Repo { project, name } => ShowError::UnknownRepo { project, name },
        }))
}

/// Sets a property after checking its key, its layer and its value, and gives every property as the same layers resolve it.
pub(crate) async fn set(
    node: &Node,
    params: SetParams,
) -> anyhow::Result<Result<Properties, SetError>> {
    let SetParams {
        project,
        repo,
        key,
        value,
    } = params;
    let Ok(key) = key.parse::<Key>() else {
        return Ok(Err(SetError::UnknownKey {
            key,
            known: Key::ALL.to_vec(),
        }));
    };
    let layer = match (&project, &repo) {
        (None, _) => LayerKind::Profile,
        (Some(_), None) => LayerKind::Project,
        (Some(_), Some(_)) => LayerKind::Repo,
    };
    if !key.layers().contains(&layer) {
        return Ok(Err(SetError::WrongLayer {
            key,
            layer,
            layers: key.layers().to_vec(),
        }));
    }
    let Some(value) = key.check(value) else {
        return Ok(Err(SetError::InvalidValue {
            key,
            expected: key.expected().to_owned(),
        }));
    };
    if matches!(key, Key::Account | Key::AllowedAccounts) {
        let accounts = node.store.accounts(node.id).await?;
        if let Some(name) = value
            .texts()
            .iter()
            .find(|name| !accounts.iter().any(|account| &account.name == *name))
        {
            return Ok(Err(SetError::UnknownAccount { name: name.clone() }));
        }
    }
    Ok(node
        .store
        .set_property(project, repo, key, value)
        .await?
        .map(properties)
        .map_err(|unknown| match unknown {
            UnknownLayer::Project { name } => SetError::UnknownProject { name },
            UnknownLayer::Repo { project, name } => SetError::UnknownRepo { project, name },
        }))
}

/// Removes a property from a layer, when it sets it, and gives every property as the same layers resolve it.
pub(crate) async fn unset(
    node: &Node,
    params: UnsetParams,
) -> anyhow::Result<Result<Properties, UnsetError>> {
    let UnsetParams { project, repo, key } = params;
    let Ok(key) = key.parse::<Key>() else {
        return Ok(Err(UnsetError::UnknownKey {
            key,
            known: Key::ALL.to_vec(),
        }));
    };
    Ok(node
        .store
        .unset_property(project, repo, key)
        .await?
        .map(properties)
        .map_err(|unknown| match unknown {
            UnknownLayer::Project { name } => UnsetError::UnknownProject { name },
            UnknownLayer::Repo { project, name } => UnsetError::UnknownRepo { project, name },
        }))
}

/// Every key, with its value from the last layer in `stored` that sets it.
fn properties(stored: Vec<StoredProperty>) -> Properties {
    Properties {
        properties: resolve(stored),
    }
}

/// Every key of `Key::ALL`, in its order, with the value and the layer of the last of `stored` that sets it; a row whose key or value the daemon can't read is left out, with a warning.
pub(crate) fn resolve(stored: Vec<StoredProperty>) -> Vec<Property> {
    let mut properties: Vec<Property> = Key::ALL
        .into_iter()
        .map(|key| Property {
            key,
            value: None,
            source: None,
        })
        .collect();
    for row in stored {
        let Some((key, value)) = read(&row) else {
            tracing::warn!(
                key = row.key,
                value = row.value,
                layer = ?row.kind,
                name = row.name,
                "a property the daemon can't read is left out"
            );
            continue;
        };
        if let Some(property) = properties.iter_mut().find(|property| property.key == key) {
            property.value = Some(value);
            property.source = Some(Source {
                kind: row.kind,
                name: row.name,
            });
        }
    }
    properties
}

/// The key and the value of `row`, if its key is one the daemon knows, its layer can set it and its value is one of that key.
fn read(row: &StoredProperty) -> Option<(Key, Value)> {
    let key: Key = row.key.parse().ok()?;
    if !key.layers().contains(&row.kind) {
        return None;
    }
    let value = if key.is_list() {
        Value::List(serde_json::from_str(&row.value).ok()?)
    } else {
        Value::Text(row.value.clone())
    };
    Some((key, key.check(value)?))
}

#[cfg(test)]
mod tests {
    use cloneyard_api::account::Provider;
    use cloneyard_api::layer::LayerKind;
    use cloneyard_api::property::{
        Key, Properties, Property, Set, SetError, SetParams, Show, ShowError, ShowParams, Source,
        Unset, UnsetError, UnsetParams, Value,
    };
    use cloneyard_rpc::{ClientError, Error};
    use cloneyard_store::StoredProperty;
    use serde_json::json;
    use tempfile::TempDir;

    use super::resolve;
    use crate::paths;
    use crate::router::tests::{TestClient, connect, new_repo, open_node};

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

    fn list(names: &[&str]) -> Value {
        Value::List(names.iter().map(|name| (*name).to_owned()).collect())
    }

    fn source(kind: LayerKind, name: Option<&str>) -> Source {
        Source {
            kind,
            name: name.map(str::to_owned),
        }
    }

    /// The value and the source of `key` in `properties`.
    fn of(properties: &[Property], key: Key) -> (Option<Value>, Option<Source>) {
        let property = properties
            .iter()
            .find(|property| property.key == key)
            .unwrap();
        (property.value.clone(), property.source.clone())
    }

    fn set(project: Option<&str>, repo: Option<&str>, key: &str, value: Value) -> SetParams {
        SetParams {
            project: project.map(str::to_owned),
            repo: repo.map(str::to_owned),
            key: key.to_owned(),
            value,
        }
    }

    fn show(project: Option<&str>, repo: Option<&str>) -> ShowParams {
        ShowParams {
            project: project.map(str::to_owned),
            repo: repo.map(str::to_owned),
        }
    }

    async fn client(dir: &TempDir) -> TestClient {
        let node = open_node(dir).await;
        node.store
            .add_project(node.id, "app", Some(new_repo("web", "/code/web")))
            .await
            .unwrap()
            .unwrap();
        for name in ["personal", "work"] {
            node.store
                .add_account(
                    node.id,
                    name,
                    Provider::ClaudeCode,
                    &format!("/data/{name}"),
                )
                .await
                .unwrap()
                .unwrap();
        }
        connect(node)
    }

    fn rpc_error<E: std::fmt::Debug>(result: Result<Properties, ClientError<E>>) -> Error {
        match result {
            Err(ClientError::Rpc(error)) => error,
            other => panic!("expected an error of JSON-RPC, got {other:?}"),
        }
    }

    async fn set_error(client: &mut TestClient, params: SetParams) -> SetError {
        match client.request::<Set>(params).await {
            Err(ClientError::Method(error)) => error,
            other => panic!("expected an error of property.set, got {other:?}"),
        }
    }

    #[test]
    fn resolves_every_key_in_order_with_the_value_of_the_last_layer_that_sets_it() {
        let properties = resolve(vec![
            stored(LayerKind::Profile, None, "test", "make test"),
            stored(LayerKind::Profile, None, "account", "personal"),
            stored(LayerKind::Project, Some("app"), "test", "npm test"),
            stored(
                LayerKind::Project,
                Some("app"),
                "allowed-accounts",
                r#"["personal","work"]"#,
            ),
            stored(LayerKind::Repo, Some("web"), "test", "cargo test"),
        ]);

        let keys: Vec<Key> = properties.iter().map(|property| property.key).collect();
        assert_eq!(keys, Key::ALL);
        assert_eq!(
            of(&properties, Key::Test),
            (
                Some(text("cargo test")),
                Some(source(LayerKind::Repo, Some("web")))
            )
        );
        assert_eq!(
            of(&properties, Key::Account),
            (
                Some(text("personal")),
                Some(source(LayerKind::Profile, None))
            )
        );
        assert_eq!(
            of(&properties, Key::AllowedAccounts),
            (
                Some(list(&["personal", "work"])),
                Some(source(LayerKind::Project, Some("app")))
            )
        );
        assert_eq!(of(&properties, Key::Install), (None, None));
    }

    #[test]
    fn leaves_out_a_row_whose_key_value_or_layer_it_cannot_read() {
        let properties = resolve(vec![
            stored(LayerKind::Profile, None, "test", "cargo test"),
            stored(LayerKind::Project, Some("app"), "test", "one\ntwo"),
            stored(LayerKind::Project, Some("app"), "budget", "2000"),
            stored(
                LayerKind::Project,
                Some("app"),
                "allowed-accounts",
                "personal",
            ),
            stored(LayerKind::Repo, Some("web"), "branch", "-x"),
            stored(
                LayerKind::Repo,
                Some("web"),
                "allowed-accounts",
                r#"["work"]"#,
            ),
            stored(LayerKind::Repo, Some("web"), "account", "work"),
        ]);

        assert_eq!(properties.len(), Key::ALL.len());
        assert_eq!(
            of(&properties, Key::Test),
            (
                Some(text("cargo test")),
                Some(source(LayerKind::Profile, None))
            )
        );
        assert_eq!(of(&properties, Key::AllowedAccounts), (None, None));
        assert_eq!(of(&properties, Key::Branch), (None, None));
        assert_eq!(of(&properties, Key::Account), (None, None));
    }

    #[tokio::test]
    async fn sets_a_property_of_each_layer_and_gives_every_key_of_the_layers_named() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let profile = client
            .request::<Set>(set(None, None, "account", text("personal")))
            .await
            .unwrap();
        let project = client
            .request::<Set>(set(
                Some("app"),
                None,
                "allowed-accounts",
                list(&["work", "personal", "work"]),
            ))
            .await
            .unwrap();
        let repo = client
            .request::<Set>(set(
                Some("app"),
                Some("web"),
                "test",
                text("  cargo test \n"),
            ))
            .await
            .unwrap();
        let profile_again = client
            .request::<Set>(set(None, None, "branch", text("origin/main")))
            .await
            .unwrap();

        assert_eq!(
            of(&profile.properties, Key::Account),
            (
                Some(text("personal")),
                Some(source(LayerKind::Profile, None))
            )
        );
        assert_eq!(
            of(&project.properties, Key::AllowedAccounts),
            (
                Some(list(&["work", "personal"])),
                Some(source(LayerKind::Project, Some("app")))
            )
        );
        assert_eq!(
            of(&repo.properties, Key::Test),
            (
                Some(text("cargo test")),
                Some(source(LayerKind::Repo, Some("web")))
            )
        );
        assert_eq!(
            of(&repo.properties, Key::Account),
            of(&profile.properties, Key::Account)
        );
        assert_eq!(
            profile_again,
            Properties {
                properties: Key::ALL
                    .into_iter()
                    .map(|key| match key {
                        Key::Account => Property {
                            key,
                            value: Some(text("personal")),
                            source: Some(source(LayerKind::Profile, None)),
                        },
                        Key::Branch => Property {
                            key,
                            value: Some(text("origin/main")),
                            source: Some(source(LayerKind::Profile, None)),
                        },
                        _ => Property {
                            key,
                            value: None,
                            source: None,
                        },
                    })
                    .collect()
            }
        );
    }

    #[tokio::test]
    async fn refuses_an_unknown_key_with_the_known_ones() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let error = set_error(&mut client, set(None, None, "tset", text("x"))).await;

        assert_eq!(
            error,
            SetError::UnknownKey {
                key: "tset".to_owned(),
                known: Key::ALL.to_vec()
            }
        );
        assert_eq!(
            error.to_string(),
            "no property tset; the properties are install, test, lint, build, branch, account, allowed-accounts, attribution"
        );
    }

    #[tokio::test]
    async fn refuses_a_value_that_is_not_one_of_its_key() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let mut errors = Vec::new();
        for (key, value) in [
            ("test", text("")),
            ("test", text("cargo test\ncargo clippy")),
            ("install", list(&["npm", "ci"])),
            ("branch", text("-x")),
            ("branch", text("a..b")),
            ("account", list(&["personal"])),
            ("allowed-accounts", text("personal")),
            ("allowed-accounts", list(&[])),
            ("attribution", text("no")),
        ] {
            errors.push(
                set_error(&mut client, set(Some("app"), None, key, value))
                    .await
                    .to_string(),
            );
        }

        assert_eq!(
            errors,
            [
                "test takes a command on one line",
                "test takes a command on one line",
                "install takes a command on one line",
                "branch takes the name of a branch, such as main or origin/main",
                "branch takes the name of a branch, such as main or origin/main",
                "account takes the name of an account",
                "allowed-accounts takes one or more names of accounts",
                "allowed-accounts takes one or more names of accounts",
                "attribution takes on or off",
            ]
        );
    }

    #[tokio::test]
    async fn refuses_a_key_on_a_layer_that_cannot_set_it() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let errors = [
            set_error(
                &mut client,
                set(
                    Some("app"),
                    Some("web"),
                    "allowed-accounts",
                    list(&["work"]),
                ),
            )
            .await,
            set_error(
                &mut client,
                set(None, None, "allowed-accounts", list(&["work"])),
            )
            .await,
            set_error(
                &mut client,
                set(Some("app"), Some("web"), "account", text("work")),
            )
            .await,
        ];

        assert_eq!(
            errors[0],
            SetError::WrongLayer {
                key: Key::AllowedAccounts,
                layer: LayerKind::Repo,
                layers: vec![LayerKind::Project]
            }
        );
        assert_eq!(
            errors.map(|error| error.to_string()),
            [
                "allowed-accounts can't be set on a repo, only on a project",
                "allowed-accounts can't be set on your profile, only on a project",
                "account can't be set on a repo, only on your profile or a project",
            ]
        );
    }

    #[tokio::test]
    async fn refuses_an_account_that_no_account_has_and_a_project_or_repo_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let errors = [
            set_error(&mut client, set(None, None, "account", text("other"))).await,
            set_error(
                &mut client,
                set(
                    Some("app"),
                    None,
                    "allowed-accounts",
                    list(&["work", "other"]),
                ),
            )
            .await,
            set_error(
                &mut client,
                set(Some("crm"), None, "test", text("npm test")),
            )
            .await,
            set_error(
                &mut client,
                set(Some("app"), Some("api"), "test", text("npm test")),
            )
            .await,
        ];

        assert_eq!(
            errors,
            [
                SetError::UnknownAccount {
                    name: "other".to_owned()
                },
                SetError::UnknownAccount {
                    name: "other".to_owned()
                },
                SetError::UnknownProject {
                    name: "crm".to_owned()
                },
                SetError::UnknownRepo {
                    project: "app".to_owned(),
                    name: "api".to_owned()
                },
            ]
        );
    }

    #[tokio::test]
    async fn shows_every_key_as_the_layers_asked_for_resolve_it() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;
        for (project, repo, key, value) in [
            (None, None, "test", "make test"),
            (Some("app"), None, "test", "npm test"),
            (Some("app"), None, "install", "npm ci"),
            (Some("app"), Some("web"), "test", "cargo test"),
        ] {
            client
                .request::<Set>(set(project, repo, key, text(value)))
                .await
                .unwrap();
        }

        let mut tests = Vec::new();
        for params in [
            show(None, None),
            show(Some("app"), None),
            show(Some("app"), Some("web")),
        ] {
            let properties = client.request::<Show>(params).await.unwrap().properties;
            assert_eq!(properties.len(), Key::ALL.len());
            tests.push((of(&properties, Key::Test), of(&properties, Key::Install).1));
        }

        assert_eq!(
            tests,
            [
                (
                    (
                        Some(text("make test")),
                        Some(source(LayerKind::Profile, None))
                    ),
                    None
                ),
                (
                    (
                        Some(text("npm test")),
                        Some(source(LayerKind::Project, Some("app")))
                    ),
                    Some(source(LayerKind::Project, Some("app")))
                ),
                (
                    (
                        Some(text("cargo test")),
                        Some(source(LayerKind::Repo, Some("web")))
                    ),
                    Some(source(LayerKind::Project, Some("app")))
                ),
            ]
        );
    }

    #[tokio::test]
    async fn show_names_the_project_or_the_repo_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let mut errors = Vec::new();
        for params in [show(Some("crm"), None), show(Some("app"), Some("api"))] {
            match client.request::<Show>(params).await {
                Err(ClientError::Method(error)) => errors.push(error),
                other => panic!("expected an error of property.show, got {other:?}"),
            }
        }

        assert_eq!(
            errors,
            [
                ShowError::UnknownProject {
                    name: "crm".to_owned()
                },
                ShowError::UnknownRepo {
                    project: "app".to_owned(),
                    name: "api".to_owned()
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_row_the_daemon_cannot_read_leaves_show_and_set_working_without_it() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;
        client
            .request::<Set>(set(None, None, "test", text("cargo test")))
            .await
            .unwrap();
        let database = rusqlite::Connection::open(paths::database(dir.path())).unwrap();
        for (id, key, value) in [
            ("01K9Z3V6Y8Q2N5M7P4R1T0W3Y0", "budget", "2000"),
            ("01K9Z3V6Y8Q2N5M7P4R1T0W3Y1", "branch", "-x"),
        ] {
            database
                .execute(
                    "INSERT INTO property (id, key, value) VALUES (?1, ?2, ?3)",
                    (id, key, value),
                )
                .unwrap();
        }

        let shown = client.request::<Show>(show(None, None)).await.unwrap();
        let set = client
            .request::<Set>(set(None, None, "lint", text("cargo clippy")))
            .await
            .unwrap();

        assert_eq!(shown.properties.len(), Key::ALL.len());
        assert_eq!(
            of(&shown.properties, Key::Test),
            (
                Some(text("cargo test")),
                Some(source(LayerKind::Profile, None))
            )
        );
        assert_eq!(of(&shown.properties, Key::Branch), (None, None));
        assert_eq!(of(&set.properties, Key::Lint).0, Some(text("cargo clippy")));
    }

    fn unset(project: Option<&str>, repo: Option<&str>, key: &str) -> UnsetParams {
        UnsetParams {
            project: project.map(str::to_owned),
            repo: repo.map(str::to_owned),
            key: key.to_owned(),
        }
    }

    #[tokio::test]
    async fn unset_removes_a_property_from_each_layer_and_gives_what_the_key_falls_back_to() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;
        for (project, repo) in [
            (None, None),
            (Some("app"), None),
            (Some("app"), Some("web")),
        ] {
            client
                .request::<Set>(set(
                    project,
                    repo,
                    "test",
                    text(&format!("test {project:?}")),
                ))
                .await
                .unwrap();
        }

        let mut left = Vec::new();
        for (project, repo) in [
            (Some("app"), Some("web")),
            (Some("app"), None),
            (None, None),
        ] {
            let properties = client
                .request::<Unset>(unset(project, repo, "test"))
                .await
                .unwrap()
                .properties;
            left.push(of(&properties, Key::Test));
        }

        assert_eq!(
            left,
            [
                (
                    Some(text("test Some(\"app\")")),
                    Some(source(LayerKind::Project, Some("app")))
                ),
                (
                    Some(text("test None")),
                    Some(source(LayerKind::Profile, None))
                ),
                (None, None),
            ]
        );
    }

    #[tokio::test]
    async fn unset_of_a_key_the_layer_does_not_set_changes_nothing() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;
        let set = client
            .request::<Set>(set(None, None, "account", text("personal")))
            .await
            .unwrap();

        let unset = client
            .request::<Unset>(unset(Some("app"), Some("web"), "allowed-accounts"))
            .await
            .unwrap();

        assert_eq!(
            of(&unset.properties, Key::Account),
            of(&set.properties, Key::Account)
        );
        assert_eq!(of(&unset.properties, Key::AllowedAccounts), (None, None));
    }

    #[tokio::test]
    async fn unset_names_the_key_project_or_repo_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let mut errors = Vec::new();
        for params in [
            unset(None, None, "tset"),
            unset(Some("crm"), None, "test"),
            unset(Some("app"), Some("api"), "test"),
        ] {
            match client.request::<Unset>(params).await {
                Err(ClientError::Method(error)) => errors.push(error),
                other => panic!("expected an error of property.unset, got {other:?}"),
            }
        }

        assert_eq!(
            errors,
            [
                UnsetError::UnknownKey {
                    key: "tset".to_owned(),
                    known: Key::ALL.to_vec()
                },
                UnsetError::UnknownProject {
                    name: "crm".to_owned()
                },
                UnsetError::UnknownRepo {
                    project: "app".to_owned(),
                    name: "api".to_owned()
                },
            ]
        );
    }

    #[tokio::test]
    async fn refuses_a_repo_without_its_project_as_invalid() {
        let dir = TempDir::new().unwrap();
        let mut client = client(&dir).await;

        let shown = client.request::<Show>(show(None, Some("web"))).await;
        let set = client
            .request::<Set>(set(None, Some("web"), "test", text("npm test")))
            .await;
        let unset = client
            .request::<Unset>(unset(None, Some("web"), "test"))
            .await;

        for error in [rpc_error(shown), rpc_error(set), rpc_error(unset)] {
            assert_eq!(
                (error.code, error.data),
                (
                    Error::INVALID_PARAMS,
                    Some(json!("a repo needs its project"))
                )
            );
        }
    }
}
