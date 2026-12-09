-- A property of one layer: a project's, a repo's, or with neither the profile's.
CREATE TABLE property (
    id TEXT NOT NULL PRIMARY KEY,
    project_id TEXT REFERENCES project (id),
    repo_id TEXT REFERENCES repo (id),
    key TEXT NOT NULL,
    -- The text itself, or a JSON array for a key whose value is a list.
    value TEXT NOT NULL,
    CHECK (project_id IS NULL OR repo_id IS NULL)
) STRICT;

-- A layer sets a key once.
CREATE UNIQUE INDEX property_of_a_project ON property (project_id, key) WHERE project_id IS NOT NULL;
CREATE UNIQUE INDEX property_of_a_repo ON property (repo_id, key) WHERE repo_id IS NOT NULL;
CREATE UNIQUE INDEX property_of_the_profile ON property (key) WHERE project_id IS NULL AND repo_id IS NULL;
