//! Serializable types shared by the recorder, its API, and the timeline.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Times throughout the timeline are Unix milliseconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: i64,
    pub name: String,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    pub id: i64,
    pub session_id: i64,
    pub name: String,
    pub fork_event_id: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub session_id: i64,
    pub branch_id: i64,
    pub created_at_ms: i64,
    pub kind: EventKind,
    pub snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpMetadata>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpMetadata {
    pub method: String,
    pub path_and_query: String,
    pub content_type: Option<String>,
    pub content_encoding: Option<String>,
    /// False when the body ended with a transport error or cancellation.
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    Request {
        provider: String,
        body: Value,
    },
    Response {
        request_id: i64,
        status: u16,
        body: Value,
        usage: Option<TokenUsage>,
    },
    Snapshot,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// All input tokens, including any read from or written to the cache.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd_micros: Option<u64>,
    /// Input tokens read from the prompt cache, when the provider reported
    /// them. Part of `input_tokens`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    /// Input tokens written to the prompt cache, when the provider reported
    /// them. Part of `input_tokens`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
}

/// Keys are UTF-8 paths relative to the workspace, using '/' as separator.
/// Sorted entries give the manifest a reproducible content address.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub entries: BTreeMap<String, SnapshotEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SnapshotEntry {
    Directory,
    File {
        hash: String,
        size: u64,
        /// Unix rwx permission bits when captured on Unix.
        mode: Option<u32>,
    },
    Symlink {
        target: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
// Messages are built and sent once; boxing the event would only add an allocation.
#[allow(clippy::large_enum_variant)]
pub enum WsMessage {
    SessionCreated(Session),
    BranchCreated(Branch),
    EventLogged(Event),
}

/// Historical changes from `base_id` (an empty tree if absent) to `snapshot_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDiff {
    pub snapshot_id: String,
    pub base_id: Option<String>,
    pub changes: Vec<FileDiff>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub change: ChangeKind,
    pub before: Option<SnapshotEntry>,
    pub after: Option<SnapshotEntry>,
    /// Unified diff for UTF-8 text. Binary, large, and metadata-only changes
    /// retain their manifest entries even when there is no inline patch.
    pub patch: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// A durable capture occurrence. Equal workspace contents share a manifest ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRecord {
    pub id: i64,
    pub snapshot_id: String,
    pub label: String,
    pub created_at_ms: i64,
}

pub const PRE_REWIND_SAFETY: &str = "pre_rewind_safety";

/// Whether a response answers an inference call, so the provider should have
/// reported token usage. Health checks, model listings and token counting
/// report none, and failed calls are not billed.
pub fn expects_usage(method: &str, path_and_query: &str, status: u16) -> bool {
    let path = path_and_query.split('?').next().unwrap_or_default();
    let path = path.trim_end_matches('/');
    method == "POST"
        && (200..300).contains(&status)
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

/// Totals for one recording session, computed by the store without
/// transferring any request or response body.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionStats {
    pub session_id: i64,
    pub events: u64,
    pub requests: u64,
    pub responses: u64,
    pub checkpoints: u64,
    pub branches: u64,
    /// Responses with an HTTP status of 400 or more.
    pub failed_responses: u64,
    /// Bodies that ended early or were recorded only as a size placeholder.
    pub incomplete: u64,
    /// Successful inference responses, which should report usage.
    pub usage_expected: u64,
    /// Responses that reported usage. Fewer than `usage_expected` means the
    /// token totals are a lower bound.
    pub usage_reported: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Responses with an estimated cost. Fewer than `usage_expected` means the
    /// cost total is a lower bound.
    pub priced: u64,
    pub cost_usd_micros: u64,
    pub last_event_ms: Option<i64>,
}

/// Request and response totals for one slice of recorded traffic.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UsageTotals {
    pub requests: u64,
    pub responses: u64,
    /// Responses with an HTTP status of 400 or more.
    pub failed: u64,
    /// Requests or responses whose body ended early.
    pub interrupted: u64,
    /// Requests or responses stored only as a size placeholder.
    pub omitted: u64,
    /// Successful inference responses, which should report usage.
    pub usage_expected: u64,
    /// Responses that reported usage.
    pub usage_reported: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Responses that reported cache reads or writes.
    pub cache_reported: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Responses with an estimated cost.
    pub priced: u64,
    pub cost_usd_micros: u64,
}

/// Totals for one provider route and the model named in its requests.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UsageGroup {
    pub provider: String,
    /// The request body's `model`, if it named one.
    pub model: Option<String>,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

/// Totals for the time slice starting at `start_ms`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UsageBucket {
    pub start_ms: i64,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

/// `GET /api/stats/usage`: traffic totals overall, by provider and model, and
/// over time, for one session or all of them. Computed without any body.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageStats {
    pub session_id: Option<i64>,
    pub total: UsageTotals,
    pub groups: Vec<UsageGroup>,
    /// Width of each bucket in milliseconds.
    pub bucket_ms: i64,
    /// Consecutive buckets from the first to the last request or response.
    pub buckets: Vec<UsageBucket>,
}

/// Bucket widths for usage over time, from one minute to one week.
pub const BUCKET_SIZES: [i64; 8] = [
    60_000,
    5 * 60_000,
    15 * 60_000,
    3_600_000,
    6 * 3_600_000,
    86_400_000,
    7 * 86_400_000,
    28 * 86_400_000,
];

/// The most buckets a usage series has, unless the span exceeds the widest
/// bucket's range.
pub const MAX_BUCKETS: i64 = 120;

/// The narrowest bucket width that splits `span_ms` into at most
/// `MAX_BUCKETS` buckets.
pub fn bucket_size(span_ms: i64) -> i64 {
    let span = span_ms.max(0);
    BUCKET_SIZES
        .into_iter()
        .find(|size| span / size < MAX_BUCKETS)
        .unwrap_or(BUCKET_SIZES[BUCKET_SIZES.len() - 1])
}

/// `GET /api/recorder`: what this recorder is writing to and its memory
/// accounting. Reserved bytes are the recorder's own accounting of body
/// memory, not the process's resident memory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderStatus {
    pub session_id: i64,
    pub branch_id: i64,
    pub started_at_ms: i64,
    /// Whether known credential formats are masked before storage.
    pub redact: bool,
    pub budget_bytes: u64,
    pub reserved_bytes: u64,
    pub high_water_bytes: u64,
    /// Captures recorded as a placeholder because the budget was exhausted.
    pub omitted_for_budget: u64,
    /// Captures recorded as a placeholder because one stream's queue overflowed.
    pub omitted_for_queue: u64,
    /// Inference uploads refused with 503 while waiting for budget.
    pub rejected_uploads: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn buckets_stay_within_the_limit() {
        assert_eq!(bucket_size(0), 60_000);
        assert_eq!(bucket_size(119 * 60_000), 60_000);
        assert_eq!(bucket_size(120 * 60_000), 5 * 60_000);
        assert_eq!(bucket_size(3 * 86_400_000), 3_600_000);
        assert_eq!(bucket_size(i64::MAX), 28 * 86_400_000);
        for span in [1, 59_999, 7_200_000, 90 * 86_400_000] {
            assert!(span / bucket_size(span) < MAX_BUCKETS);
        }
    }

    #[test]
    fn older_usage_rows_without_cache_fields_still_parse() {
        let usage: TokenUsage = serde_json::from_value(
            json!({"input_tokens": 5, "output_tokens": 1, "cost_usd_micros": null}),
        )
        .unwrap();
        assert_eq!(usage.cache_read_tokens, None);
        let text = serde_json::to_string(&usage).unwrap();
        assert!(!text.contains("cache"));
    }

    #[test]
    fn domain_values_round_trip_through_the_wire_format() {
        let event = Event {
            id: 2,
            session_id: 1,
            branch_id: 1,
            created_at_ms: 123,
            http: None,
            kind: EventKind::Response {
                request_id: 1,
                status: 200,
                body: json!({"text":"ok"}),
                usage: Some(TokenUsage {
                    input_tokens: 2,
                    output_tokens: 1,
                    cost_usd_micros: None,
                    ..Default::default()
                }),
            },
            snapshot_id: Some("snapshot".into()),
        };
        let message = WsMessage::EventLogged(event);
        let wire = serde_json::to_value(&message).unwrap();
        assert_eq!(wire["type"], "event_logged");
        assert_eq!(wire["data"]["kind"]["type"], "response");
        assert_eq!(serde_json::from_value::<WsMessage>(wire).unwrap(), message);
        let diff = FileDiff {
            path: "empty".into(),
            change: ChangeKind::Added,
            before: None,
            after: Some(SnapshotEntry::Directory),
            patch: None,
        };
        let encoded = serde_json::to_value(&diff).unwrap();
        assert_eq!(encoded["after"]["type"], "directory");
        assert_eq!(serde_json::from_value::<FileDiff>(encoded).unwrap(), diff);
    }
}
