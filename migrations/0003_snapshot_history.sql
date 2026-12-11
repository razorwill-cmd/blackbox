-- Keep the first two migrations intact for previously recorded workspaces.
CREATE INDEX sessions_created_at ON sessions(created_at_ms);
CREATE INDEX events_branch_id ON events(branch_id, id);
CREATE INDEX events_created_at ON events(created_at_ms);
CREATE INDEX events_snapshot_id ON events(snapshot_id, id);
-- UNIQUE(session_id, id) already indexes session lookups on branches and events.

CREATE TABLE snapshot_history (
    id INTEGER PRIMARY KEY,
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    label TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX snapshot_history_created_at ON snapshot_history(created_at_ms);
