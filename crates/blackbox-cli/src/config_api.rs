//! `GET /api/config` and `PUT /api/config`: the dashboard's view of
//! `.blackbox/config.toml`. Saving checks the file with the same rules as
//! `blackbox start` and takes effect at the next start. Flags still override
//! the file, and the file the defaults.
use std::path::PathBuf;

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use blackbox_core::RecorderConfig;
use blackbox_proxy::ApiToken;
use serde::Serialize;

use crate::config::{self, File, Flags, Settings};

#[derive(Clone)]
pub struct ConfigState {
    pub project: PathBuf,
    pub flags: Flags,
    pub running: Settings,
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

fn describe(state: &ConfigState, file: File) -> Result<RecorderConfig, Failure> {
    let next = config::resolve(file.clone(), state.flags.clone())
        .map_err(|e| fail(StatusCode::CONFLICT, e.to_string()))?;
    let defaults = config::resolve(File::default(), Flags::default())
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(RecorderConfig {
        path: format!(".blackbox/{}", config::CONFIG_FILE),
        file,
        running: state.running.clone(),
        next,
        defaults,
        flags: state.flags.names(),
    })
}

async fn read(State(state): State<ConfigState>) -> Result<Json<RecorderConfig>, Failure> {
    let project = state.project.clone();
    let file = tokio::task::spawn_blocking(move || config::load(&project))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| fail(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok(Json(describe(&state, file)?))
}

async fn write(
    State(state): State<ConfigState>,
    Json(file): Json<File>,
) -> Result<Json<RecorderConfig>, Failure> {
    config::check(&file).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    let (project, saved) = (state.project.clone(), file.clone());
    tokio::task::spawn_blocking(move || config::save(&project, &saved))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    Ok(Json(describe(&state, file)?))
}
