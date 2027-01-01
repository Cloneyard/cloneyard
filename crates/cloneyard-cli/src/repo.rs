use std::io::Write as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use tokio::signal::unix::{SignalKind, signal};

use cloneyard_api::project::{List, Repo};
use cloneyard_api::repo::{
    Add, AddError, AddParams, Remove, RemoveParams, Scan, ScanParams, ScanResult,
};
use cloneyard_daemon::paths;
use cloneyard_daemon::work::WorkDir;
use cloneyard_scan::text::render;

use crate::removal::{self, What};
use crate::{connection, onboarding, output, project, url};

/// A scan reads every source file of a commit, which takes seconds in a large repo.
pub(crate) const SCAN_TIMEOUT: Duration = Duration::from_secs(300);

/// Adds the repo at `target` to `project`, or clones the URL `target` into `directory` first, then scans the repo and proposes its properties, all of them taken with `yes`.
pub(crate) fn add(
    project: &str,
    target: &Path,
    directory: Option<PathBuf>,
    name: Option<String>,
    yes: bool,
) -> anyhow::Result<()> {
    let Some(url) = url::of(target) else {
        if directory.is_some() {
            bail!(
                "a directory goes with a URL, and {} is not one",
                target.display()
            );
        }
        let repo = request_add(project, target, name)?;
        return added(project, &repo, yes);
    };
    let directory = url::destination(url, directory)?;
    let remote = url::remote(url)?;
    let projects =
        connection::with_client(async |client| Ok(client.request::<List>(()).await?))?.projects;
    let Some(found) = projects.iter().find(|found| found.name == project) else {
        bail!(AddError::UnknownProject {
            name: project.to_owned()
        });
    };
    if let Some(remote) = remote
        && let Some((owner, repo)) = url::owner(&projects, &remote)
    {
        bail!(AddError::RemoteTaken {
            remote,
            project: owner.to_owned(),
            repo: repo.to_owned()
        });
    }
    if let Some(repo) = name.clone().or_else(|| url::last_name(&directory))
        && found.repos.iter().any(|found| found.name == repo)
    {
        bail!(AddError::NameTaken {
            project: project.to_owned(),
            name: repo
        });
    }
    url::clone(url, &directory)?;
    let repo = request_add(project, &directory, name)
        .map_err(|error| anyhow!("cloned {url} into {}, but {error:#}", directory.display()))?;
    added(project, &repo, yes)
}

fn request_add(project: &str, path: &Path, name: Option<String>) -> anyhow::Result<Repo> {
    let params = AddParams {
        project: project.to_owned(),
        path: project::absolute(path)?,
        name,
    };
    connection::with_client(async |client| Ok(client.request::<Add>(params).await?))
}

fn added(project: &str, repo: &Repo, yes: bool) -> anyhow::Result<()> {
    output::line(format_args!(
        "added repo {} to project {project} ({})",
        repo.name, repo.id
    ))?;
    onboarding::scan_and_propose(project, repo, yes)
}

/// Removes repo `name` of `project` with what belongs to it, after asking unless `yes` is given.
pub(crate) fn remove(project: &str, name: &str, yes: bool) -> anyhow::Result<()> {
    removal::remove(What::Repo { project, name }, yes, |dry_run| {
        let params = RemoveParams {
            project: project.to_owned(),
            name: name.to_owned(),
            dry_run,
        };
        connection::with_client(async |client| Ok(client.request::<Remove>(params).await?))
    })
}

/// Scans the repo at `target`, a path or the URL of a repo to clone first, and prints the scan.
pub(crate) fn scan(target: &Path) -> anyhow::Result<()> {
    if let Some(url) = url::of(target) {
        return scan_url(url);
    }
    let path = project::absolute(target)?;
    let params = ScanParams { path: path.clone() };
    let scan = connection::with_client_within(SCAN_TIMEOUT, async |client| {
        Ok(client.request::<Scan>(params).await?)
    })?;
    write!(output::stdout(), "{}", render(&path, &scan))?;
    Ok(())
}

/// Clones `url` into a working directory, scans the clone and removes the directory, after a failure and Ctrl+C too.
fn scan_url(url: &str) -> anyhow::Result<()> {
    let dir = WorkDir::create(&paths::data_dir()?, "scan-")?;
    let scanned = clone_and_scan(url, &dir.path().join("repo"));
    let removed = dir.close();
    let scan = scanned?;
    removed?;
    write!(output::stdout(), "{}", render(url, &scan))?;
    Ok(())
}

fn clone_and_scan(url: &str, checkout: &Path) -> anyhow::Result<ScanResult> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the tokio runtime")?;
    runtime.block_on(async {
        // Ctrl+C reaches git as well; with a handler in place, cy outlives it and removes the clone.
        let mut interrupt = signal(SignalKind::interrupt()).context("cannot handle SIGINT")?;
        tokio::select! {
            scanned = async {
                clone(url, checkout).await?;
                request(checkout).await
            } => scanned,
            _ = interrupt.recv() => Err(interrupted(url)),
        }
    })
}

fn interrupted(url: &str) -> anyhow::Error {
    anyhow!("interrupted, so {url} was not scanned")
}

/// A treeless clone of one branch, whose checkout brings the files of its last commit; git shows its progress and asks for credentials on this terminal.
async fn clone(url: &str, checkout: &Path) -> anyhow::Result<()> {
    let status = tokio::process::Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null", "clone", "--template="])
        .args(["--filter=tree:0", "--single-branch", "--no-tags", "--", url])
        .arg(checkout)
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .context("cannot run git")?;
    // Git can be gone before cy sees the SIGINT that both of them got.
    if status.signal() == Some(SignalKind::interrupt().as_raw_value()) {
        return Err(interrupted(url));
    }
    if !status.success() {
        bail!("cannot clone {url}: git clone {status}");
    }
    Ok(())
}

async fn request(checkout: &Path) -> anyhow::Result<ScanResult> {
    let params = ScanParams {
        path: project::absolute(checkout)?,
    };
    let mut client = connection::connect(&connection::socket()?).await?;
    tokio::time::timeout(SCAN_TIMEOUT, client.request::<Scan>(params))
        .await
        .with_context(|| {
            format!(
                "the daemon did not answer within {} s",
                SCAN_TIMEOUT.as_secs()
            )
        })?
        .map_err(Into::into)
}
