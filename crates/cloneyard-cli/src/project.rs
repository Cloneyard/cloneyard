use std::path::{self, Path};

use anyhow::Context as _;
use cloneyard_api::project::{Add, AddParams, List};

use crate::{connection, output};

pub(crate) fn add(path: &Path, name: Option<String>) -> anyhow::Result<()> {
    let absolute =
        path::absolute(path).with_context(|| format!("cannot resolve {}", path.display()))?;
    let path = absolute
        .to_str()
        .with_context(|| format!("{} is not valid UTF-8", absolute.display()))?
        .to_owned();
    let project = connection::with_client(async |client| {
        Ok(client.request::<Add>(AddParams { path, name }).await?)
    })?;
    println!("added project {} ({})", project.name, project.id);
    Ok(())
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
                    let mut row = vec![project.name.clone(), repo.path.clone()];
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
