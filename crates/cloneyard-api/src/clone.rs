use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use ulid::Ulid;

use crate::{ErrorCode, Method, MethodError, NoError, handoff};

pub struct Run;

impl Method for Run {
    const NAME: &'static str = "clone.run";
    const SUMMARY: Option<&'static str> =
        Some("Starts a clone on an account, in a checkout of a project's repo");
    type Params = RunParams;
    type Result = Clone;
    type Error = RunError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunParams {
    /// The name of the project whose repo the clone gets a checkout of.
    pub project: String,
    /// The name of that repo in the project, which a project with one repo on this node can leave out.
    pub repo: Option<String>,
    /// The name of the account the clone runs on, or null for the project's default: the `account` property of the project or the profile.
    pub account: Option<String>,
    #[serde(default)]
    pub mode: Mode,
    /// The first message to the clone, which a headless one needs.
    pub prompt: Option<String>,
    /// The clone of the project whose last handoff to start from, whatever its repo, or null for the last one left in the repo.
    pub from: Option<Handle>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum RunError {
    #[error("no project {name}")]
    UnknownProject { name: String },
    #[error("no account {name}")]
    UnknownAccount { name: String },
    /// The kernel has no Landlock, and the node's settings in `config` don't say `unsandboxed = true`.
    #[error(
        "this kernel has no Landlock, so clones can't run in the sandbox; \
         set unsandboxed = true in {config} to run them without it"
    )]
    NoSandbox { config: String },
    /// A headless clone starts from its prompt, so it can't do without one.
    #[error("a {mode} clone needs a prompt")]
    NoPrompt { mode: Mode },
    #[error("project {project} has no repo on this node")]
    NoRepo { project: String },
    #[error("no repo {name} in project {project}")]
    UnknownRepo { project: String, name: String },
    /// A clone has a checkout of one repo, so it needs a name in a project with several.
    #[error("project {project} has several repos, pick one: {}", repos.join(", "))]
    SeveralRepos {
        project: String,
        /// The names of the project's repos on this node, sorted.
        repos: Vec<String>,
    },
    /// No account was named, and neither the project nor the profile has an `account` property.
    #[error(
        "project {project} has no default account; name one, \
         or set the account property of the project or your profile"
    )]
    NoAccount { project: String },
    /// The project's `allowed-accounts` property doesn't name the account, whether it was named or is the default one.
    #[error("project {project} doesn't allow account {account}; it allows {}", allowed.join(", "))]
    AccountNotAllowed {
        project: String,
        account: String,
        /// The accounts the project allows, as its property lists them.
        allowed: Vec<String>,
    },
    /// The repo has neither a local nor a remote-tracking branch of the name its `branch` property gives, so the clone's branch has nothing to start from.
    #[error("repo {repo} has no branch {branch}, which its branch property names")]
    NoBranch { repo: String, branch: String },
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
    /// No session of the clone to start from ended or was compacted yet, or nothing happened in them.
    #[error("clone {handle} has no handoff; it gets one when its session ends or compacts")]
    NoHandoff { handle: Handle },
    /// The handoff to start from could not be written, or wasn't in time.
    #[error("the handoff of clone {handle} failed: {reason}")]
    HandoffFailed { handle: Handle, reason: String },
    /// The clone to start from belongs to another project.
    #[error("clone {handle} is in project {clone_project}, not {project}")]
    OtherProject {
        handle: Handle,
        /// The project that clone is in.
        clone_project: String,
        project: String,
    },
}

impl MethodError for RunError {
    // clone.* has the codes 1200 to 1299.
    const ERRORS: &'static [ErrorCode] = &[
        UNKNOWN_PROJECT,
        UNKNOWN_ACCOUNT,
        NO_SANDBOX,
        NO_PROMPT,
        NO_REPO,
        UNKNOWN_REPO,
        SEVERAL_REPOS,
        NO_ACCOUNT,
        ACCOUNT_NOT_ALLOWED,
        NO_BRANCH,
        UNKNOWN_CLONE,
        NO_HANDOFF,
        HANDOFF_FAILED,
        OTHER_PROJECT,
    ];
}

const UNKNOWN_PROJECT: ErrorCode = ErrorCode {
    variant: "UnknownProject",
    code: 1200,
    message: "No such project",
};

const UNKNOWN_ACCOUNT: ErrorCode = ErrorCode {
    variant: "UnknownAccount",
    code: 1201,
    message: "No such account",
};

const UNKNOWN_CLONE: ErrorCode = ErrorCode {
    variant: "UnknownClone",
    code: 1202,
    message: "No such clone",
};

const NOT_RUNNING: ErrorCode = ErrorCode {
    variant: "NotRunning",
    code: 1203,
    message: "Clone is not running",
};

const NO_SANDBOX: ErrorCode = ErrorCode {
    variant: "NoSandbox",
    code: 1204,
    message: "No sandbox for clones on this node",
};

const BUSY: ErrorCode = ErrorCode {
    variant: "Busy",
    code: 1205,
    message: "Clone is in a turn",
};

const ENDED: ErrorCode = ErrorCode {
    variant: "Ended",
    code: 1206,
    message: "Clone has ended",
};

const NO_PROMPT: ErrorCode = ErrorCode {
    variant: "NoPrompt",
    code: 1207,
    message: "No prompt for a headless clone",
};

const NOT_INTERACTIVE: ErrorCode = ErrorCode {
    variant: "NotInteractive",
    code: 1208,
    message: "Clone is not interactive",
};

const NOT_STARTED: ErrorCode = ErrorCode {
    variant: "NotStarted",
    code: 1209,
    message: "Clone did not start again",
};

const NO_REPO: ErrorCode = ErrorCode {
    variant: "NoRepo",
    code: 1210,
    message: "Project has no repo on this node",
};

const UNKNOWN_REPO: ErrorCode = ErrorCode {
    variant: "UnknownRepo",
    code: 1211,
    message: "No such repo in the project",
};

const SEVERAL_REPOS: ErrorCode = ErrorCode {
    variant: "SeveralRepos",
    code: 1212,
    message: "Project has several repos",
};

const NO_ACCOUNT: ErrorCode = ErrorCode {
    variant: "NoAccount",
    code: 1213,
    message: "No account named and no default one",
};

const ACCOUNT_NOT_ALLOWED: ErrorCode = ErrorCode {
    variant: "AccountNotAllowed",
    code: 1214,
    message: "Project doesn't allow the account",
};

const NO_BRANCH: ErrorCode = ErrorCode {
    variant: "NoBranch",
    code: 1215,
    message: "Repo has no such branch",
};

const NO_HANDOFF: ErrorCode = ErrorCode {
    variant: "NoHandoff",
    code: 1216,
    message: "Clone has no handoff",
};

const HANDOFF_FAILED: ErrorCode = ErrorCode {
    variant: "HandoffFailed",
    code: 1217,
    message: "Handoff of the clone failed",
};

const OTHER_PROJECT: ErrorCode = ErrorCode {
    variant: "OtherProject",
    code: 1218,
    message: "Clone is in another project",
};

const NOT_ENDED: ErrorCode = ErrorCode {
    variant: "NotEnded",
    code: 1219,
    message: "Clone hasn't ended",
};

const UNSAVED: ErrorCode = ErrorCode {
    variant: "Unsaved",
    code: 1220,
    message: "Clone has work that is nowhere else",
};

const UNCHECKED: ErrorCode = ErrorCode {
    variant: "Unchecked",
    code: 1221,
    message: "Cannot tell whether the clone has work that is nowhere else",
};

pub struct List;

impl Method for List {
    const NAME: &'static str = "clone.list";
    const SUMMARY: Option<&'static str> = Some("Returns the clones on this node");
    type Params = ();
    type Result = ListResult;
    type Error = NoError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "CloneListResult")]
pub struct ListResult {
    /// Sorted by handle.
    pub clones: Vec<Clone>,
}

pub struct Show;

impl Method for Show {
    const NAME: &'static str = "clone.show";
    const SUMMARY: Option<&'static str> = Some("Returns a clone by its handle");
    type Params = HandleParams;
    type Result = Clone;
    type Error = ShowError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HandleParams {
    pub handle: Handle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum ShowError {
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
}

impl MethodError for ShowError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_CLONE];
}

pub struct Send;

impl Method for Send {
    const NAME: &'static str = "clone.send";
    const SUMMARY: Option<&'static str> = Some(
        "Sends a clone its next message, which starts a turn, and returns the clone as it starts",
    );
    type Params = SendParams;
    type Result = Clone;
    type Error = SendError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SendParams {
    pub handle: Handle,
    /// The next message to the clone.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum SendError {
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
    /// The clone is `working` or `blocked`, and no message waits in a queue.
    #[error("clone {handle} is {state}, so it takes a message only once its turn has ended")]
    Busy { handle: Handle, state: State },
    /// The clone is `stopped` or `done`.
    #[error("clone {handle} is {state}, so it takes no more messages")]
    Ended { handle: Handle, state: State },
}

impl MethodError for SendError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_CLONE, BUSY, ENDED];
}

pub struct Stop;

impl Method for Stop {
    const NAME: &'static str = "clone.stop";
    const SUMMARY: Option<&'static str> = Some(
        "Ends a clone for good, with its process when it has one, and returns the clone once it is stopped",
    );
    type Params = HandleParams;
    type Result = Clone;
    type Error = StopError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum StopError {
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
    /// The clone is `stopped` or `done` already.
    #[error("clone {handle} is {state}, not running")]
    NotRunning { handle: Handle, state: State },
}

impl MethodError for StopError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_CLONE, NOT_RUNNING];
}

pub struct Remove;

impl Method for Remove {
    const NAME: &'static str = "clone.remove";
    const SUMMARY: Option<&'static str> = Some(
        "Deletes the files of a clone that has ended and takes it off the list; its usage, handoffs and decisions stay",
    );
    type Params = RemoveParams;
    type Result = ();
    type Error = RemoveError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveParams {
    pub handle: Handle,
    /// Whether to remove the clone also when its checkout has work that is nowhere else.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum RemoveError {
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
    /// The clone is neither `stopped` nor `done`, so it still takes a message.
    #[error("clone {handle} is {state}; end it first with cy clone stop {handle}")]
    NotEnded { handle: Handle, state: State },
    /// The checkout has commits that are neither in the repo nor pushed to a remote, or files that are changed or new.
    #[error("clone {handle} has {}", unsaved(*commits, *files, names))]
    Unsaved {
        handle: Handle,
        commits: u64,
        /// How many files are changed or new, a new directory counting as one.
        files: u64,
        /// The first of those files.
        names: Vec<String>,
    },
    #[error(
        "cannot tell whether clone {handle} has work that is nowhere else: {reason}; \
         --force removes it anyway"
    )]
    Unchecked { handle: Handle, reason: String },
}

impl MethodError for RemoveError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_CLONE, NOT_ENDED, UNSAVED, UNCHECKED];
}

fn unsaved(commits: u64, files: u64, names: &[String]) -> String {
    let count = |count: u64, what: &str| match count {
        0 => None,
        1 => Some(format!("1 {what}")),
        _ => Some(format!("{count} {what}s")),
    };
    let work: Vec<String> = [count(commits, "commit"), count(files, "file")]
        .into_iter()
        .flatten()
        .collect();
    let (are, them) = if commits.saturating_add(files) == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    let more = files.saturating_sub(names.len() as u64);
    let list = match (names.join(", "), more) {
        (first, _) if first.is_empty() => String::new(),
        (first, 0) => format!(" ({first})"),
        (first, more) => format!(" ({first} and {more} more)"),
    };
    format!(
        "{} that {are} nowhere else{list}; --force removes {them} too",
        work.join(" and ")
    )
}

pub struct Attach;

impl Method for Attach {
    const NAME: &'static str = "clone.attach";
    const SUMMARY: Option<&'static str> = Some(
        "Attaches a terminal of the given size to an interactive clone, which starts again on its last session when it has no process",
    );
    const DESCRIPTION: Option<&'static str> = Some(
        "After the response the connection carries the raw bytes of the clone's terminal both ways, until either side closes it.",
    );
    type Params = TerminalParams;
    type Result = Clone;
    type Error = AttachError;
}

/// A clone and the size of the terminal that shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalParams {
    pub handle: Handle,
    /// The width, in characters.
    pub cols: u16,
    /// The height, in lines.
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum AttachError {
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
    /// The clone is headless, so it has no terminal.
    #[error("clone {handle} is headless, so it has no terminal")]
    NotInteractive { handle: Handle },
    /// The clone is `stopped` or `done`.
    #[error("clone {handle} is {state}, so it runs no more")]
    Ended { handle: Handle, state: State },
    /// The clone had no process and didn't start again, so it is `error` with `reason`.
    #[error("clone {handle} did not start again: {reason}")]
    NotStarted { handle: Handle, reason: String },
}

impl MethodError for AttachError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_CLONE, NOT_INTERACTIVE, ENDED, NOT_STARTED];
}

pub struct Resize;

impl Method for Resize {
    const NAME: &'static str = "clone.resize";
    const SUMMARY: Option<&'static str> = Some(
        "Gives the terminal of an interactive clone a new size, as the size of an attached one changes",
    );
    type Params = TerminalParams;
    type Result = ();
    type Error = ResizeError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum ResizeError {
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
    /// The clone is headless, so it has no terminal.
    #[error("clone {handle} is headless, so it has no terminal")]
    NotInteractive { handle: Handle },
    /// The clone is `stopped` or `done`.
    #[error("clone {handle} is {state}, so it runs no more")]
    Ended { handle: Handle, state: State },
    /// The daemon runs no process for the clone, so it has no terminal until it starts again.
    #[error("clone {handle} has no terminal while it runs no process")]
    NotRunning { handle: Handle, state: State },
}

impl MethodError for ResizeError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_CLONE, NOT_INTERACTIVE, ENDED, NOT_RUNNING];
}

pub struct Events;

impl Method for Events {
    const NAME: &'static str = "clone.events";
    const SUMMARY: Option<&'static str> = Some("Returns a clone's last hook events, oldest first");
    type Params = EventsParams;
    type Result = EventsResult;
    type Error = EventsError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsParams {
    pub handle: Handle,
    /// How many of the newest events to return.
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "CloneEventsResult")]
pub struct EventsResult {
    /// Oldest first.
    pub events: Vec<HookEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum EventsError {
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
}

impl MethodError for EventsError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_CLONE];
}

/// What one hook of a clone's provider reported, such as a tool call or the end of a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookEvent {
    #[schemars(schema_with = "crate::ulid_schema")]
    pub id: Ulid,
    /// When the hook ran, in milliseconds since the Unix epoch.
    pub at: i64,
    /// The provider's id of the session it ran in.
    pub session: String,
    /// The provider's name of the hook, such as `PreToolUse`.
    pub hook: String,
    /// The tool of a tool hook, such as `Bash`.
    pub tool: Option<String>,
}

pub struct Handoff;

impl Method for Handoff {
    const NAME: &'static str = "clone.handoff";
    const SUMMARY: Option<&'static str> =
        Some("Returns what a clone's last session left for the next one in the repo");
    type Params = HandleParams;
    type Result = HandoffResult;
    type Error = HandoffError;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "CloneHandoffResult")]
pub struct HandoffResult {
    /// The clone's last handoff, or null when it has none: no session of it ended or was compacted yet, or nothing happened in them.
    pub handoff: Option<handoff::Handoff>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
pub enum HandoffError {
    #[error("no clone {handle}")]
    UnknownClone { handle: Handle },
}

impl MethodError for HandoffError {
    const ERRORS: &'static [ErrorCode] = &[UNKNOWN_CLONE];
}

/// A coding agent that Cloneyard runs on an account, in a checkout of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Clone {
    #[schemars(schema_with = "crate::ulid_schema")]
    pub id: Ulid,
    pub handle: Handle,
    /// The name of the project whose repo the checkout is of.
    pub project: String,
    /// The name of the repo the checkout is of.
    pub repo: String,
    /// The name of the account the clone runs on.
    pub account: String,
    pub mode: Mode,
    pub state: State,
    /// Why the clone is `error`, or null in any other state.
    pub reason: Option<String>,
    /// The branch of the checkout, which is the clone's own.
    pub branch: String,
    /// The path of the checkout on this node.
    pub checkout: String,
    /// Whether the clone runs without the sandbox: when the node's settings say `unsandboxed = true`, and for every clone started before the sandbox existed.
    pub unsandboxed: bool,
    /// The clone whose handoff it started from, or null when it started without one.
    pub from: Option<Handle>,
    /// In the order they started.
    pub sessions: Vec<Session>,
    /// What its sessions took together.
    pub usage: Usage,
}

/// One provider session of a clone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Session {
    #[schemars(schema_with = "crate::ulid_schema")]
    pub id: Ulid,
    /// The provider's id of the session, such as Claude Code's `session_id`.
    pub provider_id: String,
    pub usage: Usage,
}

/// The tokens and the cost of the requests to the model, as the provider's telemetry reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Usage {
    /// The input tokens that no cache served.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    /// What the provider estimates the requests cost, in millionths of a US dollar; on a subscription, at API prices.
    pub cost_usd_micros: u64,
}

/// Stops at the largest number.
impl std::ops::Add for Usage {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
            cache_read_tokens: self
                .cache_read_tokens
                .saturating_add(other.cache_read_tokens),
            cache_creation_tokens: self
                .cache_creation_tokens
                .saturating_add(other.cache_creation_tokens),
            cost_usd_micros: self.cost_usd_micros.saturating_add(other.cost_usd_micros),
        }
    }
}

impl std::iter::Sum for Usage {
    fn sum<I: Iterator<Item = Self>>(usages: I) -> Self {
        usages.fold(Self::default(), std::ops::Add::add)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Runs without a terminal, from a prompt, and reports its state through its output.
    #[default]
    Headless,
    /// Runs in a terminal of its own, which you can attach to, and reports its state through it.
    Interactive,
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Headless => "headless",
            Self::Interactive => "interactive",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// It works on its turn.
    Working,
    /// It waits for a permission, or for the answer to a dialog at its start.
    Blocked,
    /// It ended its turn and waits for a message.
    Idle,
    /// It ended without an error and takes no more messages.
    Done,
    /// Its last turn failed or was cut short, as its reason says; the next message starts a new turn.
    Error,
    /// It was stopped on request.
    Stopped,
}

impl State {
    /// Whether the clone is in a turn, as it is while it is working or blocked.
    #[must_use]
    pub fn in_turn(self) -> bool {
        matches!(self, Self::Working | Self::Blocked)
    }

    /// Whether the clone has ended for good, as it has once it is stopped or done.
    #[must_use]
    pub fn ended(self) -> bool {
        matches!(self, Self::Stopped | Self::Done)
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Idle => "idle",
            Self::Done => "done",
            Self::Error => "error",
            Self::Stopped => "stopped",
        })
    }
}

/// A clone's short name on its node, such as `CT-0042`; another node can give out the same one, so only the id identifies a clone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Handle(u32);

impl Handle {
    #[must_use]
    pub fn new(number: u32) -> Self {
        Self(number)
    }

    #[must_use]
    pub fn number(self) -> u32 {
        self.0
    }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&format!("CT-{:04}", self.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid handle {0:?}: a handle is CT- and a number, such as CT-0042")]
pub struct InvalidHandle(String);

/// Reads `CT-0042`, and also `ct-42`, as people type it.
impl FromStr for Handle {
    type Err = InvalidHandle;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.get(..3)
            .filter(|prefix| prefix.eq_ignore_ascii_case("CT-"))
            .and_then(|_| text.get(3..))
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse().ok())
            .map(Self)
            .ok_or_else(|| InvalidHandle(text.to_owned()))
    }
}

impl Serialize for Handle {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Handle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Cow::<str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Handle {
    fn schema_name() -> Cow<'static, str> {
        "Handle".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "A clone's short name on its node, such as `CT-0042`.",
            "type": "string",
            "pattern": "^CT-[0-9]{4,}$",
        })
    }
}
