use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use ulid::Ulid;

use crate::clone::Handle;
use crate::{ErrorCode, Method, MethodError};

/// The most characters the text of a decision has.
pub const TEXT_LIMIT: u32 = 500;

pub struct Add;

impl Method for Add {
    const NAME: &'static str = "decision.add";
    const SUMMARY: Option<&'static str> =
        Some("Adds an accepted decision to a project, which its new clones start with");
    type Params = AddParams;
    type Result = Decision;
    type Error = AddError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddParams {
    /// The name of the project, which a node with one project can leave out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The name of the project's repo that the decision is about, or null for the whole project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// What was decided, kept as one line without control characters, of 1 to 500 characters.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum AddError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("no repo {name} in project {project}")]
    UnknownRepo { project: String, name: String },
    /// No project was named, and the node doesn't have exactly one.
    #[error("{}", unpicked(projects))]
    NoProject {
        /// The names of the node's projects, sorted.
        projects: Vec<String>,
    },
    #[error("{}", invalid_text(*characters, *limit))]
    InvalidText {
        /// How many characters the text has, 0 for a blank one.
        characters: u64,
        /// The most it can have.
        limit: u32,
    },
}

impl MethodError for AddError {
    // decision.* has the codes 1700 to 1799.
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_PROJECT, UNKNOWN_REPO, NO_PROJECT, INVALID_TEXT];
}

const UNKNOWN_PROJECT: ErrorCode = ErrorCode {
    variant: "UnknownProject",
    code: 1700,
    message: "No such project",
};

const UNKNOWN_REPO: ErrorCode = ErrorCode {
    variant: "UnknownRepo",
    code: 1701,
    message: "No such repo in the project",
};

const NO_PROJECT: ErrorCode = ErrorCode {
    variant: "NoProject",
    code: 1702,
    message: "No project named and not exactly one on this node",
};

const INVALID_TEXT: ErrorCode = ErrorCode {
    variant: "InvalidText",
    code: 1703,
    message: "Text of a decision is blank or too long",
};

fn unpicked(projects: &[String]) -> String {
    if projects.is_empty() {
        "this node has no project".to_owned()
    } else {
        format!(
            "this node has several projects, pick one: {}",
            projects.join(", ")
        )
    }
}

fn invalid_text(characters: u64, limit: u32) -> String {
    if characters == 0 {
        "a decision needs a text".to_owned()
    } else {
        format!("a decision has at most {limit} characters, and this one has {characters}")
    }
}

pub struct List;

impl Method for List {
    const NAME: &'static str = "decision.list";
    const SUMMARY: Option<&'static str> =
        Some("Returns the decisions of a project that hold, or all of them");
    type Params = ListParams;
    type Result = ListResult;
    type Error = ListError;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DecisionListParams")]
pub struct ListParams {
    /// The name of the project, which a node with one project can leave out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Whether to return the proposed, superseded and rejected ones too.
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DecisionListResult")]
pub struct ListResult {
    /// The name of the project.
    pub project: String,
    /// Sorted by number.
    pub decisions: Vec<Decision>,
    /// How many decisions of the project wait to be accepted or rejected, whether or not they are in the list.
    pub proposed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum ListError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    /// No project was named, and the node doesn't have exactly one.
    #[error("{}", unpicked(projects))]
    NoProject {
        /// The names of the node's projects, sorted.
        projects: Vec<String>,
    },
}

impl MethodError for ListError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_PROJECT, NO_PROJECT];
}

pub struct Accept;

impl Method for Accept {
    const NAME: &'static str = "decision.accept";
    const SUMMARY: Option<&'static str> =
        Some("Accepts a proposed decision, which ends the one it replaces");
    type Params = NumberParams;
    type Result = Decision;
    type Error = AcceptError;
}

/// A decision by its number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NumberParams {
    /// The name of the decision's project, which a node with one project can leave out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub number: Number,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum AcceptError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    /// No project was named, and the node doesn't have exactly one.
    #[error("{}", unpicked(projects))]
    NoProject {
        /// The names of the node's projects, sorted.
        projects: Vec<String>,
    },
    #[error("no decision {number} in project {project}")]
    UnknownDecision { project: String, number: Number },
    /// The decision is no longer proposed.
    #[error("{}", settled(*number, *status, *by))]
    Settled {
        number: Number,
        status: Status,
        /// The decision that holds in its place, or null when none does.
        by: Option<Number>,
    },
    /// Another decision holds already in place of the one that this one would replace.
    #[error("{}", replaced(*number, *replaces, *by))]
    Replaced {
        number: Number,
        /// The decision that both of them replace.
        replaces: Number,
        /// The one that holds in its place.
        by: Number,
    },
}

impl MethodError for AcceptError {
    const ERRORS: &'static [ErrorCode] = &[
        UNKNOWN_PROJECT,
        NO_PROJECT,
        UNKNOWN_DECISION,
        SETTLED,
        REPLACED,
    ];
}

const UNKNOWN_DECISION: ErrorCode = ErrorCode {
    variant: "UnknownDecision",
    code: 1704,
    message: "No such decision in the project",
};

const SETTLED: ErrorCode = ErrorCode {
    variant: "Settled",
    code: 1705,
    message: "Status of the decision doesn't allow it",
};

const REPLACED: ErrorCode = ErrorCode {
    variant: "Replaced",
    code: 1706,
    message: "Decision it replaces has been replaced already",
};

fn settled(number: Number, status: Status, by: Option<Number>) -> String {
    match by {
        Some(by) => format!("decision {number} is {status} already, by {by}"),
        None => format!("decision {number} is {status} already"),
    }
}

fn replaced(number: Number, replaces: Number, by: Number) -> String {
    format!(
        "decision {number} would replace {replaces}, which {by} has replaced already; \
         reject {number}, or supersede {by}"
    )
}

pub struct Reject;

impl Method for Reject {
    const NAME: &'static str = "decision.reject";
    const SUMMARY: Option<&'static str> =
        Some("Rejects a proposed decision, or ends one that holds");
    type Params = NumberParams;
    type Result = Decision;
    type Error = RejectError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum RejectError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    /// No project was named, and the node doesn't have exactly one.
    #[error("{}", unpicked(projects))]
    NoProject {
        /// The names of the node's projects, sorted.
        projects: Vec<String>,
    },
    #[error("no decision {number} in project {project}")]
    UnknownDecision { project: String, number: Number },
    /// The decision is rejected or superseded.
    #[error("{}", settled(*number, *status, *by))]
    Settled {
        number: Number,
        status: Status,
        /// The decision that holds in its place, or null when none does.
        by: Option<Number>,
    },
}

impl MethodError for RejectError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_PROJECT, NO_PROJECT, UNKNOWN_DECISION, SETTLED];
}

pub struct Supersede;

impl Method for Supersede {
    const NAME: &'static str = "decision.supersede";
    const SUMMARY: Option<&'static str> =
        Some("Adds an accepted decision in place of another, for the same repo, and returns it");
    type Params = SupersedeParams;
    type Result = Decision;
    type Error = SupersedeError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SupersedeParams {
    /// The name of the decision's project, which a node with one project can leave out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The decision to replace, which is accepted or proposed.
    pub number: Number,
    /// What was decided instead, kept as one line without control characters, of 1 to 500 characters.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum SupersedeError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    /// No project was named, and the node doesn't have exactly one.
    #[error("{}", unpicked(projects))]
    NoProject {
        /// The names of the node's projects, sorted.
        projects: Vec<String>,
    },
    #[error("{}", invalid_text(*characters, *limit))]
    InvalidText {
        /// How many characters the text has, 0 for a blank one.
        characters: u64,
        /// The most it can have.
        limit: u32,
    },
    #[error("no decision {number} in project {project}")]
    UnknownDecision { project: String, number: Number },
    /// The decision is rejected or superseded.
    #[error("{}", settled(*number, *status, *by))]
    Settled {
        number: Number,
        status: Status,
        /// The decision that holds in its place, or null when none does.
        by: Option<Number>,
    },
    /// The decision is a proposal, and another one holds already in place of the one it would replace.
    #[error("{}", replaced(*number, *replaces, *by))]
    Replaced {
        number: Number,
        /// The decision that both of them replace.
        replaces: Number,
        /// The one that holds in its place.
        by: Number,
    },
}

impl MethodError for SupersedeError {
    const ERRORS: &'static [ErrorCode] = &[
        UNKNOWN_PROJECT,
        NO_PROJECT,
        INVALID_TEXT,
        UNKNOWN_DECISION,
        SETTLED,
        REPLACED,
    ];
}

pub struct Search;

impl Method for Search {
    const NAME: &'static str = "decision.search";
    const SUMMARY: Option<&'static str> = Some(
        "Tries the failed searches for decisions in the sessions of a project's clones again and returns the clones whose sessions are still to be looked through",
    );
    type Params = SearchParams;
    type Result = SearchResult;
    type Error = ListError;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DecisionSearchParams")]
pub struct SearchParams {
    /// The name of the project, which a node with one project can leave out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DecisionSearchResult")]
pub struct SearchResult {
    /// The name of the project.
    pub project: String,
    /// Sorted by the clone's handle.
    pub due: Vec<Unsearched>,
}

/// A clone with a session that is still to be looked through for decisions, which happens once its handoff is written and no clone of its account is in a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Unsearched {
    pub clone: Handle,
    /// Why the last search failed, or null when none did.
    pub reason: Option<String>,
}

/// Something settled in a project, for its later clones to keep to instead of settling it again; its text never changes, only its status does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Decision {
    #[schemars(schema_with = "crate::ulid_schema")]
    pub id: Ulid,
    pub number: Number,
    /// The name of the project.
    pub project: String,
    /// The name of the repo it is about, or null for the whole project.
    pub repo: Option<String>,
    /// One line without control characters.
    pub text: String,
    /// Your own words that Cloneyard found it in when it looked through the session, on one line without control characters, or null when you added it or the clone proposed it.
    pub said: Option<String>,
    pub status: Status,
    /// The clone that proposed it or had the session it was found in, or null when you added it.
    pub clone: Option<Handle>,
    /// The provider's id of the session that clone was in, or null when you added it.
    pub session: Option<String>,
    /// When it was added or proposed, or when the session it was found in ended or was compacted, in milliseconds since the Unix epoch.
    pub at: i64,
    /// The decision it replaces, or would once it is accepted, or null when it replaces none.
    pub supersedes: Option<Number>,
    /// The decision that replaced it, or null when none did or that one was rejected since.
    pub superseded_by: Option<Number>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DecisionStatus")]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// A clone proposed it or it was found in a session, and it holds once you accept it.
    Proposed,
    /// It holds.
    Accepted,
    /// Another one replaced it.
    Superseded,
    /// You turned the proposal down, or ended the decision without another in its place.
    Rejected,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Proposed => "proposed",
            Self::Accepted => "accepted",
            Self::Superseded => "superseded",
            Self::Rejected => "rejected",
        })
    }
}

/// A decision's number in its project on this node, such as `D-3`; another project or node can give out the same one, so only the id identifies a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Number(u32);

impl Number {
    #[must_use]
    pub fn new(number: u32) -> Self {
        Self(number)
    }

    #[must_use]
    pub fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&format!("D-{}", self.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid decision {0:?}: a decision is D- and a number, such as D-3")]
pub struct InvalidNumber(String);

/// Reads `D-3`, and also `d-3`, as people type it.
impl FromStr for Number {
    type Err = InvalidNumber;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.strip_prefix("D-")
            .or_else(|| text.strip_prefix("d-"))
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse().ok())
            .map(Self)
            .ok_or_else(|| InvalidNumber(text.to_owned()))
    }
}

impl Serialize for Number {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Number {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Cow::<str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Number {
    fn schema_name() -> Cow<'static, str> {
        "DecisionNumber".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "A decision's number in its project on this node, such as `D-3`.",
            "type": "string",
            "pattern": "^D-[0-9]+$",
        })
    }
}
