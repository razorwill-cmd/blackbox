//! Recorder REST API, live WebSocket feed, and streaming provider routes. Mount the returned router on an Axum server for
//! the active recording branch. Upstream URLs are API roots, without "/v1".
mod api;
mod auth;
mod capture;
mod pricing;
mod usage;
mod ws;

pub use api::routes as history_router;
pub use auth::{ApiToken, TOKEN_FILE};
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
    Anthropic,
    Llama,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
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
    buffering: Arc<Semaphore>,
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
    origins: [(Provider, Url); 3],
    recordings: TaskTracker,
    finalizing: Arc<Semaphore>,
    buffering: Arc<Semaphore>,
}

/// Captured bodies are parsed and persisted at most this many at a time.
const FINALIZERS: usize = 2;

/// Inference requests are read whole so their tools can be checked before
/// dispatch. Larger ones are refused with 413; at most `BUFFERING` are read
/// and inspected at once, which bounds that phase to 4 x 64 MiB.
pub const MAX_INFERENCE_REQUEST: usize = 64 * 1024 * 1024;
const BUFFERING: usize = 4;

impl RecordingProxy {
    pub fn new(upstreams: Upstreams<'_>) -> Result<Self, Error> {
        fn origin(provider: Provider, base: &str) -> Result<(Provider, Url), Error> {
            let url = Url::parse(base).map_err(|_| Error::Upstream(provider.name()))?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.has_host()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(Error::Upstream(provider.name()));
            }
            Ok((provider, url))
        }
        let origins = [
            origin(Provider::OpenAi, upstreams.openai)?,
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
            buffering: Arc::new(Semaphore::new(BUFFERING)),
        })
    }

    pub fn router(&self, store: Store, branch: &Branch, token: ApiToken) -> Router {
        let mut app = history_router(store.clone(), token.clone());
        for (provider, url) in &self.origins {
            let state = Proxy {
                client: self.client.clone(),
                recordings: self.recordings.clone(),
                finalizing: self.finalizing.clone(),
                buffering: self.buffering.clone(),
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

fn content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

enum RequestBody {
    /// Already buffered and inspected before dispatch.
    Ready(Value, HttpMetadata),
    Streamed(Capture, HttpMetadata),
}

struct RecordedRequest {
    id: i64,
    snapshot_id: Option<String>,
}

impl Proxy {
    fn record_request(
        &self,
        source: RequestBody,
        snapshot_id: Option<String>,
    ) -> JoinHandle<Result<RecordedRequest, Error>> {
        let proxy = self.clone();
        self.recordings.spawn(async move {
            let source = match source {
                RequestBody::Ready(body, http) => Ok((body, http)),
                RequestBody::Streamed(capture, http) => Err((capture.collect().await?, http)),
            };
            let _permit = proxy.finalizing.acquire().await.expect("never closed");
            let (body, http) = match source {
                Ok(ready) => ready,
                Err((collected, http)) => {
                    let (body, _, http) = collected.record(http, None).await?;
                    (body, http)
                }
            };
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
        let (body, usage, http) = collected.record(http, Some(self.provider)).await?;
        let kind = EventKind::Response {
            request_id: request.id,
            status: status.as_u16(),
            body,
            usage,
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
    if parts.method == Method::POST && generation_endpoint(parts.uri.path()) {
        // Inspect tool declarations before starting inference. The saved state
        // must predate even a tool call contained in the first response frame.
        if content_length(&headers).is_some_and(|len| len > MAX_INFERENCE_REQUEST as u64) {
            return too_large();
        }
        let buffering = proxy
            .buffering
            .clone()
            .acquire_owned()
            .await
            .expect("never closed");
        let mut upload = body.into_data_stream();
        let mut buffer = Vec::new();
        while let Some(chunk) = upload.next().await {
            let Ok(chunk) = chunk else {
                return (StatusCode::BAD_REQUEST, "incomplete inference request").into_response();
            };
            if buffer.len() + chunk.len() > MAX_INFERENCE_REQUEST {
                return too_large();
            }
            buffer.extend_from_slice(&chunk);
        }
        let bytes = Bytes::from(buffer);
        http.complete = true;
        let oversized = bytes.len() as u64 > RECORD_LIMIT;
        // `inspected` is true only for a body decoded and parsed as JSON.
        let (value, inspected, http) = if oversized {
            (capture::omitted(bytes.len() as u64), false, http)
        } else {
            let raw = bytes.clone();
            let Ok(inspected) = tokio::task::spawn_blocking(move || {
                let inspection = capture::inspect(raw.to_vec(), &http, None);
                (inspection.body, inspection.json, http)
            })
            .await
            else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            inspected
        };
        drop(buffering);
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
        request_event = proxy.record_request(RequestBody::Ready(value, http), snapshot);
        builder = builder.body(bytes);
    } else {
        let empty = body.is_end_stream();
        let (upload, capture) = tee(
            body.into_data_stream(),
            if empty {
                Some(0)
            } else {
                content_length(&headers)
            },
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
            let (stream, capture) = tee(upstream.bytes_stream(), expected);
            (status, headers, Body::from_stream(stream), capture)
        }
        Err(error) => {
            tracing::warn!(provider = proxy.provider.name(), error = %error.without_url(), "upstream request failed");
            let bytes = Bytes::from_static(b"upstream request failed");
            let (stream, capture) = tee(stream::iter([Ok::<_, std::io::Error>(bytes)]), None);
            (
                StatusCode::BAD_GATEWAY,
                HeaderMap::new(),
                Body::from_stream(stream),
                capture,
            )
        }
    };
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
