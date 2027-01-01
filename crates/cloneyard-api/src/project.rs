use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::clone::Handle;
use crate::{ErrorCode, Method, MethodError, NoError};

pub struct Add;

impl Method for Add {
    const NAME: &'static str = "project.add";
    const SUMMARY: Option<&'static str> =
        Some("Adds a project, with the git repo at a path when there is one");
    type Params = AddParams;
    type Result = Project;
    type Error = AddError;
}

/// A name, a path or both: a name alone adds a project without a repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "AddFields")]
pub struct AddParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

// Its own type, as serde refuses `{}` only through `try_from`.
#[derive(Deserialize, JsonSchema)]
struct AddFields {
    /// An absolute path in the working tree of the repo to add with the project, such as its top level or a directory inside it.
    path: Option<String>,
    /// The name of the project, which a project without a path needs; the name of the repo's directory when left out.
    name: Option<String>,
}

impl TryFrom<AddFields> for AddParams {
    type Error = &'static str;

    fn try_from(fields: AddFields) -> Result<Self, Self::Error> {
        let AddFields { path, name } = fields;
        if path.is_none() && name.is_none() {
            return Err("a project needs a name or a path");
        }
        Ok(Self { path, name })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum AddError {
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
    #[error("project {name} already exists")]
    NameTaken { name: String },
    #[error("{remote} is already in project {project} as repo {repo}")]
    RemoteTaken {
        /// The remote of the repo at the path.
        remote: String,
        /// The name of the project whose repo has that remote.
        project: String,
        /// The name of that repo.
        repo: String,
    },
}

impl MethodError for AddError {
    // project.* has the codes 1000 to 1099.
    const ERRORS: &'static [ErrorCode] = &[
        ErrorCode {
            variant: "PathNotAbsolute",
            code: 1000,
            message: "Path is not absolute",
        },
        ErrorCode {
            variant: "NotInWorkTree",
            code: 1001,
            message: "Path is not in a git working tree",
        },
        ErrorCode {
            variant: "RepoTaken",
            code: 1002,
            message: "Repo is already in a project",
        },
        ErrorCode {
            variant: "NameTaken",
            code: 1003,
            message: "Project name is taken",
        },
        ErrorCode {
            variant: "RemoteTaken",
            code: 1004,
            message: "Repo's remote is already in a project",
        },
    ];
}

pub struct List;

impl Method for List {
    const NAME: &'static str = "project.list";
    const SUMMARY: Option<&'static str> =
        Some("Returns the projects with their repos on this node");
    type Params = ();
    type Result = ListResult;
    type Error = NoError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListResult {
    /// Sorted by name.
    pub projects: Vec<Project>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Project {
    #[schemars(schema_with = "crate::ulid_schema")]
    pub id: Ulid,
    /// Unique among the projects.
    pub name: String,
    /// The repos with a path on this node, sorted by name.
    pub repos: Vec<Repo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Repo {
    #[schemars(schema_with = "crate::ulid_schema")]
    pub id: Ulid,
    /// The name of the repo's directory, unique within its project.
    pub name: String,
    /// The top level of the repo's working tree on this node.
    pub path: String,
    /// The host and path of the repo's `origin`, such as `github.com/Cloneyard/cloneyard` for its SSH and HTTPS URLs alike, or null when it has no `origin` or only a local one; unique among the repos.
    pub remote: Option<String>,
}

pub struct Remove;

impl Method for Remove {
    const NAME: &'static str = "project.remove";
    const SUMMARY: Option<&'static str> = Some(
        "Removes a project whose clones are all removed, with its repos, and returns what goes with it",
    );
    const DESCRIPTION: Option<&'static str> = Some(
        "The rules, properties, decisions and scans of the project and its repos go, and its name and the repos' paths and remotes are free again. The repos' own directories aren't touched, and what its clones used still counts under its name.",
    );
    type Params = RemoveParams;
    type Result = Removed;
    type Error = RemoveError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveParams {
    pub name: String,
    /// Whether to only return what would go and keep it all.
    #[serde(default)]
    pub dry_run: bool,
}

/// What goes with a removed project or repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Removed {
    /// The names of the repos that go, sorted.
    pub repos: Vec<String>,
    /// Whether the project, when it goes, or one of those repos has rules.
    pub rules: bool,
    pub properties: u64,
    /// The decisions of any status.
    pub decisions: u64,
    pub scans: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum RemoveError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    /// Clones of the project are still on the list, ended ones included.
    #[error("project {name} {}", still_has_clones(clones))]
    HasClones {
        name: String,
        /// Sorted.
        clones: Vec<Handle>,
    },
}

impl MethodError for RemoveError {
    const ERRORS: &'static [ErrorCode] = &[
        ErrorCode {
            variant: "UnknownProject",
            code: 1005,
            message: "No such project",
        },
        ErrorCode {
            variant: "HasClones",
            code: 1006,
            message: "Project still has clones",
        },
    ];
}

pub(crate) fn still_has_clones(clones: &[Handle]) -> String {
    let handles: Vec<String> = clones.iter().map(ToString::to_string).collect();
    format!(
        "still has clones; remove them first with cy clone rm {}",
        handles.join(" ")
    )
}
