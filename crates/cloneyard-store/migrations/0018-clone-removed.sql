-- When the clone's files were deleted, in milliseconds since the Unix epoch; its row stays, as its usage, handoffs and decisions lead to it.
ALTER TABLE clone ADD COLUMN removed_at INTEGER;
