use cloneyard_api::repo::{Capped, CommandKind, RepoCommand};
use serde_json::Value as Json;

use crate::capped;
use crate::files::Files;
use crate::stack::near_top;

const COMMANDS: usize = 12;

/// The names of scripts, recipes and targets that count as each kind of command.
const NAMES: [(CommandKind, &[&str]); 4] = [
    (
        CommandKind::Install,
        &["install", "setup", "bootstrap", "deps"],
    ),
    (CommandKind::Test, &["test", "tests"]),
    (
        CommandKind::Lint,
        &[
            "lint",
            "fmt",
            "format",
            "clippy",
            "stan",
            "phpstan",
            "analyse",
            "analyze",
            "typecheck",
            "cs",
            "pint",
            "style",
        ],
    ),
    (CommandKind::Build, &["build", "compile", "dist"]),
];

const FILES: [&str; 8] = [
    "Cargo.toml",
    "go.mod",
    "composer.json",
    "package.json",
    "pyproject.toml",
    "justfile",
    "Justfile",
    "Makefile",
];

/// The commands of the manifests, `justfile`s and `Makefile`s at the top level and one directory down, top level first.
pub(crate) fn commands(files: &mut Files<'_>) -> anyhow::Result<Capped<RepoCommand>> {
    let mut commands = Vec::new();
    for path in near_top(files, |name| FILES.contains(&name)) {
        let (dir, name) = path
            .rsplit_once('/')
            .map_or(("", path.as_str()), |(dir, name)| (dir, name));
        let beside = |file: &str| {
            if dir.is_empty() {
                file.to_owned()
            } else {
                format!("{dir}/{file}")
            }
        };
        let found: Vec<Found> = match name {
            "Cargo.toml" => tool("cargo build", "cargo test", "cargo clippy"),
            "go.mod" => tool("go build ./...", "go test ./...", "go vet ./..."),
            "pyproject.toml" => {
                let install = if files.has(&beside("uv.lock")) {
                    "uv sync"
                } else if files.has(&beside("poetry.lock")) {
                    "poetry install"
                } else {
                    "pip install -e ."
                };
                vec![(CommandKind::Install, install.to_owned(), None)]
            }
            "composer.json" => {
                let text = files.text(&path)?.unwrap_or_default();
                let mut found = vec![(CommandKind::Install, "composer install".to_owned(), None)];
                found.extend(scripts(&text, "composer run"));
                found
            }
            "package.json" => {
                let manager = ["pnpm-lock.yaml", "yarn.lock", "bun.lock", "bun.lockb"]
                    .into_iter()
                    .find(|lock| files.has(&beside(lock)))
                    .map_or("npm", |lock| lock.split(['-', '.']).next().unwrap_or("npm"));
                let text = files.text(&path)?.unwrap_or_default();
                let mut found = vec![(CommandKind::Install, format!("{manager} install"), None)];
                found.extend(scripts(&text, &format!("{manager} run")));
                found
            }
            "Makefile" => recipes(&files.text(&path)?.unwrap_or_default(), "make", true),
            _ => recipes(&files.text(&path)?.unwrap_or_default(), "just", false),
        };
        commands.extend(
            found
                .into_iter()
                .map(|(kind, command, script)| RepoCommand {
                    kind,
                    command,
                    source: path.clone(),
                    script,
                }),
        );
    }
    Ok(capped(commands, COMMANDS))
}

/// A command's kind, the command and the script of the repo's own it runs, if any.
type Found = (CommandKind, String, Option<String>);

fn tool(build: &str, test: &str, lint: &str) -> Vec<Found> {
    vec![
        (CommandKind::Build, build.to_owned(), None),
        (CommandKind::Test, test.to_owned(), None),
        (CommandKind::Lint, lint.to_owned(), None),
    ]
}

/// The kind of command a script, recipe or target of this name is, if it is one.
fn kind(name: &str) -> Option<CommandKind> {
    NAMES
        .iter()
        .find(|(_, names)| names.contains(&name))
        .map(|(kind, _)| *kind)
}

/// The `scripts` of a `composer.json` or `package.json` whose names say their kind, by kind.
fn scripts(text: &str, run: &str) -> Vec<Found> {
    let Ok(json) = serde_json::from_str::<Json>(text) else {
        return Vec::new();
    };
    by_kind(
        json.get("scripts")
            .and_then(Json::as_object)
            .into_iter()
            .flatten()
            .map(|(name, _)| name.as_str()),
        run,
    )
}

/// The recipes of a `justfile` or the targets of a `Makefile` whose names say their kind, by kind; nothing is run to find them.
pub(crate) fn recipes(text: &str, run: &str, targets: bool) -> Vec<Found> {
    let mut names = Vec::new();
    for line in text.lines() {
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        let Some((head, rest)) = line.split_once(':') else {
            continue;
        };
        if rest.starts_with('=') {
            continue;
        }
        let mut words = head.split_whitespace();
        // A recipe's other words are its parameters.
        let line_names: Vec<&str> = if targets {
            words.collect()
        } else {
            words.next().into_iter().collect()
        };
        names.extend(
            line_names
                .into_iter()
                .map(|name| {
                    if targets {
                        name
                    } else {
                        name.trim_start_matches('@')
                    }
                })
                .filter(|name| {
                    !name.starts_with('.')
                        && name.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
                        })
                }),
        );
    }
    by_kind(names.into_iter(), run)
}

fn by_kind<'a>(names: impl Iterator<Item = &'a str>, run: &str) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    for name in names {
        if let Some(kind) = kind(name) {
            let command = format!("{run} {name}");
            if !found.iter().any(|(_, known, _)| *known == command) {
                found.push((kind, command, Some(name.to_owned())));
            }
        }
    }
    found.sort_by_key(|(kind, _, _)| *kind);
    found
}

#[cfg(test)]
mod tests {
    use cloneyard_api::repo::CommandKind::{self, Build, Install, Lint, Test};

    use super::{commands, recipes};
    use crate::files::tests::files;

    fn found(listed: &[(&str, &str)]) -> Vec<(CommandKind, String, String)> {
        commands(&mut files(listed))
            .unwrap()
            .items
            .into_iter()
            .map(|command| (command.kind, command.command, command.source))
            .collect()
    }

    fn command(kind: CommandKind, command: &str, source: &str) -> (CommandKind, String, String) {
        (kind, command.to_owned(), source.to_owned())
    }

    #[test]
    fn a_cargo_or_go_manifest_gives_the_commands_of_its_tool() {
        assert_eq!(
            found(&[("Cargo.toml", ""), ("tools/go.mod", "module tools\n")]),
            [
                command(Build, "cargo build", "Cargo.toml"),
                command(Test, "cargo test", "Cargo.toml"),
                command(Lint, "cargo clippy", "Cargo.toml"),
                command(Build, "go build ./...", "tools/go.mod"),
                command(Test, "go test ./...", "tools/go.mod"),
                command(Lint, "go vet ./...", "tools/go.mod"),
            ]
        );
    }

    #[test]
    fn package_json_installs_with_the_manager_of_its_lock_and_runs_its_named_scripts() {
        let package = r#"{"scripts": {"build": "vite build", "dev": "vite", "lint": "eslint .", "test": "vitest"}}"#;

        assert_eq!(
            found(&[
                ("web/package.json", package),
                ("web/pnpm-lock.yaml", ""),
                ("package.json", "{}"),
            ]),
            [
                command(Install, "npm install", "package.json"),
                command(Install, "pnpm install", "web/package.json"),
                command(Test, "pnpm run test", "web/package.json"),
                command(Lint, "pnpm run lint", "web/package.json"),
                command(Build, "pnpm run build", "web/package.json"),
            ]
        );
    }

    #[test]
    fn composer_installs_and_runs_its_named_scripts() {
        let composer = r#"{"scripts": {"phpstan": "phpstan analyse", "post-install-cmd": "x", "test": "pest"}}"#;

        assert_eq!(
            found(&[("composer.json", composer)]),
            [
                command(Install, "composer install", "composer.json"),
                command(Test, "composer run test", "composer.json"),
                command(Lint, "composer run phpstan", "composer.json"),
            ]
        );
    }

    #[test]
    fn a_command_names_the_script_it_runs_and_a_command_of_the_tool_none() {
        let listed = [
            ("Cargo.toml", ""),
            ("composer.json", r#"{"scripts": {"test": "pest"}}"#),
            ("package.json", r#"{"scripts": {"lint": "eslint ."}}"#),
            ("justfile", "fmt:\n    cargo fmt\n"),
            ("Makefile", "build:\n"),
        ];

        let scripts: Vec<(String, Option<String>)> = commands(&mut files(&listed))
            .unwrap()
            .items
            .into_iter()
            .map(|command| (command.command, command.script))
            .collect();

        let script = |name: &str| Some(name.to_owned());
        assert_eq!(
            scripts,
            [
                ("cargo build".to_owned(), None),
                ("cargo test".to_owned(), None),
                ("cargo clippy".to_owned(), None),
                ("make build".to_owned(), script("build")),
                ("composer install".to_owned(), None),
                ("composer run test".to_owned(), script("test")),
                ("just fmt".to_owned(), script("fmt")),
                ("npm install".to_owned(), None),
                ("npm run lint".to_owned(), script("lint")),
            ]
        );
    }

    #[test]
    fn pyproject_installs_with_the_tool_of_its_lock() {
        assert_eq!(
            found(&[
                ("pyproject.toml", ""),
                ("api/pyproject.toml", ""),
                ("api/uv.lock", ""),
                ("worker/pyproject.toml", ""),
                ("worker/poetry.lock", ""),
            ]),
            [
                command(Install, "pip install -e .", "pyproject.toml"),
                command(Install, "uv sync", "api/pyproject.toml"),
                command(Install, "poetry install", "worker/pyproject.toml"),
            ]
        );
    }

    #[test]
    fn makefile_targets_leave_out_variables_patterns_and_special_targets() {
        let makefile = "\
CC := gcc
VERSION ::= 1
.PHONY: test lint
%.o: %.c
\t$(CC) -c $<
test lint: deps
\t./run-tests
build:
deps:
dev:
";

        assert_eq!(
            recipes(makefile, "make", true),
            [
                (Install, "make deps".to_owned(), Some("deps".to_owned())),
                (Test, "make test".to_owned(), Some("test".to_owned())),
                (Lint, "make lint".to_owned(), Some("lint".to_owned())),
                (Build, "make build".to_owned(), Some("build".to_owned())),
            ]
        );
    }

    #[test]
    fn justfile_recipes_drop_their_parameters_and_quiet_sign() {
        let justfile = "\
set shell := [\"bash\", \"-c\"]
alias t := test

# Runs the tests
test filter='':
    cargo test {{filter}}

@fmt:
    cargo fmt

[private]
release:
";

        assert_eq!(
            found(&[("justfile", justfile)]),
            [
                command(Test, "just test", "justfile"),
                command(Lint, "just fmt", "justfile"),
            ]
        );
    }

    #[test]
    fn scripts_of_a_file_that_does_not_parse_are_none() {
        assert_eq!(
            found(&[("composer.json", "{ not json")]),
            [command(Install, "composer install", "composer.json")]
        );
    }

    #[test]
    fn caps_the_commands_and_says_how_many_more() {
        let makefile: String = ["test", "lint", "fmt", "build", "deps", "setup"]
            .map(|name| format!("{name}:\n"))
            .concat();
        let mut files = files(&[
            ("Cargo.toml", ""),
            ("go.mod", ""),
            ("Makefile", &makefile),
            ("app/Makefile", &makefile),
        ]);

        let capped = commands(&mut files).unwrap();

        assert_eq!((capped.items.len(), capped.more), (12, 6));
    }
}
