-- What a session leaves for the next clone, due since the hook event that says it ended or is compacted.
CREATE TABLE handoff (
    id TEXT NOT NULL PRIMARY KEY,
    clone_id TEXT NOT NULL REFERENCES clone (id),
    event_id TEXT NOT NULL UNIQUE REFERENCES hook_event (id),
    -- due, written, failed, or skipped when there was nothing to write or a later one has it all.
    state TEXT NOT NULL,
    -- Why it failed.
    reason TEXT,
    -- JSON arrays, the first of texts and the others of {"text", "clone"}, with the clone that left the item.
    done TEXT NOT NULL DEFAULT '[]',
    in_progress TEXT NOT NULL DEFAULT '[]',
    next_steps TEXT NOT NULL DEFAULT '[]',
    open_questions TEXT NOT NULL DEFAULT '[]',
    cost_usd_micros INTEGER
) STRICT;

CREATE INDEX handoff_clone ON handoff (clone_id);

-- The handoff that a clone started with.
ALTER TABLE clone ADD COLUMN handoff_id TEXT REFERENCES handoff (id);
