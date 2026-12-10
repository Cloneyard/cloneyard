use std::os::unix::ffi::OsStrExt as _;
use std::path::{self, Path};

use anyhow::{Context as _, bail};
use cloneyard_api::project::{Add, AddParams, List};

use crate::{connection, onboarding, output};

/// Adds the project `argument` names, or the one of the repo at `argument` when it is a path: `.`, `..` or anything with a `/`; the repo is then scanned for the properties it proposes, all of them taken with `yes`.
pub(crate) fn add(argument: &Path, name: Option<String>, yes: bool) -> anyhow::Result<()> {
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
    println!("added project {} ({})", project.name, project.id);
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
        println!("{line}");
    }
    Ok(())
}
