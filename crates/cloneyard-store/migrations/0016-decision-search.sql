-- A look through a clone's session for what its user decided, due since the hook event that says it ended or is compacted.
CREATE TABLE decision_search (
    id TEXT NOT NULL PRIMARY KEY,
    clone_id TEXT NOT NULL REFERENCES clone (id),
    event_id TEXT NOT NULL UNIQUE REFERENCES hook_event (id),
    -- due, done, failed, or skipped when there was nothing to look through or a later one has it all.
    state TEXT NOT NULL,
    -- Why it failed last, also once it is due again.
    reason TEXT
) STRICT;

CREATE INDEX decision_search_clone ON decision_search (clone_id);

-- The user's words that a search found the decision in, NULL for any other.
ALTER TABLE decision ADD COLUMN said TEXT;
