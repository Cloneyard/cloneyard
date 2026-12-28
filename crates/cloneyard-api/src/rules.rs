use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::layer::{LayerKind, REPO_WITHOUT_PROJECT};
use crate::{ErrorCode, Method, MethodError};

pub struct Show;

impl Method for Show {
    const NAME: &'static str = "rules.show";
    const SUMMARY: Option<&'static str> =
        Some("Shows the briefing of a project's or a repo's clones");
    const DESCRIPTION: Option<&'static str> = Some(
        "Without params it shows the profile's rules alone, with a project the project's on top of them, and with a project and one of its repos all three layers, after a section with the repo's commands from its properties and before the project's decisions and the last handoff left in the repo.",
    );
    type Params = ShowParams;
    type Result = Briefing;
    type Error = LayerError;
}

/// The layers to show: the profile's, a project's on top of it, and a repo's on top of both.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "ShowFields")]
pub struct ShowParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

// Its own type, as serde refuses a repo without its project only through `try_from`.
#[derive(Deserialize, JsonSchema)]
struct ShowFields {
    /// The name of a project, whose layer goes on top of the profile's.
    project: Option<String>,
    /// The name of one of the project's repos, whose layer goes on top of the project's.
    repo: Option<String>,
}

impl TryFrom<ShowFields> for ShowParams {
    type Error = &'static str;

    fn try_from(fields: ShowFields) -> Result<Self, Self::Error> {
        let ShowFields { project, repo } = fields;
        if project.is_none() && repo.is_some() {
            return Err(REPO_WITHOUT_PROJECT);
        }
        Ok(Self { project, repo })
    }
}

pub struct Set;

impl Method for Set {
    const NAME: &'static str = "rules.set";
    const SUMMARY: Option<&'static str> =
        Some("Sets the rules of the profile, a project or a repo");
    const DESCRIPTION: Option<&'static str> = Some(
        "Returns the briefing that rules.show gives for the same project and repo, with the new size.",
    );
    type Params = SetParams;
    type Result = Briefing;
    type Error = LayerError;
}

/// The layer to set, the profile's unless a project or a repo in it is named, and its rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "SetFields")]
pub struct SetParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub text: String,
}

#[derive(Deserialize, JsonSchema)]
struct SetFields {
    /// The name of the project whose rules to set, instead of the profile's.
    project: Option<String>,
    /// The name of the project's repo whose rules to set, instead of the project's.
    repo: Option<String>,
    /// The rules, kept as they are apart from blank lines at their start and end; an empty text leaves the layer without rules.
    text: String,
}

impl TryFrom<SetFields> for SetParams {
    type Error = &'static str;

    fn try_from(fields: SetFields) -> Result<Self, Self::Error> {
        let SetFields {
            project,
            repo,
            text,
        } = fields;
        if project.is_none() && repo.is_some() {
            return Err(REPO_WITHOUT_PROJECT);
        }
        Ok(Self {
            project,
            repo,
            text,
        })
    }
}

/// The text a clone starts with, compiled from its repo's commands, the rules of its layers, its project's decisions and the last handoff, and its size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Briefing {
    /// The repo's commands that its properties set and the file with its last scan, when a repo is asked for, then the rules of the layers that have any, each under a heading that names it, then, for a repo, the decisions that hold for it and how to add one, and the last handoff left in it; empty when there is none of them.
    pub text: String,
    /// The size of the section with the repo's commands in tokens, or 0 without one.
    pub commands: u64,
    /// The size of the section that names the file with the repo's last scan in tokens, or 0 without one.
    pub scan: u64,
    /// The size of the section with the decisions in tokens, or 0 when no repo is asked for; it shares a limit of its own with the handoff, so neither counts in `tokens` or against the budget.
    pub decisions: u64,
    /// The size of the section with the handoff in tokens, or 0 without one.
    pub handoff: u64,
    /// Every layer asked for, also one without rules, from the profile's to the repo's.
    pub layers: Vec<Layer>,
    /// The size of the text without the decisions and the handoff in tokens, its bytes divided by 4 and rounded up.
    pub tokens: u64,
    /// The tokens a briefing should keep to; a longer one still reaches its clones whole.
    pub budget: u64,
}

/// The rules of the profile, a project or a repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Layer {
    pub kind: LayerKind,
    /// The name of the project or the repo, or null for the profile.
    pub name: Option<String>,
    /// The rules, or empty when the layer has none.
    pub text: String,
    /// The size of the rules in tokens, their bytes divided by 4 and rounded up.
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum LayerError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("no repo {name} in project {project}")]
    UnknownRepo { project: String, name: String },
}

impl MethodError for LayerError {
    // rules.* has the codes 1500 to 1599.
    const ERRORS: &'static [ErrorCode] = &[
        ErrorCode {
            variant: "UnknownProject",
            code: 1500,
            message: "No such project",
        },
        ErrorCode {
            variant: "UnknownRepo",
            code: 1501,
            message: "No such repo in the project",
        },
    ];
}
