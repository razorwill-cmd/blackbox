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
    /// Lifecycle metadata reported by an agent integration, not model traffic.
    Activity {
        app: String,
        event: String,
        model: Option<String>,
        tool: Option<String>,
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
    /// The exclusion rules in effect when the snapshot was taken: built-in
    /// patterns, then `.blackboxignore` lines. A restore never deletes a path
    /// these excluded, since the snapshot could not have captured it. `None`
    /// for snapshots recorded before rules were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusions: Option<Vec<String>>,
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
        && (path.ends_with(":generateContent")
            || path.ends_with(":streamGenerateContent")
            || [
                "/chat/completions",
                "/responses",
                "/messages",
                "/completions",
                "/completion",
            ]
            .iter()
            .any(|suffix| path.ends_with(suffix)))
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

/// What `.blackbox/config.toml` may set. Unknown keys are an error, so a
/// typo is never silently ignored. Unset values take the built-in default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_budget_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redact: Option<bool>,
    /// Past this size of stored history, bodies are stored as placeholders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_quota_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "ConfigUpstreams::is_empty")]
    pub upstreams: ConfigUpstreams,
    #[serde(default, skip_serializing_if = "ConfigGuardrails::is_empty")]
    pub guardrails: ConfigGuardrails,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigGuardrails {
    /// Alert when a single session's estimated spend reaches this many USD cents (e.g. 500 = $5.00).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_session_cents: Option<u64>,
    /// Alert when trailing 24h estimated spend reaches this many USD cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_cents: Option<u64>,
    /// Alert when consecutive HTTP >=400 responses reach this count (default: 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_consecutive_errors: Option<u32>,
}

impl ConfigGuardrails {
    pub fn is_empty(&self) -> bool {
        self.max_session_cents.is_none()
            && self.max_daily_cents.is_none()
            && self.max_consecutive_errors.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardrailSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_session_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_cents: Option<u64>,
    #[serde(default = "default_max_consecutive_errors")]
    pub max_consecutive_errors: u32,
}

fn default_max_consecutive_errors() -> u32 {
    5
}

impl Default for GuardrailSettings {
    fn default() -> Self {
        Self {
            max_session_cents: None,
            max_daily_cents: None,
            max_consecutive_errors: default_max_consecutive_errors(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigUpstreams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llama: Option<String>,
}

impl ConfigUpstreams {
    pub fn is_empty(&self) -> bool {
        self.openai.is_none() && self.anthropic.is_none() && self.llama.is_none()
    }
}

/// The settings `blackbox start` runs with, after flags, file and defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderSettings {
    pub port: u16,
    pub memory_budget_mib: u64,
    pub redact: bool,
    /// No quota when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_quota_mib: Option<u64>,
    pub upstreams: UpstreamUrls,
    #[serde(default)]
    pub guardrails: GuardrailSettings,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamUrls {
    pub openai: String,
    pub anthropic: String,
    pub llama: String,
}

/// `GET /api/config`: the recorder's settings file and what it means.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderConfig {
    /// The file, relative to the project.
    pub path: String,
    /// Identifies the file's current text. A save must send it back as
    /// `If-Match`, so it cannot overwrite changes it has not seen.
    #[serde(default)]
    pub revision: String,
    /// What the file sets now.
    pub file: ConfigFile,
    /// What this server is running with.
    pub running: RecorderSettings,
    /// What `blackbox start` would run with now, with the same flags.
    /// Differences from `running` take effect after a restart.
    pub next: RecorderSettings,
    /// The built-in defaults.
    pub defaults: RecorderSettings,
    /// Settings this server's command-line flags set, which override the
    /// file: `port`, `memory_budget_mib`, `redact`, `upstreams.openai`, ...
    pub flags: Vec<String>,
}

/// One path a restore would change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreChange {
    pub path: String,
    /// What the restore does to the path: adds it back, deletes it, or
    /// replaces its contents or metadata.
    pub change: ChangeKind,
}

/// `GET /api/snapshots/{id}/restore-preview`: what restoring the snapshot
/// would change in the workspace now. Computed without writing anything.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorePreview {
    pub snapshot_id: String,
    pub changes: Vec<RestoreChange>,
    /// Paths the restore leaves exactly as they are now: ones the current
    /// exclusions cover, and ones the snapshot's own exclusions kept out of it.
    pub protected: Vec<String>,
    /// Paths that already match the snapshot.
    pub unchanged: u64,
    /// Identifies the workspace this preview compared against: its files,
    /// links, directories and exclusion rules. Pass it back to the restore so
    /// the restore is refused if anything changed in between.
    #[serde(default)]
    pub workspace: String,
}

/// `GET /api/storage`: what the project's history occupies on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageStats {
    /// The SQLite database with its write-ahead log.
    pub database_bytes: u64,
    /// Compressed, content-addressed file contents.
    pub objects: u64,
    pub object_bytes: u64,
    /// Distinct workspace manifests.
    pub snapshots: u64,
    /// Every recorded capture, including repeats of an identical manifest.
    pub captures: u64,
    /// Captures labelled `pre_rewind_safety`.
    pub safety_captures: u64,
    /// Distinct snapshots that timeline events reference. Garbage collection
    /// always keeps these.
    pub timeline_snapshots: u64,
    pub oldest_capture_ms: Option<i64>,
}

/// What a garbage collection removed, or would remove when `dry_run`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcResult {
    pub dry_run: bool,
    pub prune_older_than_days: Option<u32>,
    pub captures_removed: u64,
    pub snapshots_removed: u64,
    pub objects_removed: u64,
    pub bytes_freed: u64,
}

/// The snapshot exclusions in effect.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExclusionStatus {
    /// Built-in patterns for common credential files.
    pub defaults: Vec<String>,
    /// Whether the project has a root `.blackboxignore`.
    pub ignore_file: bool,
    /// Its pattern lines, without blanks and comments.
    pub rules: Vec<String>,
    /// Why the file cannot be used; checkpoints fail until it is fixed.
    pub error: Option<String>,
}

/// `GET /api/privacy`: the protections this recorder actually applies.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyStatus {
    /// The history API and live feed always require the project's token.
    pub token_required: bool,
    /// The address the server listens on, when it reported one.
    pub listen: Option<String>,
    /// Whether that address is reachable only from this machine.
    pub loopback_only: Option<bool>,
    /// Whether known credential formats are masked before storage.
    pub redact: bool,
    pub exclusions: ExclusionStatus,
}

/// `GET /api/recorder`: what this recorder is writing to and its memory
/// accounting. Reserved bytes are the recorder's own accounting of body
/// memory, not the process's resident memory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderStatus {
    /// The project directory being recorded.
    #[serde(default)]
    pub project: String,
    /// The running `blackbox` executable, when the server reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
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
    /// The storage quota, when one is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_quota_bytes: Option<u64>,
    /// The stored history's size at the last measurement, with a quota set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_bytes: Option<u64>,
    /// Bodies stored as a placeholder because the quota was reached.
    #[serde(default)]
    pub omitted_for_quota: u64,
}

/// Whether `blackbox run` started its own recorder or used one already running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecorderMode {
    Owned,
    Attached,
}

/// How much of one recording layer a run gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    /// Set up for this run.
    Configured,
    /// Not set up; the detail says why or what to do.
    NotConfigured,
    /// Reconstructed from other evidence, such as tool calls in model responses.
    Inferred,
    /// Taken without anyone asking.
    Automatic,
    /// Available when asked for, from Studio or MCP.
    Manual,
    /// Deliberately off.
    Disabled,
    /// Not something this adapter or build can observe.
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    pub state: CapabilityState,
    pub detail: String,
}

/// What a run records, decided before launch and stored with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCapabilities {
    pub provider_traffic: Capability,
    pub tool_lifecycle: Capability,
    pub terminal_output: Capability,
    pub workspace_observation: Capability,
    pub recovery_checkpoints: Capability,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// The agent exited on its own; `exit_code` is its status.
    Exited,
    /// The agent was ended by a signal; `signal` is its number.
    Signaled,
    /// The program could not be started.
    FailedToStart,
}

/// One agent launched with `blackbox run`. Arguments are counted, never
/// stored: they can carry credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: i64,
    /// Random logical run identity, 32 hex characters.
    pub uid: String,
    /// The recording session; shared with other clients when attached.
    pub session_id: Option<i64>,
    pub recorder: RecorderMode,
    pub adapter: String,
    /// The executable's file name, without its directory.
    pub program: String,
    pub argument_count: u32,
    pub capabilities: RunCapabilities,
    /// The checkpoint taken just before launch.
    pub checkpoint_event_id: Option<i64>,
    pub pid: Option<u32>,
    pub started_at_ms: i64,
    /// `None` while running, or if Blackbox stopped before the agent did.
    pub ended_at_ms: Option<i64>,
    pub outcome: Option<RunOutcome>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
}

/// One full-text search hit across recorded events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub event_id: i64,
    pub session_id: i64,
    pub branch_id: i64,
    pub created_at_ms: i64,
    pub kind: String,
    pub snippet: String,
}

/// One active spend or error-loop guardrail alert.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardrailAlert {
    pub code: String,
    pub severity: String,
    pub message: String,
}

/// `GET /api/guardrails`: current spend, consecutive error streak, thresholds, and active alerts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardrailStatus {
    pub session_cost_micros: u64,
    pub daily_cost_micros: u64,
    pub consecutive_errors: u32,
    pub max_session_cents: Option<u64>,
    pub max_daily_cents: Option<u64>,
    pub max_consecutive_errors: u32,
    pub alerts: Vec<GuardrailAlert>,
}

/// One project registered in `~/.config/blackbox/projects.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub name: String,
    pub path: String,
    pub port: Option<u16>,
    pub pid: Option<u32>,
    pub running: bool,
    pub last_seen_ms: i64,
}

/// Connection status of a supported coding agent's automatic hooks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentIntegrationStatus {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub description: String,
    pub config_path: Option<String>,
    pub note: Option<String>,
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

    #[test]
    fn gemini_generation_responses_expect_usage() {
        assert!(expects_usage(
            "POST",
            "/v1beta/models/gemini-test:streamGenerateContent?alt=sse",
            200
        ));
        assert!(expects_usage("POST", "/v1internal:generateContent", 200));
        assert!(!expects_usage(
            "POST",
            "/v1beta/models/gemini-test:countTokens",
            200
        ));
    }
}
