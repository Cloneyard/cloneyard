use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::clone::Handle;

/// What a clone's session leaves for the next one in the repo, written once the session ends or is compacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Handoff {
    #[schemars(schema_with = "crate::ulid_schema")]
    pub id: Ulid,
    /// The provider's id of the session.
    pub session: String,
    /// When the session ended or was compacted, in milliseconds since the Unix epoch.
    pub at: i64,
    /// Whether the session was compacted, after which it can go on, rather than ended.
    pub compacted: bool,
    pub state: State,
    /// Why the handoff is `failed`, or null in any other state.
    pub reason: Option<String>,
    /// What the provider estimates that writing it cost, in millionths of a US dollar, or null when it isn't `written`; on a subscription, at API prices.
    pub cost_usd_micros: Option<u64>,
    /// What was finished, oldest first.
    pub done: Vec<String>,
    /// What was started and not finished.
    pub in_progress: Vec<Item>,
    /// What is still to do, in order.
    pub next_steps: Vec<Item>,
    /// What someone still has to decide.
    pub open_questions: Vec<Item>,
}

/// Something that is still open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "HandoffItem")]
pub struct Item {
    pub text: String,
    /// The earlier clone that left it and whose handoff this one goes on from, or null when this handoff's own clone did.
    pub from: Option<Handle>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "HandoffState")]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// It is being written, or waits for its turn.
    Due,
    /// Its lists say what the session left.
    Written,
    /// It could not be written, as its reason says; the clone's next handoff covers what it would have.
    Failed,
}
