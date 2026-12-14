//! `GET /api/config` and `PUT /api/config`: the dashboard's view of
//! `.blackbox/config.toml`. Saving checks the file with the same rules as
//! `blackbox start` and takes effect at the next start. Flags still override
//! the file, and the file the defaults.
//!
//! Saves are serialized, and each must send the revision it read as
//! `If-Match`: a save based on an older read, from another tab or a hand
//! edit, is refused with 412 instead of overwriting the newer file.
use std::{path::PathBuf, sync::Arc};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header::IF_MATCH},
    routing::{get, post},
};
use blackbox_core::{
    AgentIntegrationStatus, GuardrailAlert, GuardrailStatus, ProjectEntry, RecorderConfig,
};
use blackbox_proxy::ApiToken;
use serde::Serialize;

use crate::config::{self, File, Flags, Settings};

#[derive(Clone)]
pub struct ConfigState {
    pub project: PathBuf,
    pub flags: Flags,
    pub running: Settings,
    pub store: blackbox_store::Store,
    pub session_id: i64,
    /// Held while a save checks the revision and replaces the file.
    pub lock: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Serialize)]
struct Problem {
    error: String,
}

type Failure = (StatusCode, Json<Problem>);

fn fail(status: StatusCode, error: impl Into<String>) -> Failure {
    (
        status,
        Json(Problem {
            error: error.into(),
        }),
    )
}

pub fn routes(state: ConfigState, token: ApiToken) -> Router {
    blackbox_proxy::protect(
        Router::new()
            .route("/api/config", get(read).put(write))
            .route("/api/projects", get(projects))
            .route("/api/guardrails", get(guardrails))
            .route("/api/integrations/status", get(integrations_status))
            .route("/api/integrations/connect-all", post(connect_all_agents))
            .route("/api/integrations/test-event", post(send_test_event))
            .with_state(state),
        token,
    )
}

async fn integrations_status() -> Result<Json<Vec<AgentIntegrationStatus>>, Failure> {
    let statuses = tokio::task::spawn_blocking(crate::agent_hooks::integration_statuses)
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(statuses))
}

async fn connect_all_agents() -> Result<Json<Vec<AgentIntegrationStatus>>, Failure> {
    let statuses = tokio::task::spawn_blocking(|| {
        let results = crate::agent_hooks::install_all();
        let mut statuses = crate::agent_hooks::integration_statuses();
        for (name, res) in results {
            if let Err(err) = res
                && let Some(item) = statuses.iter_mut().find(|s| s.name == name)
            {
                item.note = Some(format!("Setup note: {err}"));
            }
        }
        statuses
    })
    .await
    .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(statuses))
}

async fn send_test_event(State(state): State<ConfigState>) -> Result<StatusCode, Failure> {
    let branches = state
        .store
        .branches(state.session_id)
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let branch_id = branches
        .first()
        .map(|b| b.id)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "active branch not found"))?;
    let _ = state
        .store
        .log_event(
            state.session_id,
            branch_id,
            blackbox_core::EventKind::Activity {
                app: "Blackbox".into(),
                event: "QuickCheck".into(),
                model: None,
                tool: Some("Connection Verified".into()),
            },
            None,
        )
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn projects() -> Json<Vec<ProjectEntry>> {
    Json(crate::registry::load_all())
}

async fn guardrails(State(state): State<ConfigState>) -> Result<Json<GuardrailStatus>, Failure> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let day_ago = now_ms - 86_400_000;
    let session_cost_micros = state
        .store
        .cost_micros_since(0, Some(state.session_id))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let daily_cost_micros = state
        .store
        .cost_micros_since(day_ago, None)
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let consecutive_errors = state
        .store
        .consecutive_http_errors(Some(state.session_id))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let g = &state.running.guardrails;
    let mut alerts = Vec::new();
    if let Some(max_cents) = g.max_session_cents {
        let limit_micros = max_cents.saturating_mul(10_000);
        if session_cost_micros >= limit_micros {
            alerts.push(GuardrailAlert {
                code: "session_spend_limit".into(),
                severity: "critical".into(),
                message: format!(
                    "Session spend (${:.2}) reached limit (${:.2})",
                    session_cost_micros as f64 / 1_000_000.0,
                    max_cents as f64 / 100.0
                ),
            });
        }
    }
    if let Some(max_cents) = g.max_daily_cents {
        let limit_micros = max_cents.saturating_mul(10_000);
        if daily_cost_micros >= limit_micros {
            alerts.push(GuardrailAlert {
                code: "daily_spend_limit".into(),
                severity: "critical".into(),
                message: format!(
                    "24h spend (${:.2}) reached daily limit (${:.2})",
                    daily_cost_micros as f64 / 1_000_000.0,
                    max_cents as f64 / 100.0
                ),
            });
        }
    }
    if g.max_consecutive_errors > 0 && consecutive_errors >= g.max_consecutive_errors {
        alerts.push(GuardrailAlert {
            code: "error_loop".into(),
            severity: "warning".into(),
            message: format!(
                "{consecutive_errors} consecutive HTTP errors detected in this session"
            ),
        });
    }

    Ok(Json(GuardrailStatus {
        session_cost_micros,
        daily_cost_micros,
        consecutive_errors,
        max_session_cents: g.max_session_cents,
        max_daily_cents: g.max_daily_cents,
        max_consecutive_errors: g.max_consecutive_errors,
        alerts,
    }))
}

fn describe(state: &ConfigState, file: File, revision: String) -> Result<RecorderConfig, Failure> {
    let next = config::resolve(file.clone(), state.flags.clone())
        .map_err(|e| fail(StatusCode::CONFLICT, e.to_string()))?;
    let defaults = config::resolve(File::default(), Flags::default())
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(RecorderConfig {
        path: format!(".blackbox/{}", config::CONFIG_FILE),
        revision,
        file,
        running: state.running.clone(),
        next,
        defaults,
        flags: state.flags.names(),
    })
}

async fn current(state: &ConfigState) -> Result<(File, String), Failure> {
    let project = state.project.clone();
    tokio::task::spawn_blocking(move || config::load_revision(&project))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| fail(StatusCode::CONFLICT, format!("{e:#}")))
}

async fn read(State(state): State<ConfigState>) -> Result<Json<RecorderConfig>, Failure> {
    let (file, revision) = current(&state).await?;
    Ok(Json(describe(&state, file, revision)?))
}

/// The revision a save is based on, from `If-Match`, with or without quotes.
fn expected(headers: &HeaderMap) -> Result<String, Failure> {
    let value = headers.get(IF_MATCH).ok_or_else(|| {
        fail(
            StatusCode::PRECONDITION_REQUIRED,
            "send the revision from GET /api/config as If-Match",
        )
    })?;
    let text = value
        .to_str()
        .map_err(|_| fail(StatusCode::BAD_REQUEST, "If-Match is not text"))?;
    Ok(text
        .trim()
        .trim_start_matches("W/")
        .trim_matches('"')
        .to_owned())
}

async fn write(
    State(state): State<ConfigState>,
    headers: HeaderMap,
    Json(file): Json<File>,
) -> Result<Json<RecorderConfig>, Failure> {
    let expected = expected(&headers)?;
    config::check(&file).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    let _saving = state.lock.lock().await;
    // A file that no longer parses has changed since any successful read.
    let revision = match current(&state).await {
        Ok((_, revision)) => revision,
        Err(_) => String::new(),
    };
    if revision != expected {
        return Err(fail(
            StatusCode::PRECONDITION_FAILED,
            "the file changed since it was read; reload the settings and try again",
        ));
    }
    let (project, saved) = (state.project.clone(), file.clone());
    tokio::task::spawn_blocking(move || config::save(&project, &saved))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let (file, revision) = current(&state).await?;
    Ok(Json(describe(&state, file, revision)?))
}
