CREATE TABLE sessions (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

CREATE TABLE branches (
    id INTEGER PRIMARY KEY,
    session_id INTEGER NOT NULL REFERENCES sessions(id),
    name TEXT NOT NULL,
    fork_event_id INTEGER,
    UNIQUE (session_id, name),
    UNIQUE (session_id, id),
    FOREIGN KEY (session_id, fork_event_id) REFERENCES events(session_id, id)
);

CREATE TABLE snapshots (
    id TEXT PRIMARY KEY NOT NULL,
    manifest TEXT NOT NULL CHECK (json_valid(manifest))
);

CREATE TABLE events (
    id INTEGER PRIMARY KEY,
    session_id INTEGER NOT NULL,
    branch_id INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    kind TEXT NOT NULL CHECK (json_valid(kind)),
    snapshot_id TEXT REFERENCES snapshots(id),
    UNIQUE (session_id, id),
    FOREIGN KEY (session_id, branch_id) REFERENCES branches(session_id, id)
);
