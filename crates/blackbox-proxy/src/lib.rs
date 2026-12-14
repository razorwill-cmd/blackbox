//! Recorder REST API, live WebSocket feed, and streaming provider routes. Mount the returned router on an Axum server for
//! the active recording branch. Upstream URLs are API roots, without "/v1".
mod api;
mod auth;
mod budget;
mod capture;
mod pricing;
mod quota;
mod redact;
mod usage;
mod ws;

pub use api::routes as history_router;
pub use auth::{ApiToken, TOKEN_FILE};
pub use budget::{BudgetStats, DEFAULT_MEMORY_BUDGET, MIN_MEMORY_BUDGET};
pub use quota::MIN_STORAGE_QUOTA;
use tokio_util::task::TaskTracker;

use axum::{
    Router,
    body::{Body, Bytes, HttpBody},
    extract::{Request, State},
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use blackbox_core::{Branch, EventKind, HttpMetadata};
use blackbox_store::Store;
use budget::{Budget, Reservation};
use capture::{Capture, RECORD_LIMIT, tee};
use futures_util::{StreamExt, pin_mut, stream};
use reqwest::{Client, Url};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

#[derive(Clone, Copy, Debug)]
pub struct Upstreams<'a> {
    pub openai: &'a str,
    pub anthropic: &'a str,
    pub llama: &'a str,
}

impl Default for Upstreams<'_> {
    fn default() -> Self {
        Self {
            openai: "https://api.openai.com",
            anthropic: "https://api.anthropic.com",
            llama: "http://127.0.0.1:8080",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    CaptureIo(#[from] std::io::Error),
    #[error("invalid upstream HTTP base URL for {0}")]
    Upstream(&'static str),
    #[error(transparent)]
    Client(#[from] reqwest::Error),
    #[error(transparent)]
    Store(#[from] blackbox_store::Error),
    #[error(transparent)]
    Worker(#[from] tokio::task::JoinError),
}

#[derive(Clone, Copy)]
enum Provider {
    OpenAi,
    Codex,
    CodexApi,
    Gemini,
    GeminiCodeAssist,
    Anthropic,
    Llama,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Codex => "codex",
            Self::CodexApi => "codex-api",
            Self::Gemini => "gemini",
            Self::GeminiCodeAssist => "gemini-code-assist",
            Self::Anthropic => "anthropic",
            Self::Llama => "llama",
        }
    }
}

#[derive(Clone)]
struct Proxy {
    client: Client,
    recordings: TaskTracker,
    finalizing: Arc<Semaphore>,
    budget: Budget,
    redact: bool,
    quota: Option<Arc<quota::Quota>>,
    base: String,
    provider: Provider,
    store: Store,
    session_id: i64,
    branch_id: i64,
    token: ApiToken,
}

/// Forward provider-prefixed requests to fixed origins, recording to `branch`.
/// The history API and live feed require `token`; provider routes do not.
pub fn router(
    store: Store,
    branch: &Branch,
    upstreams: Upstreams<'_>,
    token: ApiToken,
) -> Result<Router, Error> {
    Ok(RecordingProxy::new(upstreams)?.router(store, branch, token))
}

/// A configured proxy and the background recording tasks it owns.
pub struct RecordingProxy {
    client: Client,
    origins: [(Provider, Url); 7],
    recordings: TaskTracker,
    finalizing: Arc<Semaphore>,
    budget: Budget,
    redact: bool,
    listen: Option<std::net::SocketAddr>,
    executable: Option<String>,
    quota: Option<Arc<quota::Quota>>,
}

/// Captured bodies are parsed and persisted at most this many at a time.
const FINALIZERS: usize = 2;

/// Inference requests are read whole so their tools can be checked before
/// dispatch. Larger ones are refused with 413. Their bytes, and the memory to
/// decode and parse them, come from the shared memory budget; an upload that
/// cannot get it within `ADMISSION_WAIT` is refused with 503.
pub const MAX_INFERENCE_REQUEST: usize = 64 * 1024 * 1024;

/// Whether `base` can be an upstream: an http or https URL with a host and
/// no query or fragment.
pub fn valid_upstream(base: &str) -> bool {
    Url::parse(base).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// Put `router` behind the same token and origin checks as the history API.
pub fn protect(router: Router, token: ApiToken) -> Router {
    router
        .route_layer(axum::middleware::from_fn_with_state(token, auth::require))
        .layer(axum::middleware::from_fn(api::check_origin))
}

impl RecordingProxy {
    pub fn new(upstreams: Upstreams<'_>) -> Result<Self, Error> {
        fn origin(provider: Provider, base: &str) -> Result<(Provider, Url), Error> {
            if !valid_upstream(base) {
                return Err(Error::Upstream(provider.name()));
            }
            let url = Url::parse(base).map_err(|_| Error::Upstream(provider.name()))?;
            Ok((provider, url))
        }
        let origins = [
            origin(Provider::OpenAi, upstreams.openai)?,
            origin(Provider::Codex, "https://chatgpt.com/backend-api/codex")?,
            origin(
                Provider::Gemini,
                "https://generativelanguage.googleapis.com",
            )?,
            origin(
                Provider::GeminiCodeAssist,
                "https://cloudcode-pa.googleapis.com",
            )?,
            origin(
                Provider::CodexApi,
                &format!("{}/v1", upstreams.openai.trim_end_matches('/')),
            )?,
            origin(Provider::Anthropic, upstreams.anthropic)?,
            origin(Provider::Llama, upstreams.llama)?,
        ];
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()?;
        Ok(Self {
            client,
            origins,
            recordings: TaskTracker::new(),
            finalizing: Arc::new(Semaphore::new(FINALIZERS)),
            budget: Budget::new(DEFAULT_MEMORY_BUDGET),
            redact: true,
            listen: None,
            executable: None,
            quota: None,
        })
    }

    /// Override the two Gemini origins, for a compatible gateway or test server.
    pub fn with_gemini_upstreams(mut self, api: &str, code_assist: &str) -> Result<Self, Error> {
        for (provider, base) in [
            (Provider::Gemini, api),
            (Provider::GeminiCodeAssist, code_assist),
        ] {
            if !valid_upstream(base) {
                return Err(Error::Upstream(provider.name()));
            }
            let url = Url::parse(base).map_err(|_| Error::Upstream(provider.name()))?;
            let entry = self
                .origins
                .iter_mut()
                .find(|(p, _)| p.name() == provider.name())
                .expect("Gemini route is initialized");
            entry.1 = url;
        }
        Ok(self)
    }

    /// Bound what recording may hold in memory across all exchanges, in bytes.
    /// Values below `MIN_MEMORY_BUDGET` are raised to it.
    pub fn with_memory_budget(mut self, bytes: u64) -> Self {
        self.budget = Budget::new(bytes.max(MIN_MEMORY_BUDGET));
        self
    }

    /// Store bodies and URLs exactly as sent instead of masking credentials.
    pub fn without_redaction(mut self) -> Self {
        self.redact = false;
        self
    }

    /// Report the address the server listens on at `/api/privacy`.
    pub fn with_listen_address(mut self, address: std::net::SocketAddr) -> Self {
        self.listen = Some(address);
        self
    }

    /// Store bodies as size placeholders once the project's stored history
    /// reaches `bytes`. Checkpoints and usage are still recorded.
    pub fn with_storage_quota(mut self, bytes: u64) -> Self {
        self.quota = Some(quota::Quota::new(bytes));
        self
    }

    /// Report the running executable at `/api/recorder`, for setup commands.
    pub fn with_executable(mut self, path: impl Into<String>) -> Self {
        self.executable = Some(path.into());
        self
    }

    /// Current use of the memory budget, also served at `/api/recorder`.
    pub fn memory_stats(&self) -> BudgetStats {
        self.budget.stats()
    }

    pub fn router(&self, store: Store, branch: &Branch, token: ApiToken) -> Router {
        if let Some(quota) = &self.quota {
            quota.watch(store.clone());
        }
        let mut app = history_router(store.clone(), token.clone()).merge(api::recorder_routes(
            api::RecorderInfo {
                budget: self.budget.clone(),
                session_id: branch.session_id,
                branch_id: branch.id,
                started_at_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64),
                redact: self.redact,
                listen: self.listen,
                executable: self.executable.clone(),
                quota: self.quota.clone(),
                store: store.clone(),
            },
            token.clone(),
        ));
        for (provider, url) in &self.origins {
            let state = Proxy {
                client: self.client.clone(),
                recordings: self.recordings.clone(),
                finalizing: self.finalizing.clone(),
                budget: self.budget.clone(),
                redact: self.redact,
                quota: self.quota.clone(),
                base: url.as_str().trim_end_matches('/').into(),
                provider: *provider,
                store: store.clone(),
                session_id: branch.session_id,
                branch_id: branch.id,
                token: token.clone(),
            };
            app = app.nest(
                &format!("/{}", provider.name()),
                Router::new()
                    .fallback(forward)
                    .layer(axum::middleware::from_fn(api::check_origin))
                    .with_state(state),
            );
        }
        app
    }

    /// After HTTP shutdown, wait for the final capture writes to commit.
    pub async fn finish(self) {
        self.recordings.close();
        self.recordings.wait().await;
    }
}

fn end_to_end(mut headers: HeaderMap) -> HeaderMap {
    let nominated: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .flat_map(|v| v.as_bytes().split(|&b| b == b','))
        .filter_map(|name| HeaderName::from_bytes(name.trim_ascii()).ok())
        .collect();
    for name in nominated {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
    headers
}

fn metadata(method: &Method, path: &str, headers: &HeaderMap) -> HttpMetadata {
    let text = |name: HeaderName| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    HttpMetadata {
        method: method.to_string(),
        path_and_query: path.into(),
        content_type: text(header::CONTENT_TYPE),
        content_encoding: text(header::CONTENT_ENCODING),
        complete: false,
    }
}

/// Why an inference upload could not be read.
#[derive(Debug, PartialEq)]
enum Upload {
    TooLarge,
    Busy,
    Incomplete,
}

/// Read a whole inference upload. The reservation always covers the buffer's
/// allocation, not just its length: a declared size is allocated exactly, and
/// a chunked upload grows by doubling with the budget reserved first.
async fn read_upload<S, E>(
    upload: S,
    declared: Option<u64>,
    budget: &Budget,
    deadline: tokio::time::Instant,
) -> Result<(Vec<u8>, Reservation), Upload>
where
    S: futures_util::Stream<Item = Result<Bytes, E>>,
{
    let mut held = match declared {
        Some(len) => budget
            .reserve_until(len, 0, deadline)
            .await
            .ok_or(Upload::Busy)?,
        None => Reservation::default(),
    };
    let mut buffer: Vec<u8> = Vec::with_capacity(held.bytes() as usize);
    futures_util::pin_mut!(upload);
    while let Some(chunk) = upload.next().await {
        let chunk = chunk.map_err(|_| Upload::Incomplete)?;
        let needed = buffer.len() + chunk.len();
        if needed > MAX_INFERENCE_REQUEST {
            return Err(Upload::TooLarge);
        }
        if needed > buffer.capacity() {
            let target = needed
                .max(buffer.capacity().saturating_mul(2))
                .min(MAX_INFERENCE_REQUEST);
            let more = (target as u64).saturating_sub(held.bytes());
            if more > 0 {
                let reservation = budget
                    .reserve_until(more, held.bytes(), deadline)
                    .await
                    .ok_or(Upload::Busy)?;
                held.merge(reservation);
            }
            // Only as much as is reserved, but always enough for this chunk.
            let allowed = (held.bytes() as usize).max(needed);
            buffer.reserve_exact(target.min(allowed) - buffer.len());
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok((buffer, held))
}

fn too_large() -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        format!(
            "inference request exceeds the {} MiB proxy limit",
            MAX_INFERENCE_REQUEST >> 20
        ),
    )
        .into_response()
}

fn busy(budget: &Budget) -> Response {
    budget.note_rejected_upload();
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        "recorder memory budget is full; retry shortly",
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("5"));
    response
}

fn content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

enum RequestBody {
    /// Already buffered and inspected before dispatch. The reservation covers
    /// the parsed value until it is stored.
    Ready(Value, HttpMetadata, Reservation, u64),
    Streamed(Capture, HttpMetadata),
}

struct RecordedRequest {
    id: i64,
    snapshot_id: Option<String>,
}

impl Proxy {
    /// The body to store: itself, or a size placeholder over the storage quota.
    /// Bodies already left out keep their own reason.
    fn within_quota(&self, body: Value, bytes: u64) -> Value {
        match &self.quota {
            Some(quota) if quota.over() && !capture::is_placeholder(&body) => {
                quota.placeholder(bytes)
            }
            _ => body,
        }
    }

    /// Mask credentials in a body and its URL before they are stored.
    async fn masked(
        &self,
        mut body: Value,
        mut http: HttpMetadata,
    ) -> Result<(Value, HttpMetadata), Error> {
        if !self.redact {
            return Ok((body, http));
        }
        Ok(tokio::task::spawn_blocking(move || {
            redact::value(&mut body);
            http.path_and_query = redact::path_and_query(&http.path_and_query);
            (body, http)
        })
        .await?)
    }

    fn record_request(
        &self,
        source: RequestBody,
        snapshot_id: Option<String>,
    ) -> JoinHandle<Result<RecordedRequest, Error>> {
        let proxy = self.clone();
        self.recordings.spawn(async move {
            let source = match source {
                RequestBody::Ready(body, http, held, bytes) => Ok((body, http, held, bytes)),
                RequestBody::Streamed(capture, http) => Err((capture.collect().await?, http)),
            };
            let _permit = proxy.finalizing.acquire().await.expect("never closed");
            let (body, http, _held, bytes) = match source {
                Ok(ready) => ready,
                Err((collected, http)) => {
                    let recorded = collected.record(http, None, &proxy.budget).await?;
                    (
                        recorded.body,
                        recorded.http,
                        recorded.reservation,
                        recorded.bytes,
                    )
                }
            };
            let body = proxy.within_quota(body, bytes);
            let (body, http) = proxy.masked(body, http).await?;
            let kind = EventKind::Request {
                provider: proxy.provider.name().into(),
                body,
            };
            let id = proxy
                .store
                .log_http_event_with_snapshot(
                    proxy.session_id,
                    proxy.branch_id,
                    kind,
                    http,
                    snapshot_id.as_deref(),
                )
                .await?;
            Ok(RecordedRequest { id, snapshot_id })
        })
    }

    async fn record_response(
        self,
        capture: Capture,
        http: HttpMetadata,
        status: StatusCode,
        request: JoinHandle<Result<RecordedRequest, Error>>,
    ) -> Result<(), Error> {
        let collected = capture.collect().await?;
        // Wait for the request event before taking a permit: the request task
        // needs one too, and permits held while waiting could deadlock.
        let request = request.await??;
        let _permit = self.finalizing.acquire().await.expect("never closed");
        let recorded = collected
            .record(http, Some(self.provider), &self.budget)
            .await?;
        let _held = recorded.reservation;
        // Usage was read from the body already, so totals stay complete.
        let body = self.within_quota(recorded.body, recorded.bytes);
        let (body, http) = self.masked(body, recorded.http).await?;
        let kind = EventKind::Response {
            request_id: request.id,
            status: status.as_u16(),
            body,
            usage: recorded.usage,
        };
        self.store
            .log_http_event_with_snapshot(
                self.session_id,
                self.branch_id,
                kind,
                http,
                request.snapshot_id.as_deref(),
            )
            .await?;
        Ok(())
    }
}

fn generation_endpoint(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    if path.ends_with(":generateContent") || path.ends_with(":streamGenerateContent") {
        return true;
    }
    [
        "/chat/completions",
        "/responses",
        "/messages",
        "/completions",
        "/completion",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix))
}

fn tools_enabled(request: &Value) -> bool {
    // Parsed JSON that is not an object is not a request we understand.
    if !request.is_object() {
        return true;
    }
    if let Some(inner) = request.get("request") {
        return tools_enabled(inner);
    }
    let choice = request
        .get("tool_choice")
        .or_else(|| request.get("function_call"));
    if choice.and_then(|v| v.as_str().or_else(|| v.get("type")?.as_str())) == Some("none") {
        return false;
    }
    ["tools", "functions", "mcp_servers"].iter().any(|key| {
        request
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|tools| !tools.is_empty())
    }) || choice.is_some_and(|value| !value.is_null())
        || ["previous_response_id", "conversation", "prompt"]
            .iter()
            .any(|key| {
                // Responses can reuse remote tool configuration, including via a named prompt.
                request.get(key).is_some_and(|value| {
                    !value.is_null() && (*key != "prompt" || value.is_object())
                })
            })
}

async fn forward(State(proxy): State<Proxy>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |v| v.as_str());
    if matches!(
        proxy.provider,
        Provider::Gemini | Provider::GeminiCodeAssist
    ) && parts.method == Method::GET
        && parts.uri.path() == "/__blackbox_health"
    {
        return StatusCode::NO_CONTENT.into_response();
    }
    // Codex falls back to streamed HTTP when its optional WebSocket transport
    // is unavailable. This probe carries no model traffic to record.
    if matches!(proxy.provider, Provider::Codex | Provider::CodexApi)
        && parts.method == Method::GET
        && parts.uri.path().trim_end_matches('/') == "/responses"
        && parts
            .headers
            .get(header::UPGRADE)
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"))
    {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let mut headers = end_to_end(parts.headers);
    headers.remove(header::HOST);
    // Blackbox's own credentials are for this machine, never for a provider.
    auth::strip_local_credentials(&mut headers, &proxy.token);
    // Concatenating the stripped absolute path keeps even "//host" on the
    // configured origin. URL::join would interpret it as a new authority.
    let mut builder = proxy
        .client
        .request(parts.method.clone(), format!("{}{path}", proxy.base));
    let mut http = metadata(&parts.method, path, &headers);
    let request_event;
    // Covers a buffered inference upload until the upstream has answered.
    let mut upload_reservation = Reservation::default();
    if parts.method == Method::POST && generation_endpoint(parts.uri.path()) {
        // Inspect tool declarations before starting inference. The saved state
        // must predate even a tool call contained in the first response frame.
        if content_length(&headers).is_some_and(|len| len > MAX_INFERENCE_REQUEST as u64) {
            return too_large();
        }
        let deadline = tokio::time::Instant::now() + budget::ADMISSION_WAIT;
        let (buffer, held) = match read_upload(
            body.into_data_stream(),
            content_length(&headers),
            &proxy.budget,
            deadline,
        )
        .await
        {
            Ok(read) => read,
            Err(Upload::TooLarge) => return too_large(),
            Err(Upload::Busy) => return busy(&proxy.budget),
            Err(Upload::Incomplete) => {
                return (StatusCode::BAD_REQUEST, "incomplete inference request").into_response();
            }
        };
        let bytes = Bytes::from(buffer);
        let size = bytes.len() as u64;
        http.complete = true;
        let oversized = bytes.len() as u64 > RECORD_LIMIT;
        // `inspected` is true only for a body decoded and parsed as JSON.
        let (value, inspected, parsed) = if oversized {
            (
                capture::omitted(bytes.len() as u64),
                false,
                Reservation::default(),
            )
        } else {
            let result = capture::inspect_within(
                bytes.clone(),
                &http,
                None,
                &proxy.budget,
                held.bytes(),
                deadline,
            )
            .await;
            let Ok((inspection, parsed)) = result else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            (inspection.body, inspection.json, parsed)
        };
        // A body that could not be decoded and parsed may declare tools: checkpoint anyway.
        let snapshot = if !inspected || tools_enabled(&value) {
            match proxy
                .store
                .checkpoint(proxy.session_id, proxy.branch_id, "pre_tool_call")
                .await
            {
                Ok((record, _)) => Some(record.snapshot_id),
                Err(error) => {
                    tracing::error!(%error, "pre-tool-call checkpoint failed");
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "could not save pre-tool-call checkpoint",
                    )
                        .into_response();
                }
            }
        } else {
            None
        };
        request_event =
            proxy.record_request(RequestBody::Ready(value, http, parsed, size), snapshot);
        builder = builder.body(bytes);
        upload_reservation = held;
    } else {
        let empty = body.is_end_stream();
        let (upload, capture) = tee(
            body.into_data_stream(),
            if empty {
                Some(0)
            } else {
                content_length(&headers)
            },
            proxy.budget.clone(),
        );
        request_event = proxy.record_request(RequestBody::Streamed(capture, http), None);
        if !empty {
            // Drain the incoming upload even if the upstream rejects it early.
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            tokio::spawn(async move {
                pin_mut!(upload);
                while let Some(chunk) = upload.next().await {
                    let _ = tx.send(chunk).await;
                }
            });
            builder = builder.body(reqwest::Body::wrap_stream(stream::poll_fn(move |cx| {
                rx.poll_recv(cx)
            })));
        }
    }

    let (status, headers, response_body, capture) = match builder.headers(headers).send().await {
        Ok(upstream) => {
            let status = upstream.status();
            let mut headers = end_to_end(upstream.headers().clone());
            // A provider must not set cookies on the dashboard's origin.
            headers.remove(header::SET_COOKIE);
            let empty = parts.method == Method::HEAD
                || status == StatusCode::NOT_MODIFIED
                || status == StatusCode::NO_CONTENT;
            let expected = if empty {
                Some(0)
            } else {
                content_length(&headers)
            };
            let (stream, capture) = tee(upstream.bytes_stream(), expected, proxy.budget.clone());
            (status, headers, Body::from_stream(stream), capture)
        }
        Err(error) => {
            tracing::warn!(provider = proxy.provider.name(), error = %error.without_url(), "upstream request failed");
            let bytes = Bytes::from_static(b"upstream request failed");
            let (stream, capture) = tee(
                stream::iter([Ok::<_, std::io::Error>(bytes)]),
                None,
                proxy.budget.clone(),
            );
            (
                StatusCode::BAD_GATEWAY,
                HeaderMap::new(),
                Body::from_stream(stream),
                capture,
            )
        }
    };
    // The upstream has the request body by the time it answers.
    upload_reservation.release();
    let http = metadata(&parts.method, path, &headers);
    proxy.recordings.clone().spawn(async move {
        if let Err(error) = proxy
            .record_response(capture, http, status, request_event)
            .await
        {
            tracing::error!(%error, "could not record provider exchange");
        }
    });
    let mut response = Response::new(response_body);
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

#[cfg(test)]
mod upload_tests {
    use super::*;

    #[test]
    fn gemini_requests_identify_tool_enabled_generation() {
        assert!(generation_endpoint("/v1internal:streamGenerateContent"));
        assert!(generation_endpoint(
            "/v1beta/models/gemini-test:generateContent"
        ));
        assert!(!generation_endpoint(
            "/v1beta/models/gemini-test:countTokens"
        ));
        assert!(tools_enabled(&serde_json::json!({
            "request": {"tools":[{"functionDeclarations":[{"name":"edit"}]}]}
        })));
    }

    fn chunks(n: usize, size: usize) -> impl futures_util::Stream<Item = Result<Bytes, ()>> {
        stream::iter((0..n).map(move |_| Ok(Bytes::from(vec![7u8; size]))))
    }

    #[tokio::test]
    async fn the_budget_covers_the_whole_upload_buffer() {
        let budget = Budget::new(256 * 1024 * 1024);
        let soon = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        // Chunked: capacity grows past the length, and is reserved before it grows.
        let (buffer, held) = read_upload(chunks(100, 1000), None, &budget, soon)
            .await
            .unwrap();
        assert_eq!(buffer.len(), 100_000);
        assert!(buffer.capacity() > buffer.len());
        assert!(
            held.bytes() >= buffer.capacity() as u64,
            "reserved {} for an allocation of {}",
            held.bytes(),
            buffer.capacity()
        );
        // Declared: allocated exactly once.
        let (buffer, held) = read_upload(chunks(10, 1000), Some(10_000), &budget, soon)
            .await
            .unwrap();
        assert_eq!((buffer.len(), buffer.capacity()), (10_000, 10_000));
        assert_eq!(held.bytes(), 10_000);
    }

    #[tokio::test]
    async fn uploads_that_cannot_fit_are_refused() {
        let budget = Budget::new(1 << 20);
        let soon = tokio::time::Instant::now() + std::time::Duration::from_millis(20);
        let _all = budget.try_reserve(1 << 20).unwrap();
        assert_eq!(
            read_upload(chunks(1, 10), None, &budget, soon)
                .await
                .unwrap_err(),
            Upload::Busy
        );
        let big = stream::iter([Ok::<_, ()>(Bytes::from(vec![
            0u8;
            MAX_INFERENCE_REQUEST + 1
        ]))]);
        let roomy = Budget::new(1 << 30);
        assert_eq!(
            read_upload(big, None, &roomy, soon).await.unwrap_err(),
            Upload::TooLarge
        );
        let broken = stream::iter([Ok(Bytes::from_static(b"{")), Err(())]);
        assert_eq!(
            read_upload(broken, None, &roomy, soon).await.unwrap_err(),
            Upload::Incomplete
        );
    }
}
