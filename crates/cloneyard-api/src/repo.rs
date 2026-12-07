use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::project::Repo;
use crate::{ErrorCode, Method, MethodError};

pub struct Add;

impl Method for Add {
    const NAME: &'static str = "repo.add";
    const SUMMARY: Option<&'static str> = Some("Adds the git repo at a path to a project");
    type Params = AddParams;
    type Result = Repo;
    type Error = AddError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddParams {
    /// The name of the project the repo goes into.
    pub project: String,
    /// An absolute path in the repo's working tree, such as its top level or a directory inside it.
    pub path: String,
    /// The name of the repo in its project, or the name of its directory when left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum AddError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("{path} is not an absolute path")]
    PathNotAbsolute { path: String },
    #[error("{path} is not in a git working tree")]
    NotInWorkTree { path: String },
    #[error("{path} is already in project {project}")]
    RepoTaken {
        /// The top level of the repo.
        path: String,
        /// The name of the project the repo is in.
        project: String,
    },
    #[error("{remote} is already in project {project} as repo {repo}")]
    RemoteTaken {
        /// The remote of the repo at the path.
        remote: String,
        /// The name of the project whose repo has that remote.
        project: String,
        /// The name of that repo.
        repo: String,
    },
    #[error("project {project} already has a repo {name}")]
    NameTaken { project: String, name: String },
}

impl MethodError for AddError {
    // repo.* has the codes 1400 to 1499.
    const ERRORS: &'static [ErrorCode] = &[
        ErrorCode {
            variant: "UnknownProject",
            code: 1400,
            message: "No such project",
        },
        ErrorCode {
            variant: "PathNotAbsolute",
            code: 1401,
            message: "Path is not absolute",
        },
        ErrorCode {
            variant: "NotInWorkTree",
            code: 1402,
            message: "Path is not in a git working tree",
        },
        ErrorCode {
            variant: "RepoTaken",
            code: 1403,
            message: "Repo is already in a project",
        },
        ErrorCode {
            variant: "RemoteTaken",
            code: 1404,
            message: "Repo's remote is already in a project",
        },
        ErrorCode {
            variant: "NameTaken",
            code: 1405,
            message: "Repo name is taken in the project",
        },
    ];
}
