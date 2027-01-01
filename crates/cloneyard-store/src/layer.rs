use cloneyard_api::layer::LayerKind;
use rusqlite::{Connection, OptionalExtension as _, params_from_iter};

use crate::write::Changes;

/// A layer asked for, with the id of its project or repo.
pub(crate) struct Layer {
    pub(crate) kind: LayerKind,
    pub(crate) name: Option<String>,
    pub(crate) id: Option<String>,
}

impl Layer {
    /// The column that holds the layer's project or repo, or `None` for the profile's.
    pub(crate) fn column(&self) -> Option<&'static str> {
        match self.kind {
            LayerKind::Profile => None,
            LayerKind::Project => Some("project_id"),
            LayerKind::Repo => Some("repo_id"),
        }
    }

    /// The condition on a table with `project_id` and `repo_id` that picks the layer's rows, and its params.
    pub(crate) fn row(&self) -> (String, Vec<&str>) {
        match (self.column(), &self.id) {
            (Some(column), Some(id)) => (format!("{column} = ?1"), vec![id.as_str()]),
            _ => (
                "project_id IS NULL AND repo_id IS NULL".to_owned(),
                Vec::new(),
            ),
        }
    }
}

/// The name of a layer asked for that no project or repo has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnknownLayer {
    Project { name: String },
    Repo { project: String, name: String },
}

/// The profile's layer, then project `project`'s when one is given, then its repo `repo`'s when that is given too; `find` gives the first column of the first row of a query, if any.
pub(crate) fn layers(
    find: impl Fn(&str, &[&str]) -> rusqlite::Result<Option<String>>,
    project: Option<String>,
    repo: Option<String>,
) -> rusqlite::Result<Result<Vec<Layer>, UnknownLayer>> {
    let mut layers = vec![Layer {
        kind: LayerKind::Profile,
        name: None,
        id: None,
    }];
    let Some(project) = project else {
        return Ok(Ok(layers));
    };
    let Some(project_id) = find(
        "SELECT id FROM project WHERE name = ?1 AND removed_name IS NULL",
        &[&project],
    )?
    else {
        return Ok(Err(UnknownLayer::Project { name: project }));
    };
    layers.push(Layer {
        kind: LayerKind::Project,
        name: Some(project.clone()),
        id: Some(project_id.clone()),
    });
    if let Some(repo) = repo {
        let Some(repo_id) = find(
            "SELECT id FROM repo WHERE project_id = ?1 AND name = ?2 AND removed_name IS NULL",
            &[&project_id, &repo],
        )?
        else {
            return Ok(Err(UnknownLayer::Repo {
                project,
                name: repo,
            }));
        };
        layers.push(Layer {
            kind: LayerKind::Repo,
            name: Some(repo),
            id: Some(repo_id),
        });
    }
    Ok(Ok(layers))
}

/// The first column of the first row of a query, if it gives a row.
pub(crate) fn first(
    connection: &Connection,
    sql: &str,
    params: &[&str],
) -> rusqlite::Result<Option<String>> {
    connection
        .query_row(sql, params_from_iter(params), |row| row.get(0))
        .optional()
}

/// `first` inside a write.
pub(crate) fn first_in_write(
    changes: &Changes<'_>,
    sql: &str,
    params: &[&str],
) -> rusqlite::Result<Option<String>> {
    changes
        .query_row(sql, params_from_iter(params), |row| row.get(0))
        .optional()
}
