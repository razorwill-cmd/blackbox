//! The list endpoints return JSON arrays in insertion order. POSTing a name to
//! /api/sessions creates the session and main branch. POSTing a branch_id to
//! its events collection captures a checkpoint of the recorder's project.
//! GET /api/snapshots/{id}/diff accepts an optional base snapshot ID (?base=).
//! POST /api/sessions/{id}/rewind/{event_id} restores that exact checkpoint.
//! GET /api/stats/sessions returns per-session totals without any bodies.
//! GET /api/stats/usage returns totals by provider, model and time, for one
//! session (?session=) or all of them, without any bodies.
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{StatusCode, Uri, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blackbox_core::{
    Branch, Event, RecorderStatus, Session, SessionStats, SnapshotDiff, SnapshotManifest,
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
        .route("/api/stats/sessions", get(session_stats))
        .route("/api/stats/usage", get(usage_stats))
        .route("/api/sessions/{id}/branches", get(branches))
        .route("/api/sessions/{id}/events", get(events).post(checkpoint))
        .route("/api/snapshots/{id}/diff", get(diff))
        .route("/api/sessions/{id}/rewind/{event_id}", post(rewind))
        .route("/ws", get(crate::ws::upgrade))
        .route_layer(middleware::from_fn_with_state(
            token.clone(),
            crate::auth::require,
        ))
        .with_state(store);
    let login = Router::new()
        .route("/auth", get(crate::auth::login))
        .with_state(token);
    api.merge(login).layer(middleware::from_fn(check_origin))
}

/// What `/api/recorder` reports besides the live budget figures.
#[derive(Clone)]
pub(crate) struct RecorderInfo {
    pub budget: crate::budget::Budget,
    pub session_id: i64,
    pub branch_id: i64,
    pub started_at_ms: i64,
    pub redact: bool,
}

/// `GET /api/recorder`: where the proxy records, its memory budget and what it dropped.
pub(crate) fn recorder_routes(info: RecorderInfo, token: ApiToken) -> Router {
    Router::new()
        .route("/api/recorder", get(recorder_status))
        .route_layer(middleware::from_fn_with_state(token, crate::auth::require))
        .with_state(info)
        .layer(middleware::from_fn(check_origin))
}

async fn recorder_status(State(info): State<RecorderInfo>) -> Json<RecorderStatus> {
    let budget = info.budget.stats();
    Json(RecorderStatus {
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
    })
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

async fn events(
    State(store): State<Store>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<Event>>, ApiError> {
    store.session(id).await?;
    Ok(Json(store.events(id).await?))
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
