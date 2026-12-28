-- What was settled in a project, for its later clones to keep to; its text never changes, and nothing removes a row.
CREATE TABLE decision (
    id TEXT NOT NULL PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES project (id),
    node_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    -- NULL for the whole project.
    repo_id TEXT REFERENCES repo (id),
    text TEXT NOT NULL,
    -- proposed, accepted, superseded or rejected.
    status TEXT NOT NULL,
    -- The clone that proposed it, its session and the file in its spool, all NULL for one of yours.
    clone_id TEXT REFERENCES clone (id),
    session_id TEXT REFERENCES session (id),
    file TEXT,
    at INTEGER NOT NULL,
    -- The decision it replaces, or would once it is accepted.
    supersedes TEXT REFERENCES decision (id),
    UNIQUE (project_id, node_id, number),
    UNIQUE (clone_id, file)
) STRICT;

CREATE INDEX decision_supersedes ON decision (supersedes);
