use cloneyard_api::clone::Usage;
use serde_json::json;
use ulid::Ulid;

use crate::write::Changes;

/// What a turn of Cloneyard's own was for, as the database has it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Kind {
    Handoff,
    Decisions,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Handoff => "handoff",
            Self::Decisions => "decisions",
        }
    }
}

/// Records that a turn for `kind` over the hook events up to `event_id` has just ended and used `used`; nothing when it used nothing.
pub(crate) fn add_own_turn(
    changes: &mut Changes<'_>,
    kind: Kind,
    event_id: &str,
    used: Usage,
) -> anyhow::Result<()> {
    if used == Usage::default() {
        return Ok(());
    }
    let (clone_id, session_id): (String, String) = changes.query_row(
        "SELECT clone_id, session_id FROM hook_event WHERE id = ?1",
        [event_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let at = changes.now();
    changes.append(
        "own_turn",
        &[
            ("id", json!(Ulid::generate())),
            ("clone_id", json!(clone_id)),
            ("session_id", json!(session_id)),
            ("kind", json!(kind.as_str())),
            ("at", json!(at)),
            ("input_tokens", json!(used.input_tokens)),
            ("output_tokens", json!(used.output_tokens)),
            ("cache_read_tokens", json!(used.cache_read_tokens)),
            ("cache_creation_tokens", json!(used.cache_creation_tokens)),
            ("cost_usd_micros", json!(used.cost_usd_micros)),
        ],
    )
}
