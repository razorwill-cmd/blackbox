-- Full-text search index over recorded events (requests, responses, activity, checkpoints).
CREATE VIRTUAL TABLE IF NOT EXISTS events_fts USING fts5(
    event_id UNINDEXED,
    session_id UNINDEXED,
    branch_id UNINDEXED,
    created_at_ms UNINDEXED,
    kind_type,
    content
);

INSERT INTO events_fts (event_id, session_id, branch_id, created_at_ms, kind_type, content)
SELECT
    id,
    session_id,
    branch_id,
    created_at_ms,
    COALESCE(json_extract(kind, '$.type'), 'event'),
    COALESCE(kind, '') || ' ' || COALESCE(http, '') || ' ' || COALESCE(snapshot_id, '')
FROM events;

CREATE TRIGGER IF NOT EXISTS events_fts_ai AFTER INSERT ON events BEGIN
    INSERT INTO events_fts (event_id, session_id, branch_id, created_at_ms, kind_type, content)
    VALUES (
        new.id,
        new.session_id,
        new.branch_id,
        new.created_at_ms,
        COALESCE(json_extract(new.kind, '$.type'), 'event'),
        COALESCE(new.kind, '') || ' ' || COALESCE(new.http, '') || ' ' || COALESCE(new.snapshot_id, '')
    );
END;

CREATE TRIGGER IF NOT EXISTS events_fts_ad AFTER DELETE ON events BEGIN
    DELETE FROM events_fts WHERE event_id = old.id;
END;
