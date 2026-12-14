//! Which events the timeline, inspector and scrubber show. Pure, tested natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use std::{collections::BTreeMap, sync::Arc};

use blackbox_core::{Event, EventKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    All,
    Requests,
    Responses,
    Checkpoints,
}

impl Kind {
    pub fn matches(self, e: &Event) -> bool {
        matches!(
            (self, &e.kind),
            (Self::All, _)
                | (Self::Requests, EventKind::Request { .. })
                | (Self::Responses, EventKind::Response { .. })
                | (Self::Checkpoints, EventKind::Snapshot)
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Any,
    /// Responses with a status below 400.
    Succeeded,
    /// Responses with a status of 400 or more.
    Failed,
    /// Any event whose body ended early or was stored as a placeholder.
    Incomplete,
}

impl Status {
    pub const ALL: [(Status, &'static str, &'static str); 4] = [
        (Status::Any, "any", "Any status"),
        (Status::Succeeded, "ok", "Succeeded"),
        (Status::Failed, "failed", "Failed (4xx, 5xx)"),
        (Status::Incomplete, "incomplete", "Incomplete or omitted"),
    ];
}

/// Filters beyond the event kind and branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Criteria {
    /// Case-insensitive text matched against ID, kind, provider, endpoint,
    /// status and model.
    pub query: String,
    pub provider: Option<String>,
    pub status: Status,
    /// Only events that carry a workspace snapshot.
    pub snapshots_only: bool,
    /// Only events at or after this time.
    pub since_ms: Option<i64>,
}

impl Criteria {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The request an event belongs to: itself, or the request a response answers.
fn request<'a>(e: &'a Event, events: &'a BTreeMap<i64, Arc<Event>>) -> Option<&'a Event> {
    match &e.kind {
        EventKind::Request { .. } => Some(e),
        EventKind::Response { request_id, .. } => events.get(request_id).map(Arc::as_ref),
        EventKind::Snapshot | EventKind::Activity { .. } => None,
    }
}

pub fn provider<'a>(e: &'a Event, events: &'a BTreeMap<i64, Arc<Event>>) -> Option<&'a str> {
    if let EventKind::Activity { app, .. } = &e.kind {
        return Some(app);
    }
    match &request(e, events)?.kind {
        EventKind::Request { provider, .. } => Some(provider),
        _ => None,
    }
}

pub fn model<'a>(e: &'a Event, events: &'a BTreeMap<i64, Arc<Event>>) -> Option<&'a str> {
    let from = |e: &'a Event| match &e.kind {
        EventKind::Request { body, .. } | EventKind::Response { body, .. } => {
            body.get("model").and_then(|m| m.as_str())
        }
        EventKind::Activity { model, .. } => model.as_deref(),
        EventKind::Snapshot => None,
    };
    from(e).or_else(|| request(e, events).and_then(from))
}

pub fn incomplete(e: &Event) -> bool {
    let omitted = match &e.kind {
        EventKind::Request { body, .. } | EventKind::Response { body, .. } => {
            body.get("omitted").is_some_and(|v| v.is_string())
        }
        EventKind::Snapshot | EventKind::Activity { .. } => false,
    };
    omitted || e.http.as_ref().is_some_and(|h| !h.complete)
}

impl Criteria {
    pub fn matches(&self, e: &Event, events: &BTreeMap<i64, Arc<Event>>) -> bool {
        if self.since_ms.is_some_and(|since| e.created_at_ms < since) {
            return false;
        }
        if self.snapshots_only && e.snapshot_id.is_none() {
            return false;
        }
        if let Some(wanted) = &self.provider
            && provider(e, events) != Some(wanted.as_str())
        {
            return false;
        }
        let status = match &e.kind {
            EventKind::Response { status, .. } => Some(*status),
            _ => None,
        };
        let status_ok = match self.status {
            Status::Any => true,
            Status::Succeeded => status.is_some_and(|s| s < 400),
            Status::Failed => status.is_some_and(|s| s >= 400),
            Status::Incomplete => incomplete(e),
        };
        if !status_ok {
            return false;
        }
        let query = self.query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        let kind = match &e.kind {
            EventKind::Request { .. } => "request",
            EventKind::Response { .. } => "response",
            EventKind::Snapshot => "checkpoint",
            EventKind::Activity { .. } => "activity",
        };
        let mut haystack = format!("#{} {kind}", e.id);
        for part in [provider(e, events), model(e, events)]
            .into_iter()
            .flatten()
        {
            haystack.push(' ');
            haystack.push_str(part);
        }
        if let Some(http) = &e.http {
            haystack.push_str(&format!(" {} {}", http.method, http.path_and_query));
        }
        if let Some(status) = status {
            haystack.push_str(&format!(" {status}"));
        }
        if let Some(snapshot) = &e.snapshot_id {
            haystack.push(' ');
            haystack.push_str(snapshot);
        }
        haystack.to_lowercase().contains(&query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blackbox_core::HttpMetadata;
    use serde_json::json;

    fn events() -> BTreeMap<i64, Arc<Event>> {
        let http = |path: &str, complete| {
            Some(HttpMetadata {
                method: "POST".into(),
                path_and_query: path.into(),
                content_type: None,
                content_encoding: None,
                complete,
            })
        };
        let list = [
            Event {
                id: 1,
                session_id: 1,
                branch_id: 1,
                created_at_ms: 1000,
                kind: EventKind::Snapshot,
                snapshot_id: Some("abc123".into()),
                http: None,
            },
            Event {
                id: 2,
                session_id: 1,
                branch_id: 1,
                created_at_ms: 2000,
                kind: EventKind::Request {
                    provider: "anthropic".into(),
                    body: json!({"model": "claude-opus-5-5"}),
                },
                snapshot_id: Some("abc123".into()),
                http: http("/v1/messages", true),
            },
            Event {
                id: 3,
                session_id: 1,
                branch_id: 1,
                created_at_ms: 3000,
                kind: EventKind::Response {
                    request_id: 2,
                    status: 529,
                    body: json!({}),
                    usage: None,
                },
                snapshot_id: Some("abc123".into()),
                http: http("/v1/messages", true),
            },
            Event {
                id: 4,
                session_id: 1,
                branch_id: 1,
                created_at_ms: 4000,
                kind: EventKind::Request {
                    provider: "openai".into(),
                    body: json!({"omitted": "too big", "bytes": 9}),
                },
                snapshot_id: None,
                http: http("/v1/responses", true),
            },
            Event {
                id: 5,
                session_id: 1,
                branch_id: 1,
                created_at_ms: 5000,
                kind: EventKind::Response {
                    request_id: 4,
                    status: 200,
                    body: json!({}),
                    usage: None,
                },
                snapshot_id: None,
                http: http("/v1/responses", false),
            },
        ];
        list.into_iter().map(|e| (e.id, Arc::new(e))).collect()
    }

    fn ids(criteria: &Criteria) -> Vec<i64> {
        let events = events();
        events
            .values()
            .filter(|e| criteria.matches(e, &events))
            .map(|e| e.id)
            .collect()
    }

    #[test]
    fn default_criteria_match_everything() {
        assert!(Criteria::default().is_default());
        assert_eq!(ids(&Criteria::default()), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn responses_inherit_their_requests_provider_and_model() {
        let anthropic = Criteria {
            provider: Some("anthropic".into()),
            ..Default::default()
        };
        assert_eq!(ids(&anthropic), [2, 3]);
        let search = Criteria {
            query: "OPUS".into(),
            ..Default::default()
        };
        assert_eq!(ids(&search), [2, 3]);
    }

    #[test]
    fn status_snapshot_time_and_text_filters() {
        let failed = Criteria {
            status: Status::Failed,
            ..Default::default()
        };
        assert_eq!(ids(&failed), [3]);
        let ok = Criteria {
            status: Status::Succeeded,
            ..Default::default()
        };
        assert_eq!(ids(&ok), [5]);
        let incomplete = Criteria {
            status: Status::Incomplete,
            ..Default::default()
        };
        assert_eq!(ids(&incomplete), [4, 5]);
        let snapshots = Criteria {
            snapshots_only: true,
            ..Default::default()
        };
        assert_eq!(ids(&snapshots), [1, 2, 3]);
        let recent = Criteria {
            since_ms: Some(4000),
            ..Default::default()
        };
        assert_eq!(ids(&recent), [4, 5]);
        for (query, expected) in [
            ("#4", vec![4]),
            ("checkpoint", vec![1]),
            ("529", vec![3]),
            ("abc12", vec![1, 2, 3]),
            ("/v1/responses", vec![4, 5]),
        ] {
            let c = Criteria {
                query: query.into(),
                ..Default::default()
            };
            assert_eq!(ids(&c), expected, "{query}");
        }
    }
}
