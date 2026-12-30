use std::path::Path;

use anyhow::Context as _;
use cloneyard_api::property::{
    Candidate, Key, Property, Proposal, Proposals, ProposeError, ProposeParams,
};
use cloneyard_api::repo::{CommandKind, RepoCommand};
use cloneyard_store::UnknownLayer;

use crate::node::Node;
use crate::{git, property};

/// The keys a scan has values for, with the kind of command each takes.
const PROPOSED: [(Key, Option<CommandKind>); 5] = [
    (Key::Install, Some(CommandKind::Install)),
    (Key::Test, Some(CommandKind::Test)),
    (Key::Lint, Some(CommandKind::Lint)),
    (Key::Build, Some(CommandKind::Build)),
    (Key::Branch, None),
];

/// Proposes the properties of a repo on this node that no layer sets, from its last scan and its branches.
pub(crate) async fn propose(
    node: &Node,
    params: ProposeParams,
) -> anyhow::Result<Result<Proposals, ProposeError>> {
    let ProposeParams { project, repo } = params;
    let stored = match node
        .store
        .properties(Some(project.clone()), Some(repo.clone()))
        .await?
    {
        Ok(stored) => stored,
        Err(UnknownLayer::Project { name }) => {
            return Ok(Err(ProposeError::UnknownProject { name }));
        }
        Err(UnknownLayer::Repo { project, name }) => {
            return Ok(Err(ProposeError::UnknownRepo { project, name }));
        }
    };
    let found = node
        .store
        .projects(node.id)
        .await?
        .into_iter()
        .find(|found| found.name == project)
        .and_then(|found| found.repos.into_iter().find(|found| found.name == repo));
    // A repo of the project without a path on this node.
    let Some(found) = found else {
        return Ok(Err(ProposeError::UnknownRepo {
            project,
            name: repo,
        }));
    };
    let Some(scan) = node.store.last_scan(&found).await? else {
        return Ok(Err(ProposeError::NotScanned { project, repo }));
    };
    let branches = Branches::of(Path::new(&found.path)).await?;
    Ok(Ok(Proposals {
        proposals: proposals(&scan.commands.items, &branches, &property::resolve(stored)),
    }))
}

/// The branches of a repo that its clones could start from.
#[derive(Debug, Default, PartialEq, Eq)]
struct Branches {
    /// The branch `origin/HEAD` points to: its local name when the repo has that branch, such as `main`, or else its remote-tracking one, such as `origin/main`.
    default: Option<String>,
    /// The branch `HEAD` is on, or `None` when it is detached or has no commit.
    head: Option<String>,
}

impl Branches {
    async fn of(repo: &Path) -> anyhow::Result<Self> {
        let tracking = ask(
            repo,
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        )
        .await?;
        let mut default = tracking.clone();
        if let Some(local) = tracking
            .as_deref()
            .and_then(|tracking| tracking.strip_prefix("origin/"))
        {
            let branch = format!("refs/heads/{local}");
            let args = [
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &branch,
            ];
            if ask(repo, &args).await?.is_some() {
                default = Some(local.to_owned());
            }
        }
        let mut head = ask(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await?;
        // A branch without a commit yet gives a clone nothing to start from.
        if ask(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .await?
            .is_none()
        {
            head = None;
        }
        Ok(Self { default, head })
    }
}

/// What git prints about a branch of `repo`, or `None` when there is no such branch.
async fn ask(repo: &Path, args: &[&str]) -> anyhow::Result<Option<String>> {
    let printed = git::find(repo, args, 1)
        .await
        .with_context(|| format!("cannot read the branches of {}", repo.display()))?;
    Ok(printed.map(|printed| String::from_utf8_lossy(&printed).into_owned()))
}

/// A proposal for each key of `PROPOSED` that `properties` has no value for and that `commands` or `branches` give one.
fn proposals(
    commands: &[RepoCommand],
    branches: &Branches,
    properties: &[Property],
) -> Vec<Proposal> {
    PROPOSED
        .into_iter()
        .filter(|(key, _)| {
            !properties
                .iter()
                .any(|property| property.key == *key && property.value.is_some())
        })
        .filter_map(|(key, kind)| match kind {
            Some(kind) => command(key, kind, commands),
            None => branch(branches),
        })
        .collect()
}

/// The proposal for the commands of `kind`: those of a task runner, then the scripts of a manifest, then the commands of a manifest's tool, each with a script named after `key` first.
fn command(key: Key, kind: CommandKind, commands: &[RepoCommand]) -> Option<Proposal> {
    let mut found: Vec<&RepoCommand> = commands
        .iter()
        .filter(|command| command.kind == kind)
        .collect();
    found.sort_by_key(|command| {
        let named = command.script.as_deref() == Some(key.as_str());
        (rank(command), !named)
    });
    let scripted = found
        .first()
        .is_some_and(|command| command.script.is_some());
    let mut candidates: Vec<Candidate> = Vec::new();
    for command in found {
        let value = in_dir(command);
        if candidates.iter().any(|candidate| candidate.value == value) {
            continue;
        }
        candidates.push(Candidate {
            value,
            source: command.source.clone(),
        });
    }
    let value = if key == Key::Install && !scripted && candidates.len() > 1 {
        let joined: Vec<String> = candidates
            .iter()
            .map(|candidate| {
                if candidate.value.starts_with("cd ") {
                    format!("({})", candidate.value)
                } else {
                    candidate.value.clone()
                }
            })
            .collect();
        joined.join(" && ")
    } else {
        candidates.first()?.value.clone()
    };
    Some(Proposal {
        key,
        value,
        candidates,
    })
}

/// 0 for a recipe or target of a task runner, 1 for a script of a manifest, 2 for a command of a manifest's tool.
fn rank(command: &RepoCommand) -> u8 {
    let file = command
        .source
        .rsplit_once('/')
        .map_or(command.source.as_str(), |(_, file)| file);
    match (&command.script, file) {
        (Some(_), "justfile" | "Justfile" | "Makefile") => 0,
        (Some(_), _) => 1,
        (None, _) => 2,
    }
}

/// The command as it runs from the top level: in the directory of its file when that is not the top level.
fn in_dir(command: &RepoCommand) -> String {
    match command.source.rsplit_once('/') {
        Some((dir, _)) => format!("cd {dir} && {}", command.command),
        None => command.command.clone(),
    }
}

fn branch(branches: &Branches) -> Option<Proposal> {
    let mut candidates = Vec::new();
    if let Some(default) = &branches.default {
        candidates.push(Candidate {
            value: default.clone(),
            source: "origin/HEAD".to_owned(),
        });
    }
    if let Some(head) = &branches.head
        && branches.default.as_ref() != Some(head)
    {
        candidates.push(Candidate {
            value: head.clone(),
            source: "HEAD".to_owned(),
        });
    }
    Some(Proposal {
        key: Key::Branch,
        value: candidates.first()?.value.clone(),
        candidates,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use cloneyard_api::layer::LayerKind;
    use cloneyard_api::project;
    use cloneyard_api::property::{
        self, Candidate, Key, Property, Proposal, ProposeError, ProposeParams, Source, Value,
    };
    use cloneyard_api::repo::{CommandKind, RepoCommand, Scan, ScanParams};
    use cloneyard_rpc::ClientError;
    use tempfile::TempDir;

    use super::{Branches, proposals};
    use crate::repo::tests::{break_config, commit};
    use crate::router::tests::{TestClient, connect, open_node};

    use CommandKind::{Build, Install, Lint, Test};

    fn command(
        kind: CommandKind,
        command: &str,
        source: &str,
        script: Option<&str>,
    ) -> RepoCommand {
        RepoCommand {
            kind,
            command: command.to_owned(),
            source: source.to_owned(),
            script: script.map(str::to_owned),
        }
    }

    fn candidate(value: &str, source: &str) -> Candidate {
        Candidate {
            value: value.to_owned(),
            source: source.to_owned(),
        }
    }

    fn proposal(key: Key, value: &str, candidates: &[(&str, &str)]) -> Proposal {
        Proposal {
            key,
            value: value.to_owned(),
            candidates: candidates
                .iter()
                .map(|(value, source)| candidate(value, source))
                .collect(),
        }
    }

    fn none_set() -> Vec<Property> {
        Key::ALL
            .into_iter()
            .map(|key| Property {
                key,
                value: None,
                source: None,
            })
            .collect()
    }

    fn of(commands: &[RepoCommand]) -> Vec<Proposal> {
        proposals(commands, &Branches::default(), &none_set())
    }

    #[test]
    fn a_task_runner_comes_before_the_tools_and_a_script_named_after_the_key_first() {
        // fkrzski.dev, in the order of its scan.
        let commands = [
            command(Install, "make install", "Makefile", Some("install")),
            command(Test, "make test", "Makefile", Some("test")),
            command(Lint, "make format", "Makefile", Some("format")),
            command(Lint, "make lint", "Makefile", Some("lint")),
            command(Build, "make build", "Makefile", Some("build")),
            command(Install, "npm install", "package.json", None),
            command(Build, "npm run build", "package.json", Some("build")),
        ];

        assert_eq!(
            of(&commands),
            [
                proposal(
                    Key::Install,
                    "make install",
                    &[
                        ("make install", "Makefile"),
                        ("npm install", "package.json")
                    ]
                ),
                proposal(Key::Test, "make test", &[("make test", "Makefile")]),
                proposal(
                    Key::Lint,
                    "make lint",
                    &[("make lint", "Makefile"), ("make format", "Makefile")]
                ),
                proposal(
                    Key::Build,
                    "make build",
                    &[
                        ("make build", "Makefile"),
                        ("npm run build", "package.json")
                    ]
                ),
            ]
        );
    }

    #[test]
    fn a_script_of_a_manifest_comes_before_the_command_of_its_tool() {
        // fleet-manager and robots-txt.
        let commands = [
            command(Install, "composer install", "composer.json", None),
            command(
                Install,
                "composer run setup",
                "composer.json",
                Some("setup"),
            ),
            command(
                Lint,
                "composer run analyse",
                "composer.json",
                Some("analyse"),
            ),
            command(Lint, "composer run lint", "composer.json", Some("lint")),
        ];

        assert_eq!(
            of(&commands),
            [
                proposal(
                    Key::Install,
                    "composer run setup",
                    &[
                        ("composer run setup", "composer.json"),
                        ("composer install", "composer.json")
                    ]
                ),
                proposal(
                    Key::Lint,
                    "composer run lint",
                    &[
                        ("composer run lint", "composer.json"),
                        ("composer run analyse", "composer.json")
                    ]
                ),
            ]
        );
    }

    #[test]
    fn the_installs_of_several_manifests_without_a_script_are_joined() {
        // Dead-by-Stats-v3, and cloneyard, which installs nothing.
        let laravel = [
            command(Install, "composer install", "composer.json", None),
            command(Test, "composer run test", "composer.json", Some("test")),
            command(Install, "npm install", "package.json", None),
        ];
        let rust = [
            command(Build, "cargo build", "Cargo.toml", None),
            command(Test, "cargo test", "Cargo.toml", None),
            command(Lint, "cargo clippy", "Cargo.toml", None),
        ];

        assert_eq!(
            of(&laravel),
            [
                proposal(
                    Key::Install,
                    "composer install && npm install",
                    &[
                        ("composer install", "composer.json"),
                        ("npm install", "package.json")
                    ]
                ),
                proposal(
                    Key::Test,
                    "composer run test",
                    &[("composer run test", "composer.json")]
                ),
            ]
        );
        assert_eq!(
            of(&rust),
            [
                proposal(Key::Test, "cargo test", &[("cargo test", "Cargo.toml")]),
                proposal(Key::Lint, "cargo clippy", &[("cargo clippy", "Cargo.toml")]),
                proposal(Key::Build, "cargo build", &[("cargo build", "Cargo.toml")]),
            ]
        );
    }

    #[test]
    fn a_command_of_a_subdirectory_runs_there_and_repeats_are_dropped() {
        let commands = [
            command(Install, "composer install", "composer.json", None),
            command(Install, "npm install", "web/package.json", None),
            command(Test, "npm run test", "web/package.json", Some("test")),
            command(Test, "npm run test", "web/package.json", Some("test")),
        ];

        assert_eq!(
            of(&commands),
            [
                proposal(
                    Key::Install,
                    "composer install && (cd web && npm install)",
                    &[
                        ("composer install", "composer.json"),
                        ("cd web && npm install", "web/package.json")
                    ]
                ),
                proposal(
                    Key::Test,
                    "cd web && npm run test",
                    &[("cd web && npm run test", "web/package.json")]
                ),
            ]
        );
    }

    #[test]
    fn a_key_that_a_layer_sets_is_not_proposed() {
        let commands = [
            command(Install, "npm install", "package.json", None),
            command(Test, "npm run test", "package.json", Some("test")),
        ];
        let branches = Branches {
            default: Some("main".to_owned()),
            head: Some("main".to_owned()),
        };
        let mut properties = none_set();
        for (key, kind) in [
            (Key::Install, LayerKind::Profile),
            (Key::Branch, LayerKind::Project),
        ] {
            let property = properties
                .iter_mut()
                .find(|property| property.key == key)
                .unwrap();
            property.value = Some(Value::Text("x".to_owned()));
            property.source = Some(Source { kind, name: None });
        }

        assert_eq!(
            proposals(&commands, &branches, &properties),
            [proposal(
                Key::Test,
                "npm run test",
                &[("npm run test", "package.json")]
            )]
        );
    }

    #[test]
    fn the_branch_is_the_remotes_default_then_the_one_head_is_on() {
        let branch = |default: Option<&str>, head: Option<&str>| {
            let branches = Branches {
                default: default.map(str::to_owned),
                head: head.map(str::to_owned),
            };
            proposals(&[], &branches, &none_set())
        };

        assert_eq!(
            branch(Some("main"), Some("main")),
            [proposal(Key::Branch, "main", &[("main", "origin/HEAD")])]
        );
        assert_eq!(
            branch(Some("origin/main"), Some("feat/x")),
            [proposal(
                Key::Branch,
                "origin/main",
                &[("origin/main", "origin/HEAD"), ("feat/x", "HEAD")]
            )]
        );
        assert_eq!(
            branch(None, Some("master")),
            [proposal(Key::Branch, "master", &[("master", "HEAD")])]
        );
        assert_eq!(branch(None, None), []);
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// A repo on `main` with one commit of `files`, which `origin` in the tests is.
    fn origin(path: &Path, files: &[(&str, &str)]) {
        std::fs::create_dir_all(path).unwrap();
        git(path, &["init", "--quiet", "--initial-branch=main"]);
        commit(path, files);
    }

    fn clone_of(origin: &Path, path: &Path) {
        let url = format!("file://{}", origin.display());
        git(
            origin.parent().unwrap(),
            &["clone", "--quiet", &url, path.to_str().unwrap()],
        );
    }

    #[tokio::test]
    async fn the_branches_name_the_local_default_or_else_the_remote_tracking_one_and_need_a_commit()
    {
        let dir = TempDir::new().unwrap();
        origin(&dir.path().join("origin"), &[]);
        let fresh = dir.path().join("fresh");
        clone_of(&dir.path().join("origin"), &fresh);
        let moved = dir.path().join("moved");
        clone_of(&dir.path().join("origin"), &moved);
        git(&moved, &["switch", "--quiet", "--create", "feat/x"]);
        git(&moved, &["branch", "--quiet", "--delete", "main"]);
        let detached = dir.path().join("detached");
        origin(&detached, &[]);
        git(&detached, &["switch", "--quiet", "--detach"]);
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        git(&empty, &["init", "--quiet", "--initial-branch=main"]);

        let mut found = Vec::new();
        for repo in [&fresh, &moved, &detached, &empty] {
            found.push(Branches::of(repo).await.unwrap());
        }

        let named = |default: Option<&str>, head: Option<&str>| Branches {
            default: default.map(str::to_owned),
            head: head.map(str::to_owned),
        };
        assert_eq!(
            found,
            [
                named(Some("main"), Some("main")),
                named(Some("origin/main"), Some("feat/x")),
                named(None, None),
                named(None, None),
            ]
        );
    }

    #[tokio::test]
    async fn a_failure_to_read_the_branches_names_the_repo() {
        let dir = TempDir::new().unwrap();
        let app = dir.path().join("app");
        origin(&app, &[]);
        break_config(&app);

        let error = Branches::of(&app).await.unwrap_err();

        let message = format!("{error:#}");
        let start = format!("cannot read the branches of {}: fatal: ", app.display());
        assert!(
            message.starts_with(&start) && message.contains(".git/config"),
            "{message}"
        );
    }

    fn params(project: &str, repo: &str) -> ProposeParams {
        ProposeParams {
            project: project.to_owned(),
            repo: repo.to_owned(),
        }
    }

    async fn error_of(client: &mut TestClient, params: ProposeParams) -> ProposeError {
        match client.request::<property::Propose>(params).await {
            Err(ClientError::Method(error)) => error,
            other => panic!("expected an error of property.propose, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn proposes_from_the_last_scan_what_no_layer_sets() {
        let dir = TempDir::new().unwrap();
        let backend = dir.path().join("backend");
        origin(
            &dir.path().join("origin"),
            &[
                ("composer.json", r#"{"scripts": {"test": "pest"}}"#),
                ("package.json", "{}"),
            ],
        );
        clone_of(&dir.path().join("origin"), &backend);
        let mut client = connect(open_node(&dir).await);
        client
            .request::<project::Add>(project::AddParams {
                path: Some(backend.to_str().unwrap().to_owned()),
                name: Some("crm".to_owned()),
            })
            .await
            .unwrap();
        let unscanned = error_of(&mut client, params("crm", "backend")).await;
        client
            .request::<Scan>(ScanParams {
                path: backend.to_str().unwrap().to_owned(),
            })
            .await
            .unwrap();

        let proposed = client
            .request::<property::Propose>(params("crm", "backend"))
            .await
            .unwrap()
            .proposals;
        client
            .request::<property::Set>(property::SetParams {
                project: Some("crm".to_owned()),
                repo: None,
                key: "test".to_owned(),
                value: Value::Text("composer test".to_owned()),
            })
            .await
            .unwrap();
        let after_set = client
            .request::<property::Propose>(params("crm", "backend"))
            .await
            .unwrap()
            .proposals;

        assert_eq!(
            unscanned,
            ProposeError::NotScanned {
                project: "crm".to_owned(),
                repo: "backend".to_owned()
            }
        );
        let install = proposal(
            Key::Install,
            "composer install && npm install",
            &[
                ("composer install", "composer.json"),
                ("npm install", "package.json"),
            ],
        );
        let branch = proposal(Key::Branch, "main", &[("main", "origin/HEAD")]);
        assert_eq!(
            proposed,
            [
                install.clone(),
                proposal(
                    Key::Test,
                    "composer run test",
                    &[("composer run test", "composer.json")]
                ),
                branch.clone(),
            ]
        );
        assert_eq!(after_set, [install, branch]);
    }

    #[tokio::test]
    async fn refuses_a_project_or_a_repo_that_does_not_exist() {
        let dir = TempDir::new().unwrap();
        let mut client = connect(open_node(&dir).await);
        client
            .request::<project::Add>(project::AddParams {
                path: None,
                name: Some("crm".to_owned()),
            })
            .await
            .unwrap();

        let errors = [
            error_of(&mut client, params("web", "app")).await,
            error_of(&mut client, params("crm", "app")).await,
        ];

        assert_eq!(
            errors,
            [
                ProposeError::UnknownProject {
                    name: "web".to_owned()
                },
                ProposeError::UnknownRepo {
                    project: "crm".to_owned(),
                    name: "app".to_owned()
                },
            ]
        );
    }
}
