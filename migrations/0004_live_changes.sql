-- One ordered cursor across all writers, including separate stdio MCP processes.
CREATE TABLE live_changes (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    session INTEGER REFERENCES sessions(id) ON DELETE CASCADE,
    branch INTEGER REFERENCES branches(id) ON DELETE CASCADE,
    event INTEGER REFERENCES events(id) ON DELETE CASCADE,
    CHECK ((session IS NOT NULL) + (branch IS NOT NULL) + (event IS NOT NULL) = 1)
);

CREATE TRIGGER live_session AFTER INSERT ON sessions BEGIN
    INSERT INTO live_changes(session) VALUES (NEW.id);
END;
CREATE TRIGGER live_branch AFTER INSERT ON branches BEGIN
    INSERT INTO live_changes(branch) VALUES (NEW.id);
END;
CREATE TRIGGER live_event AFTER INSERT ON events BEGIN
    INSERT INTO live_changes(event) VALUES (NEW.id);
END;
