//! Checkpoint rows and restore summaries for the Checkpoints page, kept free
//! of the DOM so they can be tested natively.
// Native builds compile this module only for its tests.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use std::collections::HashMap;

use blackbox_core::{ChangeKind, Event, EventKind, RestorePreview};

/// A timeline event that carries a workspace snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub event_id: i64,
    pub branch_id: i64,
    pub created_at_ms: i64,
    pub snapshot_id: String,
    pub reason: &'static str,
    /// The earliest earlier checkpoint with identical files. Identical
    /// captures share one stored snapshot.
    pub same_as: Option<i64>,
}

/// Why an event carries a snapshot.
pub fn reason(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::Snapshot => "Checkpoint",
        EventKind::Request { .. } => "Before tool use",
        EventKind::Response { .. } => "After response",
        EventKind::Activity { .. } => "Agent activity",
    }
}

/// Checkpoints among `events`, newest first.
pub fn checkpoints<'a>(events: impl IntoIterator<Item = &'a Event>) -> Vec<Checkpoint> {
    let mut events: Vec<&Event> = events
        .into_iter()
        .filter(|e| e.snapshot_id.is_some())
        .collect();
    events.sort_by_key(|e| e.id);
    let mut first: HashMap<&str, i64> = HashMap::new();
    let mut rows: Vec<Checkpoint> = events
        .into_iter()
        .map(|e| {
            let snapshot = e.snapshot_id.as_deref().unwrap_or_default();
            let same_as = first.get(snapshot).copied();
            first.entry(snapshot).or_insert(e.id);
            Checkpoint {
                event_id: e.id,
                branch_id: e.branch_id,
                created_at_ms: e.created_at_ms,
                snapshot_id: snapshot.to_owned(),
                reason: reason(&e.kind),
                same_as,
            }
        })
        .collect();
    rows.reverse();
    rows
}

/// Whether a row matches a search for an event ID (`12` or `#12`), a hash
/// prefix, a branch name or a reason.
pub fn matches(row: &Checkpoint, branch: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let id = query.trim_start_matches('#');
    row.event_id.to_string() == id
        || row.snapshot_id.starts_with(&query)
        || branch.to_lowercase().contains(&query)
        || row.reason.to_lowercase().contains(&query)
}

/// Paths a restore would add back, change and delete.
pub fn summary(preview: &RestorePreview) -> (usize, usize, usize) {
    let count = |kind| preview.changes.iter().filter(|c| c.change == kind).count();
    (
        count(ChangeKind::Added),
        count(ChangeKind::Modified),
        count(ChangeKind::Deleted),
    )
}

/// "add back 1 path, change 2 paths and delete 3 paths", leaving out
/// kinds with no paths.
pub fn describe(added: usize, modified: usize, deleted: usize) -> String {
    let parts: Vec<String> = [
        ("add back", added),
        ("change", modified),
        ("delete", deleted),
    ]
    .into_iter()
    .filter(|(_, n)| *n > 0)
    .map(|(verb, n)| format!("{verb} {}", paths(n)))
    .collect();
    match parts.as_slice() {
        [] => "change nothing".to_owned(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// "3 paths" or "1 path".
pub fn paths(n: usize) -> String {
    format!("{n} {}", if n == 1 { "path" } else { "paths" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use blackbox_core::RestoreChange;
    use serde_json::json;

    fn event(id: i64, kind: EventKind, snapshot: Option<&str>) -> Event {
        Event {
            id,
            session_id: 1,
            branch_id: 1 + id % 2,
            created_at_ms: id * 1000,
            kind,
            http: None,
            snapshot_id: snapshot.map(str::to_owned),
        }
    }

    #[test]
    fn checkpoints_are_newest_first_and_name_repeats() {
        let request = EventKind::Request {
            provider: "openai".into(),
            body: json!({}),
        };
        let events = [
            event(1, EventKind::Snapshot, Some("aaa")),
            event(2, request.clone(), None),
            event(3, request, Some("bbb")),
            event(4, EventKind::Snapshot, Some("aaa")),
            event(5, EventKind::Snapshot, Some("aaa")),
        ];
        let rows = checkpoints(&events);
        let summary: Vec<_> = rows
            .iter()
            .map(|r| (r.event_id, r.reason, r.same_as))
            .collect();
        assert_eq!(
            summary,
            [
                (5, "Checkpoint", Some(1)),
                (4, "Checkpoint", Some(1)),
                (3, "Before tool use", None),
                (1, "Checkpoint", None),
            ]
        );
    }

    #[test]
    fn search_matches_ids_hashes_branches_and_reasons() {
        let row = &checkpoints(&[event(12, EventKind::Snapshot, Some("abc123"))])[0];
        for query in ["", "12", "#12", "abc", "ABC1", "feat", "checkpoint"] {
            assert!(matches(row, "feature-x", query), "{query}");
        }
        for query in ["1", "bc", "main", "tool"] {
            assert!(!matches(row, "feature-x", query), "{query}");
        }
    }

    #[test]
    fn restore_summary_counts_each_kind() {
        let change = |path: &str, change| RestoreChange {
            path: path.into(),
            change,
        };
        let preview = RestorePreview {
            changes: vec![
                change("a", ChangeKind::Added),
                change("b", ChangeKind::Modified),
                change("c", ChangeKind::Modified),
                change("d", ChangeKind::Deleted),
            ],
            ..RestorePreview::default()
        };
        assert_eq!(summary(&preview), (1, 2, 1));
        assert_eq!(paths(1), "1 path");
        assert_eq!(paths(0), "0 paths");
        assert_eq!(describe(0, 1, 2), "change 1 path and delete 2 paths");
        assert_eq!(
            describe(1, 2, 3),
            "add back 1 path, change 2 paths and delete 3 paths"
        );
        assert_eq!(describe(0, 0, 1), "delete 1 path");
        assert_eq!(describe(0, 0, 0), "change nothing");
    }
}
