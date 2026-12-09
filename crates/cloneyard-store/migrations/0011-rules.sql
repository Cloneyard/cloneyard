-- The rules of one layer: a project's, a repo's, or with neither the profile's.
CREATE TABLE rules (
    id TEXT NOT NULL PRIMARY KEY,
    project_id TEXT UNIQUE REFERENCES project (id),
    repo_id TEXT UNIQUE REFERENCES repo (id),
    text TEXT NOT NULL,
    CHECK (project_id IS NULL OR repo_id IS NULL)
) STRICT;

-- The profile has one row.
CREATE UNIQUE INDEX rules_of_the_profile ON rules ((0)) WHERE project_id IS NULL AND repo_id IS NULL;
