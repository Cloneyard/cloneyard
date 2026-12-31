-- What the model requests of a session that are no longer kept used in one day; a day has several rows when its requests went in several transactions.
CREATE TABLE usage_day (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    clone_id TEXT NOT NULL REFERENCES clone (id),
    session_id TEXT NOT NULL REFERENCES session (id),
    -- In days since the Unix epoch, in UTC.
    day INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_creation_tokens INTEGER NOT NULL,
    cost_usd_micros INTEGER NOT NULL
) STRICT;

CREATE INDEX usage_day_session ON usage_day (session_id);
