use cloneyard_api::repo::{Capped, Manifest};
use serde_json::Value as Json;
use toml::{Table, Value as Toml};

use crate::capped;
use crate::files::Files;

const MANIFESTS: usize = 8;
const DEPENDENCIES: usize = 10;
const MEMBERS: usize = 5;

/// The manifest files and the language of each.
const KINDS: [(&str, &str); 5] = [
    ("Cargo.toml", "Rust"),
    ("composer.json", "PHP"),
    ("package.json", "JavaScript"),
    ("go.mod", "Go"),
    ("pyproject.toml", "Python"),
];

/// The manifests at the top level and one directory down, top level first, each by path.
pub(crate) fn stack(files: &mut Files<'_>) -> anyhow::Result<Capped<Manifest>> {
    let mut manifests = Vec::new();
    for path in near_top(files, |name| language(name).is_some()) {
        let text = files.text(&path)?.unwrap_or_default();
        manifests.push(manifest(&path, &text));
    }
    Ok(capped(manifests, MANIFESTS))
}

/// The paths at the top level and one directory down whose file names `wanted` takes, top level first, each by path.
pub(crate) fn near_top(files: &Files<'_>, wanted: impl Fn(&str) -> bool) -> Vec<String> {
    let mut paths: Vec<String> = files
        .paths()
        .into_iter()
        .filter(|path| {
            path.matches('/').count() <= 1 && wanted(path.rsplit('/').next().unwrap_or(path))
        })
        .collect();
    paths.sort_by_key(|path| (path.contains('/'), path.clone()));
    paths
}

fn language(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    KINDS
        .iter()
        .find(|(file, _)| *file == name)
        .map(|(_, language)| *language)
}

/// The manifest at `path` from its text; one that doesn't parse gives its path and language only.
pub(crate) fn manifest(path: &str, text: &str) -> Manifest {
    let parsed = match path.rsplit('/').next().unwrap_or(path) {
        "Cargo.toml" => cargo(text),
        "composer.json" => composer(text),
        "package.json" => package(text),
        "go.mod" => Some(go(text)),
        _ => pyproject(text),
    };
    let (version, members, dependencies) = parsed.unwrap_or_default();
    Manifest {
        path: path.to_owned(),
        language: language(path).unwrap_or_default().to_owned(),
        version,
        members: capped(members, MEMBERS),
        dependencies: capped(dependencies, DEPENDENCIES),
    }
}

/// The version, the members and the dependencies of a manifest.
type Parsed = (Option<String>, Vec<String>, Vec<String>);

fn cargo(text: &str) -> Option<Parsed> {
    let table: Table = text.parse().ok()?;
    let package = table.get("package");
    let workspace = table.get("workspace");
    let shared = workspace.and_then(|workspace| workspace.get("package"));
    let field = |name: &str| {
        [package, shared]
            .into_iter()
            .flatten()
            .find_map(|table| table.get(name)?.as_str().map(str::to_owned))
    };
    let version = field("rust-version")
        .or_else(|| field("edition").map(|edition| format!("edition {edition}")));
    let members = workspace
        .and_then(|workspace| workspace.get("members")?.as_array())
        .map_or_else(Vec::new, |members| {
            strings(members.iter().map(Toml::as_str))
        });
    let mut dependencies: Vec<String> = [
        table.get("dependencies"),
        workspace.and_then(|workspace| workspace.get("dependencies")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Toml::as_table)
    .flatten()
    .filter(|(_, spec)| spec.get("path").is_none())
    .map(|(name, _)| name.clone())
    .collect();
    dependencies.sort();
    dependencies.dedup();
    Some((version, members, dependencies))
}

fn composer(text: &str) -> Option<Parsed> {
    let json: Json = serde_json::from_str(text).ok()?;
    let require = json.get("require").and_then(Json::as_object);
    let version = require
        .and_then(|require| require.get("php")?.as_str())
        .map(str::to_owned);
    let dependencies = require
        .into_iter()
        .flatten()
        .map(|(name, _)| name.clone())
        .filter(|name| name != "php" && !name.starts_with("ext-"))
        .collect();
    Some((version, Vec::new(), dependencies))
}

fn package(text: &str) -> Option<Parsed> {
    let json: Json = serde_json::from_str(text).ok()?;
    let version = json
        .get("engines")
        .and_then(|engines| engines.get("node")?.as_str())
        .map(|node| format!("node {node}"));
    let workspaces = json.get("workspaces");
    let members = workspaces
        .and_then(|workspaces| workspaces.get("packages").or(Some(workspaces)))
        .and_then(Json::as_array)
        .map_or_else(Vec::new, |members| {
            strings(members.iter().map(Json::as_str))
        });
    let dependencies = json
        .get("dependencies")
        .and_then(Json::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, spec)| {
            !spec
                .as_str()
                .is_some_and(|spec| spec.starts_with("file:") || spec.starts_with("link:"))
        })
        .map(|(name, _)| name.clone())
        .collect();
    Some((version, members, dependencies))
}

fn go(text: &str) -> Parsed {
    let mut version = None;
    let mut dependencies = Vec::new();
    let mut in_require = false;
    for line in text.lines() {
        let (code, comment) = line.split_once("//").unwrap_or((line, ""));
        let words: Vec<&str> = code.split_whitespace().collect();
        let required = match words.as_slice() {
            ["go", go] => {
                version = Some((*go).to_owned());
                None
            }
            ["require", "("] => {
                in_require = true;
                None
            }
            [")"] => {
                in_require = false;
                None
            }
            ["require", module, _] => Some(*module),
            [module, _] if in_require => Some(*module),
            _ => None,
        };
        if let Some(module) = required
            && comment.trim() != "indirect"
        {
            dependencies.push(module.to_owned());
        }
    }
    dependencies.sort();
    (version, Vec::new(), dependencies)
}

fn pyproject(text: &str) -> Option<Parsed> {
    let table: Table = text.parse().ok()?;
    let project = table.get("project");
    let poetry = table
        .get("tool")
        .and_then(|tool| tool.get("poetry")?.get("dependencies")?.as_table());
    let version = project
        .and_then(|project| project.get("requires-python")?.as_str())
        .or_else(|| poetry?.get("python")?.as_str())
        .map(str::to_owned);
    let mut dependencies: Vec<String> = project
        .and_then(|project| project.get("dependencies")?.as_array())
        .into_iter()
        .flatten()
        .filter_map(Toml::as_str)
        .map(requirement_name)
        .collect();
    dependencies.extend(
        poetry
            .into_iter()
            .flatten()
            .filter(|(name, spec)| *name != "python" && spec.get("path").is_none())
            .map(|(name, _)| name.clone()),
    );
    Some((version, Vec::new(), dependencies))
}

/// The name a PEP 508 requirement such as `requests[socks] >= 2.31; python_version < "3.13"` starts with.
fn requirement_name(requirement: &str) -> String {
    requirement
        .trim()
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn strings<'a>(values: impl Iterator<Item = Option<&'a str>>) -> Vec<String> {
    values.flatten().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use cloneyard_api::repo::{Capped, Manifest};

    use super::{manifest, stack};
    use crate::files::tests::files;

    fn list(items: &[&str], more: u64) -> Capped<String> {
        Capped {
            items: items.iter().map(|item| (*item).to_owned()).collect(),
            more,
        }
    }

    /// The version, the members and the dependencies of the manifest at `path`.
    fn parsed(path: &str, text: &str) -> (Option<String>, Capped<String>, Capped<String>) {
        let Manifest {
            version,
            members,
            dependencies,
            ..
        } = manifest(path, text);
        (version, members, dependencies)
    }

    #[test]
    fn a_cargo_workspace_names_its_members_and_dependencies_without_path_ones() {
        let text = r#"
[workspace]
members = ["crates/*"]

[workspace.package]
edition = "2024"

[workspace.dependencies]
anyhow = "1"
serde = { version = "1", features = ["derive"] }
cloneyard-api = { path = "crates/cloneyard-api" }
"#;

        assert_eq!(
            parsed("Cargo.toml", text),
            (
                Some("edition 2024".to_owned()),
                list(&["crates/*"], 0),
                list(&["anyhow", "serde"], 0)
            )
        );
    }

    #[test]
    fn a_cargo_package_gives_its_rust_version_before_its_edition_and_no_dev_dependencies() {
        let text = r#"
[package]
name = "app"
edition = "2021"
rust-version = "1.85"

[dependencies]
tokio = "1"

[dev-dependencies]
tempfile = "3"
"#;

        assert_eq!(
            parsed("app/Cargo.toml", text),
            (Some("1.85".to_owned()), list(&[], 0), list(&["tokio"], 0))
        );
    }

    #[test]
    fn composer_gives_its_php_and_leaves_out_php_and_extensions() {
        let text = r#"{
            "require": {"php": "^8.2", "ext-json": "*", "laravel/framework": "^11.0", "guzzlehttp/guzzle": "^7.8"},
            "require-dev": {"phpunit/phpunit": "^11"}
        }"#;

        assert_eq!(
            parsed("composer.json", text),
            (
                Some("^8.2".to_owned()),
                list(&[], 0),
                list(&["guzzlehttp/guzzle", "laravel/framework"], 0)
            )
        );
    }

    #[test]
    fn package_json_gives_its_node_workspaces_and_dependencies_without_local_ones() {
        let text = r#"{
            "engines": {"node": ">=20"},
            "workspaces": {"packages": ["packages/*"]},
            "dependencies": {"react": "^19", "shared": "file:../shared", "vite": "^6"},
            "devDependencies": {"typescript": "^5"}
        }"#;

        assert_eq!(
            parsed("package.json", text),
            (
                Some("node >=20".to_owned()),
                list(&["packages/*"], 0),
                list(&["react", "vite"], 0)
            )
        );
    }

    #[test]
    fn go_mod_gives_its_go_and_its_direct_requirements() {
        let text = "module example.com/app

go 1.22

require github.com/spf13/cobra v1.8.0

require (
\tgithub.com/stretchr/testify v1.9.0
\tgolang.org/x/sys v0.20.0 // indirect
)
";

        assert_eq!(
            parsed("go.mod", text),
            (
                Some("1.22".to_owned()),
                list(&[], 0),
                list(
                    &["github.com/spf13/cobra", "github.com/stretchr/testify"],
                    0
                )
            )
        );
    }

    #[test]
    fn pyproject_gives_its_python_and_the_names_of_its_requirements() {
        let text = r#"
[project]
requires-python = ">=3.11"
dependencies = ["requests[socks] >= 2.31; python_version < '3.13'", "fastapi"]

[project.optional-dependencies]
dev = ["pytest"]
"#;

        assert_eq!(
            parsed("pyproject.toml", text),
            (
                Some(">=3.11".to_owned()),
                list(&[], 0),
                list(&["requests", "fastapi"], 0)
            )
        );
    }

    #[test]
    fn a_poetry_project_gives_its_python_and_dependencies_without_path_ones() {
        let text = r#"
[tool.poetry.dependencies]
python = "^3.12"
django = "^5"
local = { path = "../local" }
"#;

        assert_eq!(
            parsed("pyproject.toml", text),
            (Some("^3.12".to_owned()), list(&[], 0), list(&["django"], 0))
        );
    }

    #[test]
    fn a_manifest_that_does_not_parse_gives_its_path_and_language_only() {
        let broken = manifest("composer.json", "{ not json");

        assert_eq!(
            broken,
            Manifest {
                path: "composer.json".to_owned(),
                language: "PHP".to_owned(),
                version: None,
                members: list(&[], 0),
                dependencies: list(&[], 0),
            }
        );
    }

    #[test]
    fn caps_the_dependencies_and_says_how_many_more() {
        let text: String = std::iter::once("[dependencies]".to_owned())
            .chain((0..13).map(|n| format!("dep-{n:02} = \"1\"")))
            .collect::<Vec<_>>()
            .join("\n");

        let dependencies = manifest("Cargo.toml", &text).dependencies;

        assert_eq!((dependencies.items.len(), dependencies.more), (10, 3));
    }

    #[test]
    fn finds_the_manifests_at_the_top_level_and_one_directory_down_top_level_first() {
        let mut files = files(&[
            ("web/package.json", "{}"),
            ("Cargo.toml", "[package]\nedition = \"2024\"\n"),
            ("api/composer.json", "{}"),
            ("crates/app/Cargo.toml", ""),
            ("go.mod", "module app\n"),
        ]);

        let paths: Vec<String> = stack(&mut files)
            .unwrap()
            .items
            .into_iter()
            .map(|manifest| manifest.path)
            .collect();

        assert_eq!(
            paths,
            [
                "Cargo.toml",
                "go.mod",
                "api/composer.json",
                "web/package.json"
            ]
        );
    }
}
