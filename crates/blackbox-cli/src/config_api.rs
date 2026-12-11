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
    routing::get,
};
use blackbox_core::RecorderConfig;
use blackbox_proxy::ApiToken;
use serde::Serialize;

use crate::config::{self, File, Flags, Settings};

#[derive(Clone)]
pub struct ConfigState {
    pub project: PathBuf,
    pub flags: Flags,
    pub running: Settings,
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
            .with_state(state),
        token,
    )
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
