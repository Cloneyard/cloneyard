use anyhow::Context as _;
use cloneyard_api::layer::LayerKind;
use cloneyard_api::property::{
    Key, Properties, Property, Set, SetParams, Show, ShowParams, Source, Unset, UnsetParams, Value,
};

use crate::connection;
use crate::output::{self, table};

/// Prints every property with its value and the layer it comes from, or `-` for one that no layer sets.
pub(crate) fn show(project: Option<String>, repo: Option<String>) -> anyhow::Result<()> {
    let params = ShowParams { project, repo };
    let properties =
        connection::with_client(async |client| Ok(client.request::<Show>(params).await?))?;
    for line in lines(&properties) {
        output::line(line)?;
    }
    Ok(())
}

/// Sets a property and prints what the layers resolve it to: every value for a list key, and for any other key one value as a text and several as a list, which the daemon refuses.
pub(crate) fn set(
    key: &str,
    values: Vec<String>,
    project: Option<String>,
    repo: Option<String>,
) -> anyhow::Result<()> {
    let list = key.parse::<Key>().is_ok_and(Key::is_list);
    let value = match <[String; 1]>::try_from(values) {
        Ok([value]) if !list => Value::Text(value),
        Ok(values) => Value::List(values.into()),
        Err(values) => Value::List(values),
    };
    let params = SetParams {
        project,
        repo,
        key: key.to_owned(),
        value,
    };
    let properties =
        connection::with_client(async |client| Ok(client.request::<Set>(params).await?))?;
    output::line(line(of(&properties, key)?))?;
    Ok(())
}

/// Removes a property from a layer and prints what the layers resolve it to now.
pub(crate) fn unset(
    key: &str,
    project: Option<String>,
    repo: Option<String>,
) -> anyhow::Result<()> {
    let params = UnsetParams {
        project,
        repo,
        key: key.to_owned(),
    };
    let properties =
        connection::with_client(async |client| Ok(client.request::<Unset>(params).await?))?;
    output::line(line(of(&properties, key)?))?;
    Ok(())
}

/// A line for each property: its key, its value and its layer, or its key and `-`.
fn lines(properties: &Properties) -> Vec<String> {
    let rows: Vec<Vec<String>> = properties
        .properties
        .iter()
        .map(|property| match (&property.value, &property.source) {
            (Some(value), Some(source)) => {
                vec![property.key.to_string(), shown(value), layer(source)]
            }
            _ => vec![property.key.to_string(), "-".to_owned()],
        })
        .collect();
    table(&rows, 0..0)
}

/// The property `key` in `properties`.
pub(crate) fn of<'a>(properties: &'a Properties, key: &str) -> anyhow::Result<&'a Property> {
    properties
        .properties
        .iter()
        .find(|property| property.key.as_str() == key)
        .with_context(|| format!("the daemon gave no property {key}"))
}

/// The property as `test = cargo test (repo web)`, or as `test is not set`.
pub(crate) fn line(property: &Property) -> String {
    match (&property.value, &property.source) {
        (Some(value), Some(source)) => {
            format!("{} = {} ({})", property.key, shown(value), layer(source))
        }
        _ => format!("{} is not set", property.key),
    }
}

/// A text as it is, a list with its items apart.
fn shown(value: &Value) -> String {
    value.texts().join(", ")
}

/// The layer as `profile`, `project app` or `repo web`.
fn layer(source: &Source) -> String {
    let name = source.name.as_deref().unwrap_or_default();
    match source.kind {
        LayerKind::Profile => "profile".to_owned(),
        LayerKind::Project => format!("project {name}"),
        LayerKind::Repo => format!("repo {name}"),
    }
}

#[cfg(test)]
mod tests {
    use cloneyard_api::layer::LayerKind;
    use cloneyard_api::property::{Key, Properties, Property, Source, Value};

    use super::{line, lines};

    #[test]
    fn a_line_names_the_value_and_its_layer_or_says_the_key_is_not_set() {
        let lines = [
            Property {
                key: Key::Test,
                value: Some(Value::Text("cargo test".to_owned())),
                source: Some(Source {
                    kind: LayerKind::Repo,
                    name: Some("web".to_owned()),
                }),
            },
            Property {
                key: Key::AllowedAccounts,
                value: Some(Value::List(vec!["personal".to_owned(), "work".to_owned()])),
                source: Some(Source {
                    kind: LayerKind::Project,
                    name: Some("app".to_owned()),
                }),
            },
            Property {
                key: Key::Account,
                value: Some(Value::Text("personal".to_owned())),
                source: Some(Source {
                    kind: LayerKind::Profile,
                    name: None,
                }),
            },
            Property {
                key: Key::Lint,
                value: None,
                source: None,
            },
        ]
        .map(|property| line(&property));

        assert_eq!(
            lines,
            [
                "test = cargo test (repo web)",
                "allowed-accounts = personal, work (project app)",
                "account = personal (profile)",
                "lint is not set",
            ]
        );
    }

    #[test]
    fn lines_align_the_keys_values_and_layers_and_show_a_key_no_layer_sets_as_a_dash() {
        let set = |key: Key, value: Value, kind: LayerKind, name: Option<&str>| Property {
            key,
            value: Some(value),
            source: Some(Source {
                kind,
                name: name.map(str::to_owned),
            }),
        };
        let unset = |key: Key| Property {
            key,
            value: None,
            source: None,
        };
        let properties = Properties {
            properties: vec![
                set(
                    Key::Install,
                    Value::Text("npm ci".to_owned()),
                    LayerKind::Project,
                    Some("app"),
                ),
                set(
                    Key::Test,
                    Value::Text("cargo test".to_owned()),
                    LayerKind::Repo,
                    Some("web"),
                ),
                unset(Key::Lint),
                unset(Key::Build),
                set(
                    Key::Branch,
                    Value::Text("main".to_owned()),
                    LayerKind::Project,
                    Some("app"),
                ),
                set(
                    Key::Account,
                    Value::Text("personal".to_owned()),
                    LayerKind::Profile,
                    None,
                ),
                set(
                    Key::AllowedAccounts,
                    Value::List(vec!["personal".to_owned(), "work".to_owned()]),
                    LayerKind::Project,
                    Some("app"),
                ),
            ],
        };

        assert_eq!(
            lines(&properties),
            [
                "install           npm ci          project app",
                "test              cargo test      repo web",
                "lint              -",
                "build             -",
                "branch            main            project app",
                "account           personal        profile",
                "allowed-accounts  personal, work  project app",
            ]
        );
    }
}
