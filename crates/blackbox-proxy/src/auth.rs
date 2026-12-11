//! Per-project access token for the history API and live feed.
//!
//! Loopback binding and the Origin check stop web pages, but any local process
//! could otherwise read recorded traffic or rewind the workspace. Callers send
//! `Authorization: Bearer <token>`; the dashboard gets an HttpOnly cookie by
//! opening `/auth?token=<token>` once. The provider routes stay open, because
//! agents authenticate to their provider, not to Blackbox. This does not stop
//! code that runs as the same OS user, which can read the token file.
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::Arc,
};

use axum::{
    Json,
    extract::{Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

/// File under the project's `.blackbox` directory that holds the token.
pub const TOKEN_FILE: &str = "api-token";

#[derive(Clone)]
pub struct ApiToken(Arc<str>);

impl ApiToken {
    /// Use a fixed token, for embedding and tests.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into().into())
    }

    /// Read `<project>/.blackbox/api-token`, creating it with a fresh random
    /// token (owner-only permissions on Unix) if it does not exist yet. The
    /// token is reused across restarts so dashboard sign-ins survive them.
    pub fn load_or_create(project: &Path) -> io::Result<Self> {
        let path = project.join(".blackbox").join(TOKEN_FILE);
        match fs::read_to_string(&path) {
            Ok(text) if valid(text.trim()) => return Ok(Self::new(text.trim())),
            Ok(_) => fs::remove_file(&path)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(mut file) => {
                file.write_all(token.as_bytes())?;
                file.sync_all()?;
                Ok(Self::new(token))
            }
            // Another process created it first: use theirs.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Ok(Self::new(fs::read_to_string(&path)?.trim()))
            }
            Err(error) => Err(error),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn matches(&self, candidate: &str) -> bool {
        // Compare in constant time for equal lengths.
        let (a, b) = (self.0.as_bytes(), candidate.as_bytes());
        a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

fn valid(token: &str) -> bool {
    token.len() >= 32 && token.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Cookies are shared across ports on one host, so each port gets its own name.
fn cookie_name(headers: &HeaderMap) -> String {
    let port = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.rsplit_once(':'))
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .unwrap_or(80);
    format!("blackbox_token_{port}")
}

fn presented(headers: &HeaderMap) -> Vec<&str> {
    let mut found = Vec::new();
    if let Some(bearer) = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
    {
        found.push(bearer.trim());
    }
    let name = cookie_name(headers);
    for cookies in headers.get_all(header::COOKIE) {
        for pair in cookies.to_str().unwrap_or("").split(';') {
            if let Some((key, value)) = pair.trim().split_once('=')
                && key == name
            {
                found.push(value);
            }
        }
    }
    found
}

pub(crate) async fn require(
    State(token): State<ApiToken>,
    request: Request,
    next: Next,
) -> Response {
    if presented(request.headers())
        .iter()
        .any(|t| token.matches(t))
    {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(json!({
            "error": "Not signed in. Open the dashboard link that `blackbox start` printed, or send the token in .blackbox/api-token as a Bearer header."
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub(crate) struct Login {
    token: String,
}

/// Exchange the printed link's token for a cookie, then load the dashboard.
pub(crate) async fn login(
    State(token): State<ApiToken>,
    headers: HeaderMap,
    Query(login): Query<Login>,
) -> Response {
    if !token.matches(&login.token) {
        return (StatusCode::UNAUTHORIZED, "This Blackbox link is not valid.").into_response();
    }
    let cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000",
        cookie_name(&headers),
        token.as_str()
    );
    (
        StatusCode::SEE_OTHER,
        [
            (header::SET_COOKIE, cookie),
            (header::LOCATION, "/".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
        ],
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_file_is_created_once_and_reused() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(".blackbox")).unwrap();
        let first = ApiToken::load_or_create(root.path()).unwrap();
        assert_eq!(first.as_str().len(), 64);
        let again = ApiToken::load_or_create(root.path()).unwrap();
        assert_eq!(first.as_str(), again.as_str());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = root.path().join(".blackbox").join(TOKEN_FILE);
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn only_the_exact_token_matches() {
        let token = ApiToken::new("a".repeat(64));
        assert!(token.matches(&"a".repeat(64)));
        assert!(!token.matches(&"a".repeat(63)));
        assert!(!token.matches(&format!("{}b", "a".repeat(63))));
    }
}
