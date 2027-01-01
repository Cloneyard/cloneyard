use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::layer::{LayerKind, REPO_WITHOUT_PROJECT};
use crate::{ErrorCode, Method, MethodError};

pub struct Show;

impl Method for Show {
    const NAME: &'static str = "property.show";
    const SUMMARY: Option<&'static str> =
        Some("Shows the properties of the profile, a project or a repo");
    const DESCRIPTION: Option<&'static str> = Some(
        "Without params it resolves the profile's properties alone, with a project the project's on top of them, and with a project and one of its repos all three layers. A property the daemon can't read is left out.",
    );
    type Params = ShowParams;
    type Result = Properties;
    type Error = ShowError;
}

/// The layers to resolve: the profile's, a project's on top of it, and a repo's on top of both.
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum ShowError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("no repo {name} in project {project}")]
    UnknownRepo { project: String, name: String },
}

impl MethodError for ShowError {
    // property.* has the codes 1600 to 1699.
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_PROJECT, UNKNOWN_REPO];
}

pub struct Set;

impl Method for Set {
    const NAME: &'static str = "property.set";
    const SUMMARY: Option<&'static str> =
        Some("Sets a property of the profile, a project or a repo");
    const DESCRIPTION: Option<&'static str> = Some(
        "Checks the value against its key's type, then returns every property as property.show gives it for the same project and repo.",
    );
    type Params = SetParams;
    type Result = Properties;
    type Error = SetError;
}

/// The layer to set, the profile's unless a project or a repo in it is named, the key and its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "SetFields")]
pub struct SetParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub key: String,
    pub value: Value,
}

// Its own type, as serde refuses a repo without its project only through `try_from`.
#[derive(Deserialize, JsonSchema)]
struct SetFields {
    /// The name of the project whose property to set, instead of the profile's.
    project: Option<String>,
    /// The name of the project's repo whose property to set, instead of the project's.
    repo: Option<String>,
    /// The name of the property, one of `PropertyKey`; any other fails as `UnknownKey`.
    key: String,
    value: Value,
}

impl TryFrom<SetFields> for SetParams {
    type Error = &'static str;

    fn try_from(fields: SetFields) -> Result<Self, Self::Error> {
        let SetFields {
            project,
            repo,
            key,
            value,
        } = fields;
        if project.is_none() && repo.is_some() {
            return Err(REPO_WITHOUT_PROJECT);
        }
        Ok(Self {
            project,
            repo,
            key,
            value,
        })
    }
}

pub struct Unset;

impl Method for Unset {
    const NAME: &'static str = "property.unset";
    const SUMMARY: Option<&'static str> =
        Some("Removes a property from the profile, a project or a repo");
    const DESCRIPTION: Option<&'static str> = Some(
        "A key the layer doesn't set changes nothing. Returns every property as property.show gives it for the same project and repo, which shows what the key falls back to.",
    );
    type Params = UnsetParams;
    type Result = Properties;
    type Error = UnsetError;
}

/// The layer to remove the key from, the profile's unless a project or a repo in it is named, and the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "UnsetFields")]
pub struct UnsetParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub key: String,
}

#[derive(Deserialize, JsonSchema)]
struct UnsetFields {
    /// The name of the project whose property to remove, instead of the profile's.
    project: Option<String>,
    /// The name of the project's repo whose property to remove, instead of the project's.
    repo: Option<String>,
    /// The name of the property, one of `PropertyKey`; any other fails as `UnknownKey`.
    key: String,
}

impl TryFrom<UnsetFields> for UnsetParams {
    type Error = &'static str;

    fn try_from(fields: UnsetFields) -> Result<Self, Self::Error> {
        let UnsetFields { project, repo, key } = fields;
        if project.is_none() && repo.is_some() {
            return Err(REPO_WITHOUT_PROJECT);
        }
        Ok(Self { project, repo, key })
    }
}

pub struct Propose;

impl Method for Propose {
    const NAME: &'static str = "property.propose";
    const SUMMARY: Option<&'static str> =
        Some("Proposes the properties of a repo from its last scan");
    const DESCRIPTION: Option<&'static str> = Some(
        "Proposes the commands of the repo's last scan and the branch its clones would start from, for each of install, test, lint, build and branch that no layer sets: the repo's, its project's or the profile's. It sets nothing.",
    );
    type Params = ProposeParams;
    type Result = Proposals;
    type Error = ProposeError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProposeParams {
    /// The name of the project the repo is in.
    pub project: String,
    /// The name of the repo in its project.
    pub repo: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum ProposeError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("no repo {name} in project {project}")]
    UnknownRepo { project: String, name: String },
    #[error("repo {repo} of project {project} has no scan")]
    NotScanned { project: String, repo: String },
}

impl MethodError for ProposeError {
    const ERRORS: &'static [ErrorCode] = &[
        UNKNOWN_PROJECT,
        UNKNOWN_REPO,
        ErrorCode {
            variant: "NotScanned",
            code: 1606,
            message: "Repo has no scan",
        },
    ];
}

/// What a repo's last scan proposes for the keys no layer sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Proposals {
    /// One per key with a value to propose, in the order of `PropertyKey`.
    pub proposals: Vec<Proposal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "PropertyProposal")]
pub struct Proposal {
    pub key: Key,
    /// The value proposed: the first candidate, or for `install` the installs of several manifests joined with ` && `.
    pub value: String,
    /// Every value found for the key, the best first.
    pub candidates: Vec<Candidate>,
}

/// A value found for a key, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "PropertyCandidate")]
pub struct Candidate {
    /// As it would be set, such as `npm install`, or `cd web && npm install` for a manifest in `web/`.
    pub value: String,
    /// What the value comes from: the file of a command, such as `web/package.json`, or `origin/HEAD` and `HEAD` for a branch.
    pub source: String,
}

/// Every property, as the layers asked for resolve it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Properties {
    /// Every key, in the order of `PropertyKey`, also one that no layer sets.
    pub properties: Vec<Property>,
}

/// The value of a key that the last layer setting it gives, and that layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Property {
    pub key: Key,
    /// The value, or null when no layer sets the key.
    pub value: Option<Value>,
    /// The layer the value comes from, or null when no layer sets the key.
    pub source: Option<Source>,
}

/// The layer a property's value comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "PropertySource")]
pub struct Source {
    pub kind: LayerKind,
    /// The name of the project or the repo, or null for the profile.
    pub name: Option<String>,
}

/// The name of a property: what the clones of a repo, a project or every project use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "PropertyKey")]
pub enum Key {
    /// The command that installs the repo's dependencies, one line of text.
    Install,
    /// The command that runs the repo's tests, one line of text.
    Test,
    /// The command that lints the repo, one line of text.
    Lint,
    /// The command that builds the repo, one line of text.
    Build,
    /// The branch of the repo that a clone's branch starts from, local such as `main` or remote-tracking such as `origin/main`.
    Branch,
    /// The name of the account a clone runs on when `clone.run` names none; not on a repo.
    Account,
    /// The names of the accounts the project's clones may run on, one or more; only on a project.
    AllowedAccounts,
    /// `off` for clones whose commits and pull requests don't say that an agent made them, and `on` for what the repo's own settings say, or else the provider.
    Attribution,
}

impl Key {
    /// Every key, in the order the API lists them.
    pub const ALL: [Self; 8] = [
        Self::Install,
        Self::Test,
        Self::Lint,
        Self::Build,
        Self::Branch,
        Self::Account,
        Self::AllowedAccounts,
        Self::Attribution,
    ];

    /// The key as the API and the CLI name it, such as `allowed-accounts`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Test => "test",
            Self::Lint => "lint",
            Self::Build => "build",
            Self::Branch => "branch",
            Self::Account => "account",
            Self::AllowedAccounts => "allowed-accounts",
            Self::Attribution => "attribution",
        }
    }

    /// The layers that can set the key.
    #[must_use]
    pub fn layers(self) -> &'static [LayerKind] {
        match self {
            Self::Install
            | Self::Test
            | Self::Lint
            | Self::Build
            | Self::Branch
            | Self::Attribution => &[LayerKind::Profile, LayerKind::Project, LayerKind::Repo],
            Self::Account => &[LayerKind::Profile, LayerKind::Project],
            Self::AllowedAccounts => &[LayerKind::Project],
        }
    }

    /// Whether the key's value is a list.
    #[must_use]
    pub fn is_list(self) -> bool {
        self == Self::AllowedAccounts
    }

    /// What a value of the key has to be, as an error says it.
    #[must_use]
    pub fn expected(self) -> &'static str {
        match self {
            Self::Install | Self::Test | Self::Lint | Self::Build => "a command on one line",
            Self::Branch => "the name of a branch, such as main or origin/main",
            Self::Account => "the name of an account",
            Self::AllowedAccounts => "one or more names of accounts",
            Self::Attribution => "on or off",
        }
    }

    /// `value` as the key keeps it, a command without the whitespace around it and a list without its repeats, or `None` when it isn't a value of the key.
    #[must_use]
    pub fn check(self, value: Value) -> Option<Value> {
        match (self, value) {
            (Self::Install | Self::Test | Self::Lint | Self::Build, Value::Text(command)) => {
                let command = command.trim();
                (!command.is_empty() && !command.contains(['\n', '\r']))
                    .then(|| Value::Text(command.to_owned()))
            }
            (Self::Branch, Value::Text(branch)) => {
                is_branch(&branch).then_some(Value::Text(branch))
            }
            (Self::Account, Value::Text(name)) => (!name.is_empty()).then_some(Value::Text(name)),
            (Self::AllowedAccounts, Value::List(names)) => {
                let mut kept: Vec<String> = Vec::new();
                for name in names {
                    if name.is_empty() {
                        return None;
                    }
                    if !kept.contains(&name) {
                        kept.push(name);
                    }
                }
                (!kept.is_empty()).then_some(Value::List(kept))
            }
            (Self::Attribution, Value::Text(switch)) => {
                matches!(switch.as_str(), "on" | "off").then_some(Value::Text(switch))
            }
            _ => None,
        }
    }
}

/// Whether git takes `name` as the name of a branch, by the rules of `git check-ref-format --branch` that matter for a name typed by hand.
fn is_branch(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.ends_with(['/', '.'])
        && name.strip_suffix(".lock").is_none()
        && !name.contains("..")
        && !name.contains("@{")
        && !name.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no property {0}")]
pub struct InvalidKey(String);

impl FromStr for Key {
    type Err = InvalidKey;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|key| key.as_str() == text)
            .ok_or_else(|| InvalidKey(text.to_owned()))
    }
}

/// The value of a property: a text, or a list of texts for `allowed-accounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
#[schemars(rename = "PropertyValue")]
pub enum Value {
    Text(String),
    List(Vec<String>),
}

impl Value {
    /// The text, or the texts of the list.
    #[must_use]
    pub fn texts(&self) -> &[String] {
        match self {
            Self::Text(text) => std::slice::from_ref(text),
            Self::List(texts) => texts,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum SetError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("no repo {name} in project {project}")]
    UnknownRepo { project: String, name: String },
    #[error("no property {key}; the properties are {}", list(known))]
    UnknownKey {
        key: String,
        /// Every key there is.
        known: Vec<Key>,
    },
    #[error("{key} takes {expected}")]
    InvalidValue {
        key: Key,
        /// What a value of the key has to be.
        expected: String,
    },
    /// The key can't be set on the layer named, as `layers` says.
    #[error("{key} can't be set on {}, only on {}", on(*layer), on_any(layers))]
    WrongLayer {
        key: Key,
        layer: LayerKind,
        /// The layers that can set the key.
        layers: Vec<LayerKind>,
    },
    #[error("no account {name}")]
    UnknownAccount { name: String },
}

impl MethodError for SetError {
    const ERRORS: &'static [ErrorCode] = &[
        UNKNOWN_PROJECT,
        UNKNOWN_REPO,
        UNKNOWN_KEY,
        INVALID_VALUE,
        WRONG_LAYER,
        UNKNOWN_ACCOUNT,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum UnsetError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("no repo {name} in project {project}")]
    UnknownRepo { project: String, name: String },
    #[error("no property {key}; the properties are {}", list(known))]
    UnknownKey {
        key: String,
        /// Every key there is.
        known: Vec<Key>,
    },
}

impl MethodError for UnsetError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_PROJECT, UNKNOWN_REPO, UNKNOWN_KEY];
}

const UNKNOWN_PROJECT: ErrorCode = ErrorCode {
    variant: "UnknownProject",
    code: 1600,
    message: "No such project",
};

const UNKNOWN_REPO: ErrorCode = ErrorCode {
    variant: "UnknownRepo",
    code: 1601,
    message: "No such repo in the project",
};

const UNKNOWN_KEY: ErrorCode = ErrorCode {
    variant: "UnknownKey",
    code: 1602,
    message: "No such property",
};

const INVALID_VALUE: ErrorCode = ErrorCode {
    variant: "InvalidValue",
    code: 1603,
    message: "Invalid value for the property",
};

const WRONG_LAYER: ErrorCode = ErrorCode {
    variant: "WrongLayer",
    code: 1604,
    message: "Property can't be set on this layer",
};

const UNKNOWN_ACCOUNT: ErrorCode = ErrorCode {
    variant: "UnknownAccount",
    code: 1605,
    message: "No such account",
};

fn list(keys: &[Key]) -> String {
    let names: Vec<&str> = keys.iter().map(|key| key.as_str()).collect();
    names.join(", ")
}

fn on(layer: LayerKind) -> &'static str {
    match layer {
        LayerKind::Profile => "your profile",
        LayerKind::Project => "a project",
        LayerKind::Repo => "a repo",
    }
}

fn on_any(layers: &[LayerKind]) -> String {
    let names: Vec<&str> = layers.iter().map(|layer| on(*layer)).collect();
    match names.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => "none".to_owned(),
    }
}
