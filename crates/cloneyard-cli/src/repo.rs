use std::path::Path;

use cloneyard_api::repo::{Add, AddParams};

use crate::{connection, project};

pub(crate) fn add(project: &str, path: &Path, name: Option<String>) -> anyhow::Result<()> {
    let params = AddParams {
        project: project.to_owned(),
        path: project::absolute(path)?,
        name,
    };
    let repo = connection::with_client(async |client| Ok(client.request::<Add>(params).await?))?;
    println!(
        "added repo {} to project {project} ({})",
        repo.name, repo.id
    );
    Ok(())
}
