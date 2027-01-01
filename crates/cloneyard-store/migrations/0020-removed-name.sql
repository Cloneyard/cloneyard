-- The name of a removed project or repo, NULL for any other. Its row stays, as the usage of its clones leads to it, and takes its id as its name, so that the name is free.
ALTER TABLE project ADD COLUMN removed_name TEXT;
ALTER TABLE repo ADD COLUMN removed_name TEXT;

-- The highest number of the decisions that went with a removed repo, which its project gives to no other.
ALTER TABLE repo ADD COLUMN last_decision INTEGER;
