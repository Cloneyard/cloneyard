//! What the daemon puts in a clone's sandbox, and whether it sandboxes clones at all.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::DirBuilder;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cloneyard_api::clone::Clone;
use cloneyard_provider_claude as provider;
use cloneyard_sandbox::Policy;
use tokio::process::Command;

use crate::config::Sandbox;
use crate::node::Node;
use crate::{git, paths, rules};

/// The program that enters the sandbox: the daemon's own binary, through `cy sandbox`.
const ENTER: &str = "/proc/self/exe";

/// The paths in a home that hold keys, tokens or logins, shell histories included.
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
    ".config/git/credentials",
    ".config/glab-cli",
    ".config/containers/auth.json",
    ".config/rclone",
    ".terraform.d/credentials.tfrc.json",
    ".vault-token",
    ".android/adbkey",
    ".config/JetBrains",
    ".pgpass",
    ".my.cnf",
    ".local/share/keyrings",
    ".local/share/kwalletd",
    ".password-store",
    ".mozilla",
    ".config/mozilla",
    ".thunderbird",
    ".config/google-chrome",
    ".config/chromium",
    ".config/BraveSoftware",
    ".config/microsoft-edge",
    ".config/vivaldi",
    "snap/firefox",
    "snap/chromium",
    ".claude",
    ".claude.json",
    ".config/Claude",
    ".codex",
    ".gemini",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".npmrc",
    ".pypirc",
    ".composer/auth.json",
    ".config/composer/auth.json",
    ".gem/credentials",
    ".gradle/gradle.properties",
    ".m2/settings.xml",
    ".bash_history",
    ".zsh_history",
    ".local/share/fish/fish_history",
];

/// What a clone opens in `/dev`; neither `ptmx` nor `pts`, as `pts` holds the terminals of every session.
const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
    "/dev/shm",
];

/// How the daemon starts its clones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sandboxing {
    /// In the sandbox, where they also open the `devices` that `node.toml` names and can't read what it names as `hidden`.
    On {
        devices: Vec<PathBuf>,
        hidden: Vec<PathBuf>,
    },
    /// Without it, as `node.toml` says `unsandboxed = true`.
    Off,
    /// Not at all, as the kernel has no Landlock and `node.toml`, at `config_file`, doesn't say `unsandboxed = true`.
    Unavailable { config_file: PathBuf },
}

impl Sandboxing {
    /// `Off` when `unsandboxed`, otherwise `On` with the settings of `sandbox` on a kernel with Landlock and `Unavailable` on one without.
    #[must_use]
    pub fn new(unsandboxed: bool, sandbox: Sandbox, config_file: &Path) -> Self {
        if unsandboxed {
            Self::Off
        } else if cloneyard_sandbox::supported() {
            Self::On {
                devices: sandbox.devices,
                hidden: sandbox.hidden,
            }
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
    use_caches(&mut claude, &node.data_dir, |name| env::var_os(name));
    sign_nothing(&mut claude, env::var("GIT_CONFIG_COUNT").ok().as_deref());
    within(&policy, &claude).map_err(|error| format!("cannot start claude: {error}"))
}

/// `command` in the sandbox that `policy` describes.
pub(crate) fn within(policy: &Policy, command: &Command) -> io::Result<Command> {
    cloneyard_sandbox::command(Path::new(ENTER), policy, command.as_std()).map(Command::from)
}

/// The sandbox of git that looks at the checkout in `clone_dir`, whose git config the clone wrote: the clone's own, with the `objects` that the checkout borrows and [`DEVICES`], and without an account, the caches and `/tmp`.
pub(crate) async fn around_checkout(
    node: &Node,
    clone_dir: &Path,
    objects: PathBuf,
) -> anyhow::Result<Policy> {
    let hidden = hidden(node, env::home_dir().as_deref()).await?;
    let mut writable = vec![clone_dir.to_owned()];
    writable.extend(DEVICES.iter().map(PathBuf::from));
    Ok(Policy::new(hidden, vec![objects], writable)?)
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

/// A clone can't read what is [`hidden`], apart from its own directory, its account's, the daemon's binary and what is at the paths in `read`, and it writes only in its own directory, its account's, the caches, `/tmp`, [`DEVICES`] and the devices that `node.toml` names.
async fn paths(
    node: &Node,
    home: Option<&Path>,
    clone_dir: &Path,
    account_dir: &Path,
    read: &[PathBuf],
) -> anyhow::Result<Paths> {
    let mut visible = read.to_vec();
    // The hooks run it, and it may sit in the `target/` of a repo that is hidden.
    visible.push(PathBuf::from(&node.program));
    let mut writable = vec![
        clone_dir.to_owned(),
        account_dir.to_owned(),
        caches(&node.data_dir)?,
        PathBuf::from("/tmp"),
    ];
    writable.extend(DEVICES.iter().map(PathBuf::from));
    if let Sandboxing::On { devices, .. } = &node.sandboxing {
        writable.extend_from_slice(devices);
    }
    Ok(Paths {
        hidden: hidden(node, home).await?,
        visible,
        writable,
    })
}

/// The secrets in `home`, what `node.toml` names as `hidden`, `/dev`, the data dir, the holders' directory, the accounts and the repos of the node.
async fn hidden(node: &Node, home: Option<&Path>) -> anyhow::Result<Vec<PathBuf>> {
    let mut hidden: Vec<PathBuf> = home
        .into_iter()
        .flat_map(|home| SECRETS.iter().map(|secret| home.join(secret)))
        .collect();
    if let Sandboxing::On { hidden: own, .. } = &node.sandboxing {
        hidden.extend_from_slice(own);
    }
    hidden.push(PathBuf::from("/dev"));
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
    Ok(hidden)
}

/// The clone's repo.
pub(crate) async fn repo_dir(node: &Node, clone: &Clone) -> anyhow::Result<PathBuf> {
    let repo = rules::repo_of(node, &clone.project, &clone.repo)
        .await?
        .with_context(|| format!("repo {} has no path on this node", clone.repo))?;
    Ok(PathBuf::from(repo.path))
}

/// The objects of the clone's repo, which its checkout borrows; not as `objects/info/alternates` in the checkout names them, since the clone can write that file.
pub(crate) async fn borrowed_objects(node: &Node, clone: &Clone) -> anyhow::Result<PathBuf> {
    objects_of(&repo_dir(node, clone).await?).await
}

/// The directory that `git clone --shared` of `repo` borrows objects from, which for a linked worktree is in the repo it belongs to.
pub(crate) async fn objects_of(repo: &Path) -> anyhow::Result<PathBuf> {
    // Without `--git-dir` git would take a repo around one that lost its `.git`.
    let args = ["--git-dir", ".git", "rev-parse", "--git-common-dir"];
    let dir = git::run(repo, &args)
        .await
        .with_context(|| format!("cannot find the objects of {}", repo.display()))?;
    Ok(repo.join(OsStr::from_bytes(&dir)).join("objects"))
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

/// Points the build tools of `command` at the caches in `data_dir`, after the options that Gradle and Maven have in the `inherited` environment.
fn use_caches(
    command: &mut Command,
    data_dir: &Path,
    inherited: impl Fn(&str) -> Option<OsString>,
) {
    let caches = data_dir.join("caches");
    let maven = caches.join("maven");
    let mut maven_home = OsString::from("-Duser.home=");
    maven_home.push(&maven);
    let options = |name, option: &OsStr| match inherited(name) {
        Some(mut options) => {
            options.push(" ");
            options.push(option);
            options
        }
        None => option.to_owned(),
    };
    command
        .env("XDG_CACHE_HOME", &caches)
        .env("CARGO_HOME", caches.join("cargo"))
        .env("npm_config_cache", caches.join("npm"))
        .env("GOMODCACHE", caches.join("go-mod"))
        .env("GRADLE_USER_HOME", caches.join("gradle"))
        // A Gradle daemon would also take the builds of other clones, whose checkouts its sandbox hides.
        .env(
            "GRADLE_OPTS",
            options("GRADLE_OPTS", OsStr::new("-Dorg.gradle.daemon=false")),
        )
        .env("MAVEN_USER_HOME", maven.join(".m2"))
        // Maven fails on settings it can't read, and only its home says where they are.
        .env("MAVEN_OPTS", options("MAVEN_OPTS", &maven_home));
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
    use cloneyard_api::clone::Clone;
    use tempfile::TempDir;
    use tokio::process::Command;

    use super::{borrowed_objects, objects_of, paths, sign_nothing, use_caches};
    use crate::repo::tests::repo;
    use crate::router::tests::{new_repo, open_node};
    use crate::spool::tests::add_clone;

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
        let scan = dir.path().join("briefings/scans/01J");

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
            "/dev",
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
                PathBuf::from("/dev/null"),
                PathBuf::from("/dev/zero"),
                PathBuf::from("/dev/full"),
                PathBuf::from("/dev/random"),
                PathBuf::from("/dev/urandom"),
                PathBuf::from("/dev/tty"),
                PathBuf::from("/dev/shm"),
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
    fn the_build_tools_use_the_caches_and_keep_the_options_that_the_environment_already_has() {
        let mut command = Command::new("claude");

        use_caches(&mut command, Path::new("/data"), |name| {
            (name == "MAVEN_OPTS").then(|| "-Xmx2g".into())
        });

        let set: Vec<String> = command
            .as_std()
            .get_envs()
            .map(|(name, value)| {
                let [name, value] = [name, value.unwrap()].map(|part| part.to_str().unwrap());
                format!("{name}={value}")
            })
            .collect();
        assert_eq!(
            set,
            [
                "CARGO_HOME=/data/caches/cargo",
                "GOMODCACHE=/data/caches/go-mod",
                "GRADLE_OPTS=-Dorg.gradle.daemon=false",
                "GRADLE_USER_HOME=/data/caches/gradle",
                "MAVEN_OPTS=-Xmx2g -Duser.home=/data/caches/maven",
                "MAVEN_USER_HOME=/data/caches/maven/.m2",
                "XDG_CACHE_HOME=/data/caches",
                "npm_config_cache=/data/caches/npm",
            ]
        );
    }

    #[tokio::test]
    async fn a_clone_borrows_the_objects_of_its_repo_whatever_the_alternates_of_its_checkout_name()
    {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let app = repo(&dir.path().join("app"), None);
        node.store
            .add_project(node.id, "app", Some(new_repo("app", app.to_str().unwrap())))
            .await
            .unwrap()
            .unwrap();
        let (clone, _) = add_clone(&node, dir.path(), "s1").await;
        let info = Path::new(&clone.checkout).join(".git/objects/info");
        fs::create_dir_all(&info).unwrap();
        fs::write(info.join("alternates"), "/home/me/.ssh\n").unwrap();

        let borrowed = borrowed_objects(&node, &clone).await.unwrap();

        assert_eq!(borrowed, app.join(".git/objects"));
    }

    #[tokio::test]
    async fn a_repo_that_is_not_on_the_node_or_lost_its_git_directory_is_named() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        let (clone, _) = add_clone(&node, dir.path(), "s1").await;
        let unknown = Clone {
            repo: "web".to_owned(),
            ..clone
        };
        let around = repo(&dir.path().join("around"), None);
        let lost = around.join("app");
        fs::create_dir(&lost).unwrap();

        let unknown = borrowed_objects(&node, &unknown).await.unwrap_err();
        let lost_its = objects_of(&lost).await.unwrap_err();

        assert_eq!(unknown.to_string(), "repo web has no path on this node");
        let lost_its = format!("{lost_its:#}");
        assert!(
            lost_its.starts_with(&format!(
                "cannot find the objects of {}: fatal: ",
                lost.display()
            )),
            "{lost_its}"
        );
    }
}
