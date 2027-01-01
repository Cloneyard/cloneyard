use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::clone::Handle;
use crate::project::{Removed, Repo, still_has_clones};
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
        UNKNOWN_PROJECT,
        PATH_NOT_ABSOLUTE,
        NOT_IN_WORK_TREE,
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

const UNKNOWN_PROJECT: ErrorCode = ErrorCode {
    variant: "UnknownProject",
    code: 1400,
    message: "No such project",
};

const PATH_NOT_ABSOLUTE: ErrorCode = ErrorCode {
    variant: "PathNotAbsolute",
    code: 1401,
    message: "Path is not absolute",
};

const NOT_IN_WORK_TREE: ErrorCode = ErrorCode {
    variant: "NotInWorkTree",
    code: 1402,
    message: "Path is not in a git working tree",
};

pub struct Remove;

impl Method for Remove {
    const NAME: &'static str = "repo.remove";
    const SUMMARY: Option<&'static str> = Some(
        "Removes a repo whose clones are all removed from its project, and returns what goes with it",
    );
    const DESCRIPTION: Option<&'static str> = Some(
        "Its rules, properties, decisions and scan go, and its name, path and remote are free again. The repo's own directory isn't touched, and what its clones used still counts.",
    );
    type Params = RemoveParams;
    type Result = Removed;
    type Error = RemoveError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveParams {
    /// The name of the project the repo is in.
    pub project: String,
    /// The name of the repo in its project.
    pub name: String,
    /// Whether to only return what would go and keep it all.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum RemoveError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("no repo {name} in project {project}")]
    UnknownRepo { project: String, name: String },
    /// Clones of the repo are still on the list, ended ones included.
    #[error("repo {name} of project {project} {}", still_has_clones(clones))]
    HasClones {
        project: String,
        name: String,
        /// Sorted.
        clones: Vec<Handle>,
    },
}

impl MethodError for RemoveError {
    const ERRORS: &'static [ErrorCode] = &[
        UNKNOWN_PROJECT,
        ErrorCode {
            variant: "UnknownRepo",
            code: 1407,
            message: "No such repo in the project",
        },
        ErrorCode {
            variant: "HasClones",
            code: 1408,
            message: "Repo still has clones",
        },
    ];
}

/// The host and path of a remote's URL, such as `github.com/Cloneyard/cloneyard` for its SSH and HTTPS forms alike, without the user, a token, the port or `.git`; `None` for a local path, a `file://` URL and any other form.
#[must_use]
pub fn normalize(url: &str) -> Option<String> {
    let (authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "ssh" | "git+ssh" | "ssh+git" | "git" | "http" | "https"
        ) {
            return None;
        }
        rest.split_once('/')?
    } else {
        // scp-like, as git reads it: a colon before any slash.
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        (authority, path)
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    let path = path.trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{}/{path}", host.to_ascii_lowercase()))
}

pub struct Scan;

impl Method for Scan {
    const NAME: &'static str = "repo.scan";
    const SUMMARY: Option<&'static str> = Some("Scans the git repo at a path and keeps the result");
    const DESCRIPTION: Option<&'static str> = Some(
        "Reads the repo's last commit and its history through git, without running anything from the repo or reading its working tree. The scan is kept under the repo's remote, or with the repo when it is in a project and has none, and replaces the one kept before.",
    );
    type Params = ScanParams;
    type Result = ScanResult;
    type Error = ScanError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScanParams {
    /// An absolute path in the repo's working tree, such as its top level or a directory inside it.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum ScanError {
    #[error("{path} is not an absolute path")]
    PathNotAbsolute { path: String },
    #[error("{path} is not in a git working tree")]
    NotInWorkTree { path: String },
    /// A partial clone lacks blobs it would have to fetch, and a scan fetches nothing.
    #[error("{path} is a partial clone without the files of its commit")]
    FilesMissing { path: String },
}

impl MethodError for ScanError {
    const ERRORS: &'static [ErrorCode] = &[
        PATH_NOT_ABSOLUTE,
        NOT_IN_WORK_TREE,
        ErrorCode {
            variant: "FilesMissing",
            code: 1406,
            message: "Repo lacks files of its commit",
        },
    ];
}

/// What a scan read from a repo's last commit and its history, without running anything from the repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "RepoScanResult")]
pub struct ScanResult {
    /// When the scan ran, in milliseconds since the Unix epoch.
    pub at: i64,
    /// The remote the scan is kept under, or null when it is kept with its repo or not at all.
    pub remote: Option<String>,
    /// The commit the scan read, or null when the repo has none.
    pub head: Option<String>,
    /// The branch `HEAD` is on, or null when it is detached.
    pub branch: Option<String>,
    pub history: History,
    /// The manifests at the top level and one directory down, top level first.
    pub stack: Capped<Manifest>,
    /// The install, test, lint and build commands, by the file they come from.
    pub commands: Capped<RepoCommand>,
    pub ci: Ci,
    /// The source files per top-level directory, most lines first.
    pub code: Capped<CodeDir>,
    pub licence: Option<Licence>,
    /// The Markdown files outside dot-directories: those at the top level, then those in `docs/`, then the rest, each by path.
    pub docs: Capped<Doc>,
    /// Which of `CLAUDE.md`, `AGENTS.md` and `.claude/` the commit has at its top level.
    pub agent_files: Vec<String>,
}

/// The commits reachable from `HEAD`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct History {
    pub commits: u64,
    /// The earliest author date, in milliseconds since the Unix epoch, or null without commits.
    pub first_commit_at: Option<i64>,
    /// The distinct author emails, lowercased.
    pub authors: u64,
    /// Whether the repo is shallow, so its history is cut short.
    pub shallow: bool,
}

/// The first items of a list, with how many more it has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "Capped_{T}")]
pub struct Capped<T> {
    pub items: Vec<T>,
    /// The items left out.
    pub more: u64,
}

impl<T> Default for Capped<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            more: 0,
        }
    }
}

/// A manifest of a language's package manager, such as `Cargo.toml` or `package.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Manifest {
    pub path: String,
    /// `Rust`, `PHP`, `JavaScript`, `Go` or `Python`.
    pub language: String,
    /// What the manifest asks of its language, as it writes it, such as `1.85`, `edition 2024`, `^8.2`, `node >=20` or `>=3.11`.
    pub version: Option<String>,
    /// The members of a workspace, as its manifest writes them, such as `crates/*`.
    pub members: Capped<String>,
    /// The names of its direct dependencies, without dev ones, path ones, `php` and `ext-*`, sorted.
    pub dependencies: Capped<String>,
}

/// A command of a repo, from the tool its manifest belongs to or from a script, recipe or target that names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RepoCommand {
    pub kind: CommandKind,
    /// As you would type it, such as `cargo test` or `npm run lint`.
    pub command: String,
    /// The file the command comes from, such as `Cargo.toml` or `Makefile`.
    pub source: String,
    /// The script, recipe or target of the repo's own that the command runs, such as `lint` for `npm run lint` or `make lint`, or null for a command of the file's tool, such as `cargo test` or `composer install`.
    #[serde(default)]
    pub script: Option<String>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum CommandKind {
    Install,
    Test,
    Lint,
    Build,
}

/// The CI of a repo: its GitHub-style workflows, and the files of other CI services by name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Ci {
    /// In `.github/workflows/`, `.forgejo/workflows/` and `.gitea/workflows/`, by path.
    pub workflows: Capped<Workflow>,
    /// The first line of the `run` of each step of every workflow, without repeats, cut to 80 characters.
    pub runs: Capped<String>,
    /// The files of other CI services, such as `.gitlab-ci.yml` or `Jenkinsfile`.
    pub other: Vec<String>,
}

/// A GitHub-style workflow; one that doesn't parse gives its path only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Workflow {
    pub path: String,
    pub name: Option<String>,
    /// The events of its `on`, such as `push`.
    pub events: Vec<String>,
    /// The ids of its jobs.
    pub jobs: Capped<String>,
}

/// The source files in one top-level directory of a repo, or at its top level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeDir {
    /// The directory, or `.` for the files at the top level.
    pub dir: String,
    /// Their lines that aren't blank.
    pub lines: u64,
    pub files: u64,
}

/// The licence of a repo, from the `license` field of a top-level manifest or else from a licence file there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Licence {
    /// As the manifest writes it, such as `AGPL-3.0-only`, or the SPDX id of a licence file's text, or null for a text the scan doesn't know.
    pub id: Option<String>,
    /// The file it comes from, such as `Cargo.toml` or `LICENSE`.
    pub file: String,
}

/// A Markdown file of a repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Doc {
    pub path: String,
    /// The `title` of its front matter, or else its first `#` heading, cut to 40 characters.
    pub title: Option<String>,
    /// Its `##` headings outside code blocks, cut to 40 characters; none for a changelog.
    pub headings: Capped<String>,
}
