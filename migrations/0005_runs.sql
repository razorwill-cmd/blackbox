-- Agents launched with `blackbox run`. A run that never records an end was
-- interrupted before Blackbox could observe it; it is shown as incomplete.
CREATE TABLE runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uid TEXT NOT NULL UNIQUE,
    session_id INTEGER REFERENCES sessions(id) ON DELETE SET NULL,
    recorder TEXT NOT NULL CHECK (recorder IN ('owned', 'attached')),
    adapter TEXT NOT NULL,
    program TEXT NOT NULL,
    argument_count INTEGER NOT NULL,
    capabilities TEXT NOT NULL,
    checkpoint_event_id INTEGER REFERENCES events(id) ON DELETE SET NULL,
    pid INTEGER,
    started_at_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    ended_at_ms INTEGER,
    outcome TEXT CHECK (outcome IN ('exited', 'signaled', 'failed_to_start')),
    exit_code INTEGER,
    signal INTEGER
);
CREATE INDEX runs_session ON runs(session_id);
