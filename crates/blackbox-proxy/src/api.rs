//! The list endpoints return JSON arrays in insertion order. POSTing a name to
//! /api/sessions creates the session and main branch. POSTing a branch_id to
//! its events collection captures a checkpoint of the recorder's project.
//! GET /api/snapshots/{id}/diff accepts an optional base snapshot ID (?base=).
//! POST /api/sessions/{id}/rewind/{event_id} restores that exact checkpoint.
//! GET /api/stats/sessions returns per-session totals without any bodies.
//! GET /api/stats/usage returns totals by provider, model and time, for one
//! session (?session=) or all of them, without any bodies.
//! GET /api/snapshots lists recorded captures, newest first (?limit=, at most
//! 1000). GET /api/snapshots/{id}/restore-preview reports what a full restore
//! would change, without writing. POST /api/snapshots/{id}/restore restores a
//! recorded snapshot, such as a safety snapshot to undo a rewind.
//! GET /api/storage reports sizes and counts. GET /api/gc previews a garbage
//! collection (?prune_older_than_days=); POST /api/gc runs it and requires
//! `"confirm": true`.
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{StatusCode, Uri, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use blackbox_core::{
    Branch, Event, EventKind, GcResult, PrivacyStatus, RecorderStatus, RestorePreview, RunRecord,
    Session, SessionStats, SnapshotDiff, SnapshotManifest, SnapshotRecord, StorageStats,
    UsageStats,
};
use blackbox_store::Store;

use crate::auth::ApiToken;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// History API and live feed, behind `token`. `/auth` trades the printed
/// dashboard link for a cookie.
pub fn routes(store: Store, token: ApiToken) -> Router {
    let api = Router::new()
        .route("/api/sessions", get(sessions).post(create_session))
        .route("/api/sessions/prune-empty", post(prune_empty_sessions))
        .route(
            "/api/sessions/{id}",
            patch(rename_session).delete(delete_session),
        )
        .route("/api/search", get(search))
        .route("/api/stats/sessions", get(session_stats))
        .route("/api/stats/usage", get(usage_stats))
        .route("/api/sessions/{id}/branches", get(branches))
        .route("/api/sessions/{id}/events", get(events).post(checkpoint))
        .route("/api/sessions/{id}/export", get(export_session))
        .route("/api/snapshots/{id}/diff", get(diff))
        .route("/api/sessions/{id}/rewind/{event_id}", post(rewind))
        .route("/api/snapshots", get(snapshots))
        .route("/api/snapshots/{id}/restore-preview", get(restore_preview))
        .route("/api/snapshots/{id}/restore", post(restore))
        .route("/api/storage", get(storage))
        .route("/api/runs", get(runs))
        .route("/api/runs/{id}", get(run))
        .route("/api/gc", get(gc_preview).post(gc_run))
        .route("/ws", get(crate::ws::upgrade))
        .route_layer(middleware::from_fn_with_state(
            token.clone(),
            crate::auth::require,
        ))
        .with_state(store.clone());
    let login = Router::new()
        .route("/auth", get(crate::auth::login))
        .with_state(token.clone());
    let health = Router::new().route("/api/health", get(health));
    let activity = Router::new()
        .route("/api/integrations/antigravity", post(antigravity_activity))
        .route("/api/integrations/agent-activity", post(agent_activity))
        .route_layer(middleware::from_fn_with_state(
            token.clone(),
            crate::auth::require,
        ))
        .with_state(ActivityState {
            store: store.clone(),
            lock: Default::default(),
        });
    api.merge(activity)
        .merge(login)
        .merge(health)
        .layer(middleware::from_fn(check_origin))
}

async fn health() -> Json<serde_json::Value> {
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    session: Option<i64>,
    limit: Option<u32>,
}

async fn search(
    State(store): State<Store>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Vec<blackbox_core::SearchHit>>, ApiError> {
    let limit = query.limit.unwrap_or(40).clamp(1, 200);
    Ok(Json(
        store.search_events(&query.q, query.session, limit).await?,
    ))
}

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
}

async fn export_session(
    State(store): State<Store>,
    Path(session_id): Path<i64>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    let fmt = query.format.as_deref().unwrap_or("md");
    if fmt.eq_ignore_ascii_case("json") {
        let sessions = store.sessions().await?;
        let session = sessions
            .into_iter()
            .find(|s| s.id == session_id)
            .ok_or(ApiError::Client(StatusCode::NOT_FOUND, "session not found"))?;
        let events = store.events(session_id).await?;
        let usage = store.usage_stats(Some(session_id)).await?;
        let body = serde_json::to_string_pretty(&json!({
            "session": session,
            "usage": usage,
            "events": events,
        }))
        .map_err(|_| {
            ApiError::Client(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to serialize session export",
            )
        })?;
        return Ok((
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    &format!("attachment; filename=\"blackbox-session-{session_id}.json\""),
                ),
            ],
            body,
        )
            .into_response());
    }
    let md = store.export_session_markdown(session_id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                &format!("attachment; filename=\"blackbox-session-{session_id}.md\""),
            ),
        ],
        md,
    )
        .into_response())
}

#[derive(Clone)]
struct ActivityState {
    store: Store,
    lock: std::sync::Arc<tokio::sync::Mutex<()>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AntigravityActivity {
    conversation_id: String,
    event: String,
    model: Option<String>,
    tool: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentActivity {
    app: String,
    conversation_id: String,
    event: String,
    model: Option<String>,
    tool: Option<String>,
}

async fn antigravity_activity(
    State(state): State<ActivityState>,
    Json(input): Json<AntigravityActivity>,
) -> Result<StatusCode, ApiError> {
    record_activity(
        state,
        AgentActivity {
            app: "Antigravity".into(),
            conversation_id: input.conversation_id,
            event: input.event,
            model: input.model,
            tool: input.tool,
        },
    )
    .await
}

async fn agent_activity(
    State(state): State<ActivityState>,
    Json(input): Json<AgentActivity>,
) -> Result<StatusCode, ApiError> {
    record_activity(state, input).await
}

async fn record_activity(
    state: ActivityState,
    input: AgentActivity,
) -> Result<StatusCode, ApiError> {
    let valid_event = match input.app.as_str() {
        "Antigravity" => matches!(
            input.event.as_str(),
            "SessionStart"
                | "PreInvocation"
                | "PostInvocation"
                | "PreToolUse"
                | "PostToolUse"
                | "Stop"
        ),
        "Codex" => matches!(
            input.event.as_str(),
            "SessionStart"
                | "UserPromptSubmit"
                | "PostToolUse"
                | "PostModelRequest"
                | "Stop"
                | "SessionEnd"
        ),
        "Claude Code" => matches!(
            input.event.as_str(),
            "SessionStart"
                | "UserPromptSubmit"
                | "PostToolUse"
                | "PostToolUseFailure"
                | "Stop"
                | "SessionEnd"
        ),
        "Gemini CLI" => matches!(
            input.event.as_str(),
            "SessionStart" | "BeforeAgent" | "AfterAgent" | "AfterTool" | "SessionEnd"
        ),
        _ => false,
    };
    if input.conversation_id.is_empty()
        || input.conversation_id.len() > 128
        || !input
            .conversation_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || !valid_event
        || input.model.as_ref().is_some_and(|s| s.len() > 200)
        || input.tool.as_ref().is_some_and(|s| s.len() > 200)
    {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "invalid agent activity",
        ));
    }
    // Keep one continuous timeline per AI app so users don't drown in duplicate sessions.
    let _guard = state.lock.lock().await;
    let (session, branch) = state.store.find_or_create_session(&input.app).await?;
    state
        .store
        .log_event(
            session.id,
            branch.id,
            EventKind::Activity {
                app: input.app,
                event: input.event,
                model: input.model,
                tool: input.tool,
            },
            None,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What `/api/recorder` reports besides the live budget figures.
#[derive(Clone)]
pub(crate) struct RecorderInfo {
    pub budget: crate::budget::Budget,
    pub session_id: i64,
    pub branch_id: i64,
    pub started_at_ms: i64,
    pub redact: bool,
    /// The address the server listens on, when the caller reported it.
    pub listen: Option<std::net::SocketAddr>,
    pub executable: Option<String>,
    pub quota: Option<std::sync::Arc<crate::quota::Quota>>,
    pub store: Store,
}

/// `GET /api/recorder`: where the proxy records, its memory budget and what it dropped.
pub(crate) fn recorder_routes(info: RecorderInfo, token: ApiToken) -> Router {
    Router::new()
        .route("/api/recorder", get(recorder_status))
        .route("/api/privacy", get(privacy))
        .route_layer(middleware::from_fn_with_state(token, crate::auth::require))
        .with_state(info)
        .layer(middleware::from_fn(check_origin))
}

async fn recorder_status(State(info): State<RecorderInfo>) -> Json<RecorderStatus> {
    let budget = info.budget.stats();
    let quota = info.quota.as_ref().map(|q| q.stats());
    Json(RecorderStatus {
        project: info.store.project_root().display().to_string(),
        executable: info.executable.clone(),
        session_id: info.session_id,
        branch_id: info.branch_id,
        started_at_ms: info.started_at_ms,
        redact: info.redact,
        budget_bytes: budget.budget_bytes,
        reserved_bytes: budget.reserved_bytes,
        high_water_bytes: budget.high_water_bytes,
        omitted_for_budget: budget.omitted_for_budget,
        omitted_for_queue: budget.omitted_for_queue,
        rejected_uploads: budget.rejected_uploads,
        storage_quota_bytes: quota.as_ref().map(|q| q.quota_bytes),
        stored_bytes: quota.as_ref().and_then(|q| q.stored_bytes),
        omitted_for_quota: quota.map_or(0, |q| q.omitted),
    })
}

async fn privacy(State(info): State<RecorderInfo>) -> Result<Json<PrivacyStatus>, ApiError> {
    Ok(Json(PrivacyStatus {
        token_required: true,
        listen: info.listen.map(|a| a.to_string()),
        loopback_only: info.listen.map(|a| a.ip().is_loopback()),
        redact: info.redact,
        exclusions: info.store.exclusion_status().await?,
    }))
}

// Browser POSTs can mutate the local filesystem, and WS bypasses browser CORS.
// Native clients normally omit Origin. Browser UIs can mount this same router.
pub(super) async fn check_origin(request: Request, next: Next) -> Response {
    let host = request.uri().authority().cloned().or_else(|| {
        request
            .headers()
            .get(header::HOST)?
            .to_str()
            .ok()?
            .parse::<Authority>()
            .ok()
    });
    let Some(host) = host else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let name = host.host().trim_matches(['[', ']']);
    if !name.eq_ignore_ascii_case("localhost")
        && !name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(origin) = request.headers().get(header::ORIGIN) {
        let uri = origin.to_str().ok().and_then(|s| s.parse::<Uri>().ok());
        let allowed = uri.as_ref().is_some_and(|u| {
            u.scheme_str() == Some("http")
                && u.authority()
                    .is_some_and(|a| a.as_str().eq_ignore_ascii_case(host.as_str()))
        });
        if !allowed {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    next.run(request).await
}

#[derive(Debug, thiserror::Error)]
enum ApiError {
    #[error(transparent)]
    Store(#[from] blackbox_store::Error),
    #[error("{1}")]
    Client(StatusCode, &'static str),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Client(status, message) => (status, message),
            Self::Store(blackbox_store::Error::NoSnapshot { .. }) => {
                (StatusCode::CONFLICT, "event has no snapshot")
            }
            Self::Store(blackbox_store::Error::WorkspaceChanged) => (
                StatusCode::CONFLICT,
                "the project changed since the preview; preview the restore again",
            ),
            Self::Store(ref err) if err.is_not_found() => {
                (StatusCode::NOT_FOUND, "resource not found")
            }
            err => {
                tracing::error!(error = %err, "recorder API operation failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "recorder operation failed",
                )
            }
        };
        (status, Json(json!({"error": message}))).into_response()
    }
}

async fn sessions(State(store): State<Store>) -> Result<Json<Vec<Session>>, ApiError> {
    Ok(Json(store.sessions().await?))
}

#[derive(Deserialize)]
struct RenameSession {
    name: String,
}

async fn rename_session(
    State(store): State<Store>,
    Path(session_id): Path<i64>,
    Json(body): Json<RenameSession>,
) -> Result<Json<Session>, ApiError> {
    let name = body.name.trim();
    if name.is_empty() || name.len() > 200 {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "session name must be between 1 and 200 characters",
        ));
    }
    Ok(Json(store.rename_session(session_id, name).await?))
}

async fn delete_session(
    State(store): State<Store>,
    Path(session_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    store.delete_session(session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
struct PruneEmptyBody {
    keep_session_id: Option<i64>,
}

async fn prune_empty_sessions(
    State(store): State<Store>,
    body: Option<Json<PruneEmptyBody>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let keep = body.and_then(|Json(b)| b.keep_session_id);
    let deleted = store.prune_empty_sessions(keep).await?;
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize)]
struct UsageQuery {
    session: Option<i64>,
}

async fn usage_stats(
    State(store): State<Store>,
    Query(query): Query<UsageQuery>,
) -> Result<Json<UsageStats>, ApiError> {
    if let Some(id) = query.session
        && !store.sessions().await?.iter().any(|s| s.id == id)
    {
        return Err(ApiError::Client(StatusCode::NOT_FOUND, "session not found"));
    }
    Ok(Json(store.usage_stats(query.session).await?))
}

async fn session_stats(State(store): State<Store>) -> Result<Json<Vec<SessionStats>>, ApiError> {
    Ok(Json(store.session_stats().await?))
}

#[derive(Deserialize)]
struct NewSession {
    name: String,
}

#[derive(Serialize)]
struct CreatedSession {
    session: Session,
    branch: Branch,
}

/// Longest accepted session name, in characters.
const MAX_SESSION_NAME: usize = 200;

async fn create_session(
    State(store): State<Store>,
    Json(input): Json<NewSession>,
) -> Result<(StatusCode, Json<CreatedSession>), ApiError> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "session name is empty",
        ));
    }
    if name.chars().count() > MAX_SESSION_NAME {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "session name is longer than 200 characters",
        ));
    }
    let (session, branch) = store.create_session(name).await?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedSession { session, branch }),
    ))
}

async fn branches(
    State(store): State<Store>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<Branch>>, ApiError> {
    store.session(id).await?;
    Ok(Json(store.branches(id).await?))
}

/// Events returned when no `limit` is given, and the most allowed.
const EVENTS_DEFAULT: u32 = 2000;
const EVENTS_MAX: u32 = 5000;

#[derive(Deserialize)]
struct EventsQuery {
    limit: Option<u32>,
    /// Only events older than this event `id`, to page back.
    before: Option<i64>,
}

/// The newest events of a session, oldest first. A full page means older
/// events may remain: ask again with `before` set to the first ID.
async fn events(
    State(store): State<Store>,
    Path(id): Path<i64>,
    Query(query): Query<EventsQuery>,
) -> Result<Json<Vec<Event>>, ApiError> {
    let limit = query.limit.unwrap_or(EVENTS_DEFAULT);
    if !(1..=EVENTS_MAX).contains(&limit) {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "limit must be from 1 to 5000",
        ));
    }
    store.session(id).await?;
    Ok(Json(store.events_page(id, query.before, limit).await?))
}

#[derive(Deserialize)]
struct Checkpoint {
    branch_id: i64,
}

async fn checkpoint(
    State(store): State<Store>,
    Path(id): Path<i64>,
    Json(input): Json<Checkpoint>,
) -> Result<(StatusCode, Json<Event>), ApiError> {
    store.branch(id, input.branch_id).await?;
    let (_, event) = store.checkpoint(id, input.branch_id, "checkpoint").await?;
    Ok((StatusCode::CREATED, Json(event)))
}

#[derive(Deserialize)]
struct DiffQuery {
    base: Option<String>,
}

async fn diff(
    State(store): State<Store>,
    Path(id): Path<String>,
    Query(query): Query<DiffQuery>,
) -> Result<Json<SnapshotDiff>, ApiError> {
    let manifest = store.load_snapshot(&id).await?;
    let base_id = match query.base {
        Some(base) if base.is_empty() => None,
        Some(base) => Some(base),
        None => store.previous_snapshot(&id).await?,
    };
    let base = match &base_id {
        Some(other) => store.load_snapshot(other).await?,
        None => SnapshotManifest::default(),
    };
    let changes = store.diff_snapshots(&base, &manifest).await?;
    Ok(Json(SnapshotDiff {
        snapshot_id: id,
        base_id,
        changes,
    }))
}

#[derive(Serialize)]
struct Restored {
    safety_snapshot_id: String,
    session_id: i64,
    event_id: i64,
    snapshot_id: String,
}

#[derive(Deserialize)]
struct SnapshotsQuery {
    limit: Option<u32>,
    /// Only captures older than this capture `id`, to page back.
    before: Option<i64>,
    /// Only captures with this label, such as `pre_rewind_safety`.
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunsQuery {
    limit: Option<u32>,
    /// Only runs older than this run `id`, to page back.
    before: Option<i64>,
}

/// `GET /api/runs`: agents launched with `blackbox run`, newest first.
async fn runs(
    State(store): State<Store>,
    Query(query): Query<RunsQuery>,
) -> Result<Json<Vec<RunRecord>>, ApiError> {
    let limit = query.limit.unwrap_or(50);
    if !(1..=500).contains(&limit) {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "limit must be from 1 to 500",
        ));
    }
    Ok(Json(store.runs_page(query.before, limit).await?))
}

async fn run(State(store): State<Store>, Path(id): Path<i64>) -> Result<Json<RunRecord>, ApiError> {
    Ok(Json(store.run(id).await?))
}

async fn snapshots(
    State(store): State<Store>,
    Query(query): Query<SnapshotsQuery>,
) -> Result<Json<Vec<SnapshotRecord>>, ApiError> {
    let limit = query.limit.unwrap_or(200);
    if !(1..=1000).contains(&limit) {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "limit must be from 1 to 1000",
        ));
    }
    if query
        .label
        .as_ref()
        .is_some_and(|l| l.is_empty() || l.len() > 64)
    {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "label must be 1 to 64 characters",
        ));
    }
    Ok(Json(
        store
            .captures_page(query.label.as_deref(), query.before, limit)
            .await?,
    ))
}

/// Snapshot IDs in paths are full 64-character hashes.
fn snapshot_id(id: &str) -> Result<(), ApiError> {
    if id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "snapshot ID must be 64 lowercase hex characters",
        ))
    }
}

async fn restore_preview(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> Result<Json<RestorePreview>, ApiError> {
    snapshot_id(&id)?;
    Ok(Json(store.restore_preview(&id).await?))
}

#[derive(Serialize)]
struct SnapshotRestored {
    snapshot_id: String,
    safety_snapshot_id: String,
}

#[derive(Deserialize)]
struct RestoreQuery {
    /// The `workspace` fingerprint from the preview. With it, the restore is
    /// refused with 409 if the project changed since the preview.
    workspace: Option<String>,
}

async fn restore(
    State(store): State<Store>,
    Path(id): Path<String>,
    Query(query): Query<RestoreQuery>,
) -> Result<Json<SnapshotRestored>, ApiError> {
    snapshot_id(&id)?;
    let safety = match query.workspace {
        Some(workspace) => {
            if workspace.len() != 64 || !workspace.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ApiError::Client(
                    StatusCode::BAD_REQUEST,
                    "workspace must be the 64-character fingerprint from the preview",
                ));
            }
            store.restore_snapshot_previewed(&id, &workspace).await?
        }
        None => store.restore_snapshot(&id).await?,
    };
    Ok(Json(SnapshotRestored {
        snapshot_id: id,
        safety_snapshot_id: safety.snapshot_id,
    }))
}

async fn storage(State(store): State<Store>) -> Result<Json<StorageStats>, ApiError> {
    Ok(Json(store.storage_stats().await?))
}

#[derive(Deserialize)]
struct GcQuery {
    prune_older_than_days: Option<u32>,
}

#[derive(Deserialize)]
struct GcRequest {
    prune_older_than_days: Option<u32>,
    #[serde(default)]
    confirm: bool,
}

const MAX_PRUNE_DAYS: u32 = 36_500;

async fn collect(store: &Store, days: Option<u32>, dry_run: bool) -> Result<GcResult, ApiError> {
    let cutoff = match days {
        None => None,
        Some(days @ 1..=MAX_PRUNE_DAYS) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            Some(now - i64::from(days) * 86_400_000)
        }
        Some(_) => {
            return Err(ApiError::Client(
                StatusCode::BAD_REQUEST,
                "prune_older_than_days must be from 1 to 36500",
            ));
        }
    };
    let report = store.collect_garbage(cutoff, dry_run).await?;
    Ok(GcResult {
        dry_run,
        prune_older_than_days: days,
        captures_removed: report.captures_removed,
        snapshots_removed: report.snapshots_removed,
        objects_removed: report.objects_removed,
        bytes_freed: report.bytes_freed,
    })
}

async fn gc_preview(
    State(store): State<Store>,
    Query(query): Query<GcQuery>,
) -> Result<Json<GcResult>, ApiError> {
    Ok(Json(
        collect(&store, query.prune_older_than_days, true).await?,
    ))
}

async fn gc_run(
    State(store): State<Store>,
    Json(request): Json<GcRequest>,
) -> Result<Json<GcResult>, ApiError> {
    if !request.confirm {
        return Err(ApiError::Client(
            StatusCode::BAD_REQUEST,
            "deleting needs \"confirm\": true",
        ));
    }
    Ok(Json(
        collect(&store, request.prune_older_than_days, false).await?,
    ))
}

async fn rewind(
    State(store): State<Store>,
    Path((session_id, event_id)): Path<(i64, i64)>,
) -> Result<Json<Restored>, ApiError> {
    let (snapshot_id, safety) = store.rewind_with_safety(session_id, event_id).await?;
    Ok(Json(Restored {
        safety_snapshot_id: safety.snapshot_id,
        session_id,
        event_id,
        snapshot_id,
    }))
}
