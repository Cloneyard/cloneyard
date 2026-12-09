-- The last scan of a repo, kept under its remote or, for a repo without one, with the repo.
CREATE TABLE repo_scan (
    id TEXT NOT NULL PRIMARY KEY,
    repo_id TEXT UNIQUE REFERENCES repo (id),
    remote_url TEXT UNIQUE,
    -- Milliseconds since the Unix epoch.
    at INTEGER NOT NULL,
    result TEXT NOT NULL,
    CHECK ((repo_id IS NULL) <> (remote_url IS NULL))
) STRICT;
