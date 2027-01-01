use std::os::unix::ffi::OsStrExt as _;
use std::path::{self, Path, PathBuf};

use anyhow::{Context as _, anyhow, bail};
use cloneyard_api::project::{Add, AddError, AddParams, List, Project, Remove, RemoveParams};

use crate::removal::{self, What};
use crate::{connection, onboarding, output, url};

/// Adds the project `argument` names, or the one of the repo at `argument` when it is a path: `.`, `..` or anything with a `/`, or when it is a URL, which is cloned into `directory` first; the repo is then scanned for the properties it proposes, all of them taken with `yes`.
pub(crate) fn add(
    argument: &Path,
    directory: Option<PathBuf>,
    name: Option<String>,
    yes: bool,
) -> anyhow::Result<()> {
    if let Some(url) = url::of(argument) {
        return add_url(url, directory, name, yes);
    }
    if directory.is_some() {
        bail!(
            "a directory goes with a URL, and {} is not one",
            argument.display()
        );
    }
    let params = if is_path(argument) {
        AddParams {
            path: Some(absolute(argument)?),
            name,
        }
    } else if name.is_some() {
        bail!(
            "--name goes with a path, and {} is a name; write ./{} for the directory",
            argument.display(),
            argument.display()
        );
    } else {
        AddParams {
            path: None,
            name: Some(utf_8(argument)?),
        }
    };
    let project =
        connection::with_client(async |client| Ok(client.request::<Add>(params).await?))?;
    added(&project, yes)
}

/// Clones `url` into `directory`, or where git would, unless the daemon would refuse the project, and adds the project with the clone as its repo.
fn add_url(
    url: &str,
    directory: Option<PathBuf>,
    name: Option<String>,
    yes: bool,
) -> anyhow::Result<()> {
    let directory = url::destination(url, directory)?;
    let remote = url::remote(url)?;
    let projects =
        connection::with_client(async |client| Ok(client.request::<List>(()).await?))?.projects;
    if let Some(remote) = remote
        && let Some((owner, repo)) = url::owner(&projects, &remote)
    {
        bail!(AddError::RemoteTaken {
            remote,
            project: owner.to_owned(),
            repo: repo.to_owned()
        });
    }
    if let Some(project) = name.clone().or_else(|| url::last_name(&directory))
        && projects.iter().any(|found| found.name == project)
    {
        bail!(AddError::NameTaken { name: project });
    }
    url::clone(url, &directory)?;
    let params = AddParams {
        path: Some(absolute(&directory)?),
        name,
    };
    let project = connection::with_client(async |client| Ok(client.request::<Add>(params).await?))
        .map_err(|error| anyhow!("cloned {url} into {}, but {error:#}", directory.display()))?;
    added(&project, yes)
}

fn added(project: &Project, yes: bool) -> anyhow::Result<()> {
    output::line(format_args!(
        "added project {} ({})",
        project.name, project.id
    ))?;
    match project.repos.first() {
        Some(repo) => onboarding::scan_and_propose(&project.name, repo, yes),
        None => Ok(()),
    }
}

fn is_path(argument: &Path) -> bool {
    let bytes = argument.as_os_str().as_bytes();
    bytes == b"." || bytes == b".." || bytes.contains(&b'/')
}

/// `path` made absolute, as the daemon takes it.
pub(crate) fn absolute(path: &Path) -> anyhow::Result<String> {
    utf_8(&path::absolute(path).with_context(|| format!("cannot resolve {}", path.display()))?)
}

fn utf_8(path: &Path) -> anyhow::Result<String> {
    Ok(path
        .to_str()
        .with_context(|| format!("{} is not valid UTF-8", path.display()))?
        .to_owned())
}

/// Removes project `name` with its repos and what belongs to them, after asking unless `yes` is given.
pub(crate) fn remove(name: &str, yes: bool) -> anyhow::Result<()> {
    removal::remove(What::Project(name), yes, |dry_run| {
        let params = RemoveParams {
            name: name.to_owned(),
            dry_run,
        };
        connection::with_client(async |client| Ok(client.request::<Remove>(params).await?))
    })
}

pub(crate) fn list() -> anyhow::Result<()> {
    let projects =
        connection::with_client(async |client| Ok(client.request::<List>(()).await?))?.projects;
    let rows: Vec<Vec<String>> = projects
        .iter()
        .flat_map(|project| {
            if project.repos.is_empty() {
                return vec![vec![project.name.clone()]];
            }
            project
                .repos
                .iter()
                .map(|repo| {
                    let mut row = vec![project.name.clone(), repo.name.clone(), repo.path.clone()];
                    row.extend(repo.remote.clone());
                    row
                })
                .collect()
        })
        .collect();
    for line in output::table(&rows, 0..0) {
        output::line(line)?;
    }
    Ok(())
}
