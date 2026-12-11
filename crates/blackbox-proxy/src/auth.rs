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
    /// token if it does not exist yet. The token is reused across restarts so
    /// dashboard sign-ins survive them.
    ///
    /// A new token is written to a private temporary file and published with a
    /// hard link, which fails if the file already exists. Readers therefore
    /// never see a partial token, and simultaneous starts agree on one winner.
    /// An existing token must be a regular file; on Unix its permissions are
    /// tightened to owner-only.
    pub fn load_or_create(project: &Path) -> io::Result<Self> {
        let dir = project.join(".blackbox");
        let path = dir.join(TOKEN_FILE);
        if let Some(token) = Self::read_existing(&path)? {
            return Ok(token);
        }
        let token = random_hex()?;
        let temp = dir.join(format!("{TOKEN_FILE}.{}.tmp", random_hex()?));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let written = options.open(&temp).and_then(|mut file| {
            file.write_all(token.as_bytes())?;
            file.sync_all()
        });
        let published = written.and_then(|()| match fs::hard_link(&temp, &path) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            other => other.map(|()| true),
        });
        let _ = fs::remove_file(&temp);
        if published? {
            return Ok(Self::new(token));
        }
        // Another process published first. Its file is complete: use it.
        Self::read_existing(&path)?
            .ok_or_else(|| io::Error::other(format!("{} is not a valid token", path.display())))
    }

    fn read_existing(path: &Path) -> io::Result<Option<Self>> {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !meta.file_type().is_file() {
            return Err(io::Error::other(format!(
                "{} must be a regular file, not a link or directory",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            }
        }
        let text = fs::read_to_string(path)?;
        if valid(text.trim()) {
            Ok(Some(Self::new(text.trim())))
        } else {
            Err(io::Error::other(format!(
                "{} does not hold a valid token; delete it to create a new one",
                path.display()
            )))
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

fn random_hex() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn valid(token: &str) -> bool {
    token.len() >= 32 && token.bytes().all(|b| b.is_ascii_alphanumeric())
}

const COOKIE_PREFIX: &str = "blackbox_token_";

/// Cookies are shared across ports on one host, so each port gets its own name.
/// That avoids collisions between recorders; it is not isolation.
fn cookie_name(headers: &HeaderMap) -> String {
    let port = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.rsplit_once(':'))
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .unwrap_or(80);
    format!("{COOKIE_PREFIX}{port}")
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

/// Remove Blackbox sign-in cookies (for any port) and a Bearer header that
/// carries this recorder's token. Provider keys and other cookies pass through.
pub(crate) fn strip_local_credentials(headers: &mut HeaderMap, token: &ApiToken) {
    let kept: Vec<String> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| {
            let pairs: Vec<&str> = value
                .to_str()
                .ok()?
                .split(';')
                .map(str::trim)
                .filter(|pair| !pair.is_empty() && !pair.starts_with(COOKIE_PREFIX))
                .collect();
            (!pairs.is_empty()).then(|| pairs.join("; "))
        })
        .collect();
    headers.remove(header::COOKIE);
    for value in kept {
        if let Ok(value) = value.parse() {
            headers.append(header::COOKIE, value);
        }
    }
    let ours = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .is_some_and(|bearer| token.matches(bearer.trim()));
    if ours {
        headers.remove(header::AUTHORIZATION);
    }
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
    fn simultaneous_starts_agree_on_one_complete_token() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(".blackbox")).unwrap();
        let tokens: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| scope.spawn(|| ApiToken::load_or_create(root.path()).unwrap()))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap().as_str().to_owned())
                .collect()
        });
        assert!(tokens.iter().all(|t| t == &tokens[0] && t.len() == 64));
        // No temporary files are left behind.
        let names: Vec<_> = fs::read_dir(root.path().join(".blackbox"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [TOKEN_FILE]);
    }

    #[test]
    fn unsafe_or_invalid_token_files_are_refused_or_tightened() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(".blackbox");
        fs::create_dir(&dir).unwrap();
        let path = dir.join(TOKEN_FILE);
        fs::write(&path, "short").unwrap();
        assert!(ApiToken::load_or_create(root.path()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "short");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let token = "a".repeat(64);
            fs::write(&path, &token).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                ApiToken::load_or_create(root.path()).unwrap().as_str(),
                token
            );
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::remove_file(&path).unwrap();
            let target = dir.join("elsewhere");
            fs::write(&target, &token).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(ApiToken::load_or_create(root.path()).is_err());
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
