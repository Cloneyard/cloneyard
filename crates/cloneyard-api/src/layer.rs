use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whose a layer is: yours in every project, a project's or a repo's; a repo's goes on top of its project's, and a project's on top of yours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LayerKind {
    Profile,
    Project,
    Repo,
}

/// Why params that name a repo but not its project are invalid.
pub(crate) const REPO_WITHOUT_PROJECT: &str = "a repo needs its project";
