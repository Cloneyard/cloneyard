//! What the daemon puts in a clone's sandbox, and whether it sandboxes clones at all.

use std::env;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cloneyard_provider_claude as provider;
use cloneyard_sandbox::Policy;
use tokio::process::Command;

use crate::node::Node;
use crate::paths;

/// The program that enters the sandbox: the daemon's own binary, through `cy sandbox`.
const ENTER: &str = "/proc/self/exe";

/// The paths in a home that hold keys, tokens or logins.
const SECRETS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".docker",
    ".kube",
    ".netrc",
    ".git-credentials",
    ".config/gh",
    ".config/hub",
    ".config/gcloud",
    ".local/share/keyrings",
    ".password-store",
    ".mozilla",
    ".config/google-chrome",
    ".config/chromium",
    ".claude",
    ".claude.json",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".npmrc",
    ".pypirc",
    ".composer/auth.json",
    ".config/composer/auth.json",
];

/// How the daemon starts its clones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sandboxing {
    /// In the sandbox.
    On,
    /// Without it, as `node.toml` says `unsandboxed = true`.
    Off,
    /// Not at all, as the kernel has no Landlock and `node.toml`, at `config_file`, doesn't say `unsandboxed = true`.
    Unavailable { config_file: PathBuf },
}

impl Sandboxing {
    /// `Off` when `unsandboxed`, otherwise `On` on a kernel with Landlock and `Unavailable` on one without.
    #[must_use]
    pub fn new(unsandboxed: bool, config_file: &Path) -> Self {
        if unsandboxed {
            Self::Off
        } else if cloneyard_sandbox::supported() {
            Self::On
        } else {
            Self::Unavailable {
                config_file: config_file.to_owned(),
            }
        }
    }
}

/// `claude` in the sandbox of the clone in `clone_dir` on the account in `account_dir`, where it also reads what is at the paths in `read`.
pub(crate) async fn enter(
    node: &Node,
    clone_dir: &Path,
    account_dir: &Path,
    read: &[PathBuf],
    mut claude: Command,
) -> Result<Command, String> {
    let home = env::home_dir();
    let policy = policy(node, home.as_deref(), clone_dir, account_dir, read)
        .await
        .map_err(|error| format!("cannot sandbox the clone: {error:#}"))?;
    provider::inside_sandbox(&mut claude);
    use_caches(&mut claude, &node.data_dir);
    sign_nothing(&mut claude, env::var("GIT_CONFIG_COUNT").ok().as_deref());
    cloneyard_sandbox::command(Path::new(ENTER), &policy, claude.as_std())
        .map(Command::from)
        .map_err(|error| format!("cannot start claude: {error}"))
}

async fn policy(
    node: &Node,
    home: Option<&Path>,
    clone_dir: &Path,
    account_dir: &Path,
    read: &[PathBuf],
) -> anyhow::Result<Policy> {
    let Paths {
        hidden,
        visible,
        writable,
    } = paths(node, home, clone_dir, account_dir, read).await?;
    Ok(Policy::new(hidden, visible, writable)?)
}

#[derive(Debug)]
struct Paths {
    hidden: Vec<PathBuf>,
    visible: Vec<PathBuf>,
    writable: Vec<PathBuf>,
}

/// A clone can't read the secrets in `home`, the data dir, the holders' directory, the accounts or the repos of the node, apart from its own directory, its account's, the daemon's binary and what is at the paths in `read`, and it writes only in its own directory, its account's, the caches, `/tmp` and `/dev`.
async fn paths(
    node: &Node,
    home: Option<&Path>,
    clone_dir: &Path,
    account_dir: &Path,
    read: &[PathBuf],
) -> anyhow::Result<Paths> {
    let mut hidden: Vec<PathBuf> = home
        .into_iter()
        .flat_map(|home| SECRETS.iter().map(|secret| home.join(secret)))
        .collect();
    hidden.push(node.data_dir.clone());
    hidden.push(paths::holders(&node.runtime_dir));
    hidden.extend(
        node.store
            .accounts(node.id)
            .await?
            .into_iter()
            .filter_map(|account| account.dir.map(PathBuf::from)),
    );
    hidden.extend(
        node.store
            .projects(node.id)
            .await?
            .into_iter()
            .flat_map(|project| project.repos)
            .map(|repo| PathBuf::from(repo.path)),
    );
    let mut visible = read.to_vec();
    // The hooks run it, and it may sit in the `target/` of a repo that is hidden.
    visible.push(PathBuf::from(&node.program));
    let writable = vec![
        clone_dir.to_owned(),
        account_dir.to_owned(),
        caches(&node.data_dir)?,
        PathBuf::from("/tmp"),
        PathBuf::from("/dev"),
    ];
    Ok(Paths {
        hidden,
        visible,
        writable,
    })
}

/// The object directories the checkout reads through `objects/info/alternates`.
pub(crate) fn borrowed_objects(checkout: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let path = checkout.join(".git/objects/info/alternates");
    let alternates =
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    Ok(alternates
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(PathBuf::from)
        .collect())
}

/// `caches` in the data dir, which the clones share, so none writes a cache that runs outside the sandbox.
fn caches(data_dir: &Path) -> anyhow::Result<PathBuf> {
    let caches = data_dir.join("caches");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&caches)
        .with_context(|| format!("cannot create {}", caches.display()))?;
    Ok(caches)
}

/// Points the build tools of `command` at the caches in `data_dir`.
fn use_caches(command: &mut Command, data_dir: &Path) {
    let caches = data_dir.join("caches");
    command
        .env("XDG_CACHE_HOME", &caches)
        .env("CARGO_HOME", caches.join("cargo"))
        .env("npm_config_cache", caches.join("npm"))
        .env("GOMODCACHE", caches.join("go-mod"));
}

/// Turns off the signing of commits and tags for git in `command`, as the sandbox hides the keys, after the `inherited` count of `GIT_CONFIG_*` entries.
fn sign_nothing(command: &mut Command, inherited: Option<&str>) {
    let inherited = inherited.map_or(0, |count| count.parse::<u16>().unwrap_or(0));
    let mut count = usize::from(inherited);
    for key in ["commit.gpgsign", "tag.gpgsign"] {
        command
            .env(format!("GIT_CONFIG_KEY_{count}"), key)
            .env(format!("GIT_CONFIG_VALUE_{count}"), "false");
        count += 1;
    }
    command.env("GIT_CONFIG_COUNT", count.to_string());
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use cloneyard_api::account::Provider;
    use tempfile::TempDir;
    use tokio::process::Command;

    use super::{borrowed_objects, paths, sign_nothing};
    use crate::router::tests::{new_repo, open_node};

    #[tokio::test]
    async fn a_clone_reads_neither_the_secrets_nor_the_data_dir_accounts_or_repos_but_its_own_its_briefing_and_its_scan()
     {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        for (name, path) in [("app", "/code/app"), ("web", "/code/web")] {
            node.store
                .add_project(node.id, name, Some(new_repo(name, path)))
                .await
                .unwrap()
                .unwrap();
        }
        for (name, path) in [
            ("personal", "/accounts/personal"),
            ("work", "/accounts/work"),
        ] {
            node.store
                .add_account(node.id, name, Provider::ClaudeCode, path)
                .await
                .unwrap()
                .unwrap();
        }
        let clone_dir = dir.path().join("clones/01K");
        let objects = PathBuf::from("/code/app/.git/objects");
        let briefing = dir.path().join("briefings/01K.md");
        let scan = dir.path().join("briefings/scans/01J.txt");

        let paths = paths(
            &node,
            Some(Path::new("/home/me")),
            &clone_dir,
            Path::new("/accounts/personal"),
            &[objects.clone(), briefing.clone(), scan.clone()],
        )
        .await
        .unwrap();

        let hidden: Vec<&str> = paths
            .hidden
            .iter()
            .map(|path| path.to_str().unwrap())
            .collect();
        for path in [
            "/home/me/.ssh",
            "/home/me/.config/gh",
            "/home/me/.claude",
            "/accounts/personal",
            "/accounts/work",
            "/code/app",
            "/code/web",
            dir.path().to_str().unwrap(),
            dir.path().join("run/holders").to_str().unwrap(),
        ] {
            assert!(hidden.contains(&path), "{path} is not hidden: {hidden:?}");
        }
        assert_eq!(
            paths.visible,
            [objects, briefing, scan, PathBuf::from(&node.program)]
        );
        assert_eq!(
            paths.writable,
            [
                clone_dir,
                PathBuf::from("/accounts/personal"),
                dir.path().join("caches"),
                PathBuf::from("/tmp"),
                PathBuf::from("/dev"),
            ]
        );
    }

    #[test]
    fn signing_is_off_after_the_git_config_that_the_environment_already_has() {
        let [alone, after_two] = [None, Some("2")].map(|inherited| {
            let mut command = Command::new("claude");
            sign_nothing(&mut command, inherited);
            command
                .as_std()
                .get_envs()
                .map(|(name, value)| {
                    let [name, value] = [name, value.unwrap()].map(|part| part.to_str().unwrap());
                    format!("{name}={value}")
                })
                .collect::<Vec<_>>()
        });

        assert_eq!(
            alone,
            [
                "GIT_CONFIG_COUNT=2",
                "GIT_CONFIG_KEY_0=commit.gpgsign",
                "GIT_CONFIG_KEY_1=tag.gpgsign",
                "GIT_CONFIG_VALUE_0=false",
                "GIT_CONFIG_VALUE_1=false",
            ]
        );
        assert_eq!(
            after_two,
            [
                "GIT_CONFIG_COUNT=4",
                "GIT_CONFIG_KEY_2=commit.gpgsign",
                "GIT_CONFIG_KEY_3=tag.gpgsign",
                "GIT_CONFIG_VALUE_2=false",
                "GIT_CONFIG_VALUE_3=false",
            ]
        );
    }

    #[test]
    fn a_checkout_borrows_the_objects_its_alternates_name_and_one_without_names_the_file() {
        let dir = TempDir::new().unwrap();
        let info = dir.path().join(".git/objects/info");
        let error = borrowed_objects(dir.path()).unwrap_err();
        fs::create_dir_all(&info).unwrap();
        fs::write(info.join("alternates"), "/code/app/.git/objects\n").unwrap();

        let borrowed = borrowed_objects(dir.path()).unwrap();

        assert_eq!(
            format!("{error:#}"),
            format!(
                "cannot read {}: No such file or directory (os error 2)",
                info.join("alternates").display()
            )
        );
        assert_eq!(borrowed, [PathBuf::from("/code/app/.git/objects")]);
    }
}
