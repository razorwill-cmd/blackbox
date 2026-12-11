//! Resolve a timeline occurrence to its two manifests. A content hash alone
//! cannot distinguish a repeated checkpoint or describe a branch's ancestry.
use blackbox_core::{Branch, Event, EventKind};
use std::{collections::BTreeMap, sync::Arc};

pub fn manifests(
    selected: &Event,
    events: &BTreeMap<i64, Arc<Event>>,
    branches: &BTreeMap<i64, Branch>,
) -> Option<(String, Option<String>)> {
    let target = selected.snapshot_id.as_ref()?;
    let request = match &selected.kind {
        EventKind::Response { request_id, .. } => {
            events.get(request_id).map(Arc::as_ref).unwrap_or(selected)
        }
        _ => selected,
    };
    let mut branch = request.branch_id;
    let mut before = request.id;
    if !matches!(request.kind, EventKind::Snapshot) {
        // A tool-enabled request and its response carry the checkpoint's hash.
        if let Some(checkpoint) = events.range(..before).rev().map(|(_, e)| e).find(|e| {
            e.branch_id == branch
                && matches!(e.kind, EventKind::Snapshot)
                && e.snapshot_id.as_ref() == Some(target)
        }) {
            before = checkpoint.id;
        }
    }
    let base = loop {
        if let Some(id) = events
            .range(..before)
            .rev()
            .map(|(_, e)| e)
            .filter(|e| e.branch_id == branch && matches!(e.kind, EventKind::Snapshot))
            .find_map(|e| e.snapshot_id.clone())
        {
            break Some(id);
        }
        let fork = branches
            .get(&branch)
            .and_then(|b| b.fork_event_id)
            .and_then(|id| events.get(&id));
        let Some(fork) = fork.filter(|e| e.id < before) else {
            break None;
        };
        if fork.snapshot_id.is_some() {
            break fork.snapshot_id.clone();
        }
        branch = fork.branch_id;
        before = fork.id;
    };
    Some((target.clone(), base))
}

/// Whether a response answers an inference call, so the provider should have
/// reported usage. Health checks, model listings, and token counting report none.
pub fn expects_usage(event: &Event) -> bool {
    let (EventKind::Response { status, .. }, Some(http)) = (&event.kind, &event.http) else {
        return false;
    };
    let path = http.path_and_query.split('?').next().unwrap_or_default();
    let path = path.trim_end_matches('/');
    http.method == "POST"
        && (200..300).contains(status)
        && [
            "/chat/completions",
            "/responses",
            "/messages",
            "/completions",
            "/completion",
        ]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_manifest_uses_each_occurrences_parent() {
        let events: BTreeMap<_, _> = [(1, 1, "a"), (2, 1, "b"), (3, 1, "a"), (4, 2, "a")]
            .map(|(id, branch_id, hash)| {
                (
                    id,
                    Arc::new(Event {
                        id,
                        branch_id,
                        session_id: 1,
                        created_at_ms: id,
                        kind: EventKind::Snapshot,
                        snapshot_id: Some(hash.into()),
                        http: None,
                    }),
                )
            })
            .into();
        let branches = [(
            2,
            Branch {
                id: 2,
                session_id: 1,
                name: "fork".into(),
                fork_event_id: Some(1),
            },
        )]
        .into();
        for (id, base) in [(1, None), (3, Some("b")), (4, Some("a"))] {
            let (_, actual) = manifests(&events[&id], &events, &branches).unwrap();
            assert_eq!(actual.as_deref(), base);
        }
    }

    #[test]
    fn only_successful_inference_responses_expect_usage() {
        let response = |method: &str, path: &str, status| Event {
            id: 1,
            session_id: 1,
            branch_id: 1,
            created_at_ms: 0,
            kind: EventKind::Response {
                request_id: 0,
                status,
                body: serde_json::Value::Null,
                usage: None,
            },
            snapshot_id: None,
            http: Some(blackbox_core::HttpMetadata {
                method: method.into(),
                path_and_query: path.into(),
                content_type: None,
                content_encoding: None,
                complete: true,
            }),
        };
        assert!(expects_usage(&response(
            "POST",
            "/v1/messages?beta=true",
            200
        )));
        assert!(expects_usage(&response(
            "POST",
            "/v1/chat/completions",
            200
        )));
        assert!(expects_usage(&response("POST", "/completion", 200)));
        assert!(!expects_usage(&response("HEAD", "/api/hello", 200)));
        assert!(!expects_usage(&response(
            "POST",
            "/v1/messages/count_tokens?beta=true",
            200
        )));
        assert!(!expects_usage(&response("GET", "/v1/models", 200)));
        assert!(!expects_usage(&response("POST", "/v1/messages", 529)));
    }
}
