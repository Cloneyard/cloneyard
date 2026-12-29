-- A turn that Cloneyard ran itself over what a clone did, and what it used; one that didn't say has no row.
CREATE TABLE own_turn (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    clone_id TEXT NOT NULL REFERENCES clone (id),
    session_id TEXT NOT NULL REFERENCES session (id),
    -- What it was for: handoff or decisions.
    kind TEXT NOT NULL,
    -- When it ended, in milliseconds since the Unix epoch.
    at INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_creation_tokens INTEGER NOT NULL,
    cost_usd_micros INTEGER NOT NULL
) STRICT;
