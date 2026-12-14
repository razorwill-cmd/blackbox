use std::{io::Write, sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use blackbox_core::{Event, EventKind, TokenUsage};
use blackbox_proxy::{ApiToken, Upstreams, router};
use blackbox_store::Store;
use reqwest::Client;
use serde_json::json;
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use tempfile::tempdir;
use tokio::{
    net::TcpListener,
    sync::Notify,
    task::JoinSet,
    time::{sleep, timeout},
};

const TOKEN: &str = "test-token-0123456789abcdef0123456789";

const LIMIT: Duration = Duration::from_secs(8);

async fn listen(app: Router, servers: &mut JoinSet<()>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    servers.spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}")
}

async fn events(store: &Store, session: i64) -> Vec<Event> {
    timeout(LIMIT, async {
        loop {
            let events = store.events(session).await.unwrap();
            if events.len() == 2 {
                return events;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("recorder did not persist both events")
}

async fn gated_stream(
    provider: &'static str,
    endpoint: &'static str,
    first: &'static str,
    last: &'static str,
    expected: (u64, u64),
) {
    let project = tempdir().unwrap();
    let store = Store::open(project.path()).await.unwrap();
    let (session, branch) = store.create_session("stream").await.unwrap();
    let mut servers = JoinSet::new();
    let gate = Arc::new(Notify::new());
    let upstream_gate = gate.clone();
    let upstream = Router::new().fallback(move |request: Request| {
        let gate = upstream_gate.clone();
        async move {
            assert_eq!(request.uri().path_and_query().unwrap().as_str(), endpoint);
            assert_eq!(request.method(), "POST");
            assert_eq!(request.headers()["authorization"], "Bearer test");
            assert_eq!(request.headers()["x-api-key"], "test");
            assert!(!request.headers().contains_key("x-hop"));
            let bytes = axum::body::to_bytes(request.into_body(), 1024)
                .await
                .unwrap();
            assert_eq!(&bytes[..], br#"{ "stream": true }"#);
            let frames = async_stream::stream! {
                yield Ok::<_, std::io::Error>(Bytes::from_static(first.as_bytes()));
                gate.notified().await;
                // Deliberately split an SSE event across several upstream frames.
                for chunk in last.as_bytes().chunks(7) {
                    yield Ok(Bytes::copy_from_slice(chunk));
                }
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                .header(header::CONNECTION, "x-upstream-hop")
                .header("x-upstream-hop", "removed")
                .header("x-request-id", "test-id")
                .body(Body::from_stream(frames))
                .unwrap()
        }
    });
    let upstream = listen(upstream, &mut servers).await;
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            openai: &upstream,
            anthropic: &upstream,
            llama: &upstream,
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let proxy = listen(app, &mut servers).await;

    // Hold the SQLite writer for the entire HTTP exchange. Even logging the
    // request cannot complete before the client receives the last byte.
    let opts =
        SqliteConnectOptions::new().filename(project.path().join(".blackbox/history.sqlite3"));
    let mut db = SqliteConnection::connect_with(&opts).await.unwrap();
    let lock = db.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let mut response = Client::new()
        .post(format!("{proxy}/{provider}{endpoint}"))
        .header("authorization", "Bearer test")
        .header("x-api-key", "test")
        .header(header::CONNECTION, "x-hop")
        .header("x-hop", "remove")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{ "stream": true }"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-request-id"], "test-id");
    assert!(!response.headers().contains_key("x-upstream-hop"));
    let mut received = Vec::new();
    while received.len() < first.len() {
        received.extend_from_slice(&response.chunk().await.unwrap().expect("premature EOF"));
    }
    assert_eq!(received, first.as_bytes());
    gate.notify_one(); // Only now can the mock provider finish its response.
    while let Some(chunk) = response.chunk().await.unwrap() {
        received.extend_from_slice(&chunk);
    }
    assert_eq!(received, [first, last].concat().as_bytes());
    lock.rollback().await.unwrap();

    let history = events(&store, session.id).await;
    assert_eq!(
        history[0].kind,
        EventKind::Request {
            provider: provider.into(),
            body: json!({"stream":true})
        }
    );
    assert_eq!(
        history[1].kind,
        EventKind::Response {
            request_id: history[0].id,
            status: 200,
            body: json!([first, last].concat()),
            usage: Some(TokenUsage {
                input_tokens: expected.0,
                output_tokens: expected.1,
                // Local llama.cpp has no API bill; mocks name no priced model.
                cost_usd_micros: (provider == "llama").then_some(0),
                // Only the Anthropic mock reports cache reads and writes.
                cache_read_tokens: (provider == "anthropic").then_some(2),
                cache_write_tokens: (provider == "anthropic").then_some(3),
            }),
        }
    );
    for event in history {
        let http = event.http.unwrap();
        assert!(http.complete);
        assert_eq!(http.method, "POST");
        assert_eq!(http.path_and_query, endpoint);
        assert_eq!(event.branch_id, branch.id);
    }
}

#[tokio::test]
async fn openai_client_gets_first_event_before_upstream_can_finish() {
    timeout(LIMIT, gated_stream(
        "openai", "/v1/chat/completions?tag=a%2Fb&tag=c",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hé\"}}]}\r\n\r\n",
        ": keepalive\r\n\r\ndata: {\"usage\":\r\ndata: {\"prompt_tokens\":19,\"completion_tokens\":4}}\r\n\r\ndata: [DONE]\r\n\r\n",
        (19, 4),
    )).await.expect("OpenAI response stalled");
}

#[tokio::test]
async fn anthropic_client_gets_first_event_before_upstream_can_finish() {
    timeout(LIMIT, gated_stream(
        "anthropic", "/v1/messages?beta=true",
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":11,\"cache_creation_input_tokens\":3,\"cache_read_input_tokens\":2,\"output_tokens\":1}}}\n\n",
        "event: message_delta\ndata: {\"usage\":{\"output_tokens\":4}}\n\nevent: message_delta\ndata: {\"usage\":{\"output_tokens\":12}}\n\nevent: message_stop\ndata: {}\n\n",
        (16, 12),
    )).await.expect("Anthropic response stalled");
}

#[tokio::test]
async fn compressed_json_status_headers_and_wire_bytes_survive_proxy() {
    let project = tempdir().unwrap();
    let store = Store::open(project.path()).await.unwrap();
    let (session, branch) = store.create_session("json").await.unwrap();
    let mut servers = JoinSet::new();
    let json = json!({"error":"test response","usage":{"input_tokens":9,"output_tokens":2}});
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder
        .write_all(&serde_json::to_vec(&json).unwrap())
        .unwrap();
    let compressed = encoder.finish().unwrap();
    let upstream_bytes = compressed.clone();
    let upstream = Router::new().fallback(move || {
        let bytes = upstream_bytes.clone();
        async move {
            let mut response = Response::builder()
                .status(429)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_ENCODING, "gzip")
                .header("retry-after", "1")
                .body(Body::from(bytes))
                .unwrap();
            response
                .headers_mut()
                .append("x-tag", HeaderValue::from_static("first"));
            response
                .headers_mut()
                .append("x-tag", HeaderValue::from_static("second"));
            response
        }
    });
    let upstream = listen(upstream, &mut servers).await;
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            openai: &upstream,
            anthropic: &upstream,
            llama: &upstream,
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let proxy = listen(app, &mut servers).await;
    let response = Client::new()
        .get(format!("{proxy}/openai/v1/responses"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()["retry-after"], "1");
    assert_eq!(response.headers().get_all("x-tag").iter().count(), 2);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    assert_eq!(response.bytes().await.unwrap(), compressed);
    let history = events(&store, session.id).await;
    assert!(history[0].http.as_ref().unwrap().complete);
    assert!(history[1].http.as_ref().unwrap().complete);
    assert_eq!(
        history[1].kind,
        EventKind::Response {
            request_id: history[0].id,
            status: 429,
            body: json,
            usage: Some(TokenUsage {
                input_tokens: 9,
                output_tokens: 2,
                cost_usd_micros: None,
                ..Default::default()
            }),
        }
    );
}

#[tokio::test]
async fn disconnect_records_partial_stream() {
    let project = tempdir().unwrap();
    let store = Store::open(project.path()).await.unwrap();
    let (session, branch) = store.create_session("cancel").await.unwrap();
    let mut servers = JoinSet::new();
    let upstream = Router::new().fallback(|| async {
        let body = async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::from_static(b": started\n\n"));
            std::future::pending::<()>().await;
        };
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(body))
            .unwrap()
    });
    let upstream = listen(upstream, &mut servers).await;
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            openai: &upstream,
            anthropic: &upstream,
            llama: &upstream,
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let proxy = listen(app, &mut servers).await;
    let mut response = Client::new()
        .get(format!("{proxy}/openai/v1/responses"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.chunk().await.unwrap().unwrap(), ": started\n\n");
    drop(response);
    let history = events(&store, session.id).await;
    assert!(!history[1].http.as_ref().unwrap().complete);
    assert_eq!(
        history[1].kind,
        EventKind::Response {
            request_id: history[0].id,
            status: 200,
            body: json!(": started\n\n"),
            usage: None,
        }
    );
}

#[tokio::test]
async fn failed_upstream_connection_preserves_incoming_request() {
    let project = tempdir().unwrap();
    let store = Store::open(project.path()).await.unwrap();
    let (session, branch) = store.create_session("offline").await.unwrap();
    let mut servers = JoinSet::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    // Accept one connection and close immediately without reading the upload.
    servers.spawn(async move {
        drop(listener.accept().await.unwrap());
    });
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            openai: &upstream,
            anthropic: &upstream,
            llama: &upstream,
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let proxy = listen(app, &mut servers).await;
    let body = json!({"prompt":"request survives a transport failure"});
    let response = Client::new()
        .post(format!("{proxy}/openai/v1/responses"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let message = response.text().await.unwrap();
    let history = events(&store, session.id).await;
    assert!(history[0].http.as_ref().unwrap().complete);
    assert_eq!(
        history[0].kind,
        EventKind::Request {
            provider: "openai".into(),
            body
        }
    );
    assert_eq!(
        history[1].kind,
        EventKind::Response {
            request_id: history[0].id,
            status: 502,
            body: json!(message),
            usage: None
        }
    );
}

#[tokio::test]
async fn llama_client_gets_first_event_before_upstream_can_finish() {
    timeout(
        LIMIT,
        gated_stream(
            "llama",
            "/completion",
            "data: {\"content\":\"start\"}\n\n",
            "data: {\"stop\":true,\"tokens_evaluated\":18,\"tokens_predicted\":5}\n\n",
            (18, 5),
        ),
    )
    .await
    .expect("llama.cpp response stalled");
}

#[tokio::test]
async fn checkpoint_precedes_tool_dispatch_and_can_rewind_the_tool_edit() {
    let root = tempdir().unwrap();
    let file = root.path().join("source");
    let store = Store::open(root.path()).await.unwrap();
    let (session, branch) = store.create_session("tool turn").await.unwrap();
    let mut servers = JoinSet::new();

    let reader = Store::open(root.path()).await.unwrap();
    let upstream = listen(Router::new().fallback(move || {
        let reader = reader.clone();
        async move {
            // Observe the committed checkpoint at provider entry, before generating any bytes.
            let record = reader.recent_captures(1).await.unwrap().pop().unwrap();
            assert_eq!(record.label, "pre_tool_call");
            Response::builder().header("content-type", "text/event-stream")
                .body(Body::from("data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"name\":\"edit\"}}]}}]}\n\n")).unwrap()
        }
    }), &mut servers).await;
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            openai: &upstream,
            anthropic: &upstream,
            llama: &upstream,
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let addr = listen(app, &mut servers).await;
    for (provider, path, tool) in [
        (
            "openai",
            "v1/chat/completions",
            json!({"type":"function","function":{"name":"edit"}}),
        ),
        (
            "anthropic",
            "v1/messages",
            json!({"name":"edit","input_schema":{"type":"object"}}),
        ),
        (
            "llama",
            "v1/chat/completions",
            json!({"type":"function","function":{"name":"edit"}}),
        ),
    ] {
        std::fs::write(&file, provider).unwrap();
        let mut response = Client::new()
            .post(format!("{addr}/{provider}/{path}"))
            .json(&json!({"tools":[tool], "stream":true}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(response.chunk().await.unwrap().is_some());
        std::fs::write(&file, "agent edit").unwrap();
        response.bytes().await.unwrap();
        let request = timeout(LIMIT, async {
            loop {
                if let Some(event) = store.events(session.id).await.unwrap().into_iter().find(
                    |e| matches!(&e.kind, EventKind::Request {provider: p, ..} if p == provider),
                ) {
                    break event;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(request.snapshot_id.is_some());
        store.rewind(session.id, request.id).await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), provider);
    }
}

#[tokio::test]
async fn failed_pre_tool_checkpoint_stops_upstream_dispatch() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (_, branch) = store.create_session("tool turn").await.unwrap();
    // A file at the object directory path prevents checkpoint creation.
    std::fs::write(root.path().join(".blackbox/objects"), "blocked").unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let mut servers = JoinSet::new();
    let upstream = listen(
        Router::new().fallback(move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::Relaxed);
                "ok"
            }
        }),
        &mut servers,
    )
    .await;
    let app = router(
        store,
        &branch,
        Upstreams {
            openai: &upstream,
            ..Default::default()
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let addr = listen(app, &mut servers).await;
    let response = Client::new()
        .post(format!("{addr}/openai/v1/responses"))
        .json(&json!({"tools":[{"type":"function","name":"edit"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(seen.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn oversized_bodies_pass_through_whole_but_record_only_their_size() {
    const SIZE: usize = 33 * 1024 * 1024;
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (session, branch) = store.create_session("large").await.unwrap();
    let mut servers = JoinSet::new();
    let upstream = listen(
        Router::new().fallback(|request: Request| async move {
            let body = axum::body::to_bytes(request.into_body(), usize::MAX)
                .await
                .unwrap();
            Response::builder()
                .header("content-type", "text/plain")
                .header("x-received", body.len())
                .body(Body::from(vec![b'r'; SIZE]))
                .unwrap()
        }),
        &mut servers,
    )
    .await;
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            openai: &upstream,
            ..Default::default()
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let addr = listen(app, &mut servers).await;
    // No tools, but too large to inspect, so the proxy must checkpoint anyway.
    let request = format!("{{\"model\":\"m\",\"pad\":\"{}\"}}", "q".repeat(SIZE));
    let response = Client::new()
        .post(format!("{addr}/openai/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(request.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()["x-received"],
        request.len().to_string().as_str()
    );
    assert_eq!(response.bytes().await.unwrap().len(), SIZE);

    // The forced checkpoint, the request, and the response.
    let events = timeout(LIMIT, async {
        loop {
            let events = store.events(session.id).await.unwrap();
            if events.len() == 3 {
                break events;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("recorder did not persist all events");
    assert!(matches!(events[0].kind, EventKind::Snapshot));
    let events = &events[1..];
    let omitted = |e: &Event, bytes: usize| match &e.kind {
        EventKind::Request { body, .. } | EventKind::Response { body, .. } => {
            assert_eq!(body["bytes"], bytes as u64);
            assert!(body["omitted"].is_string());
        }
        other => panic!("unexpected {other:?}"),
    };
    omitted(&events[0], request.len());
    omitted(&events[1], SIZE);
    assert!(events[0].snapshot_id.is_some());
    assert!(events[1].http.as_ref().unwrap().complete);
}

#[tokio::test]
async fn inference_requests_over_the_cap_are_refused_before_dispatch() {
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (session, branch) = store.create_session("cap").await.unwrap();
    let mut servers = JoinSet::new();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = hits.clone();
    let upstream = listen(
        Router::new().fallback(move || {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { "unexpected" }
        }),
        &mut servers,
    )
    .await;
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            anthropic: &upstream,
            ..Default::default()
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let addr = format!("{}/anthropic/v1/messages", listen(app, &mut servers).await);
    let big = vec![b'x'; blackbox_proxy::MAX_INFERENCE_REQUEST + 1];
    // Declared length: refused from the header alone.
    let declared = Client::new()
        .post(&addr)
        .body(big.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(declared.status(), StatusCode::PAYLOAD_TOO_LARGE);
    // Chunked upload with no length: refused once the cap is crossed.
    let chunks = big
        .chunks(1024 * 1024)
        .map(|c| Ok::<_, std::io::Error>(Bytes::copy_from_slice(c)))
        .collect::<Vec<_>>();
    let chunked = Client::new()
        .post(&addr)
        .body(reqwest::Body::wrap_stream(futures_util::stream::iter(
            chunks,
        )))
        .send()
        .await;
    // The proxy may answer before the client finishes sending.
    if let Ok(response) = chunked {
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
    sleep(Duration::from_millis(100)).await;
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(store.events(session.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn many_concurrent_exchanges_all_record_with_bounded_finalizers() {
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (session, branch) = store.create_session("burst").await.unwrap();
    let mut servers = JoinSet::new();
    let upstream = listen(
        Router::new().fallback(|| async { "{\"ok\":true}" }),
        &mut servers,
    )
    .await;
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            openai: &upstream,
            ..Default::default()
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let addr = listen(app, &mut servers).await;
    let client = Client::new();
    let mut calls = JoinSet::new();
    for i in 0..24 {
        let (client, url) = (client.clone(), format!("{addr}/openai/v1/models?n={i}"));
        calls.spawn(async move { client.get(url).send().await.unwrap().bytes().await.unwrap() });
    }
    while let Some(done) = calls.join_next().await {
        done.unwrap();
    }
    timeout(LIMIT, async {
        while store.events(session.id).await.unwrap().len() < 48 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("recorder stalled under concurrent exchanges");
}

/// Send one inference body and report whether a pre-tool checkpoint existed
/// when the upstream received it, plus the bytes the upstream received.
async fn checkpointed_before_dispatch(body: Vec<u8>, encoding: Option<&str>) -> (bool, Vec<u8>) {
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (session, branch) = store.create_session("inspect").await.unwrap();
    let mut servers = JoinSet::new();
    let seen = Arc::new(std::sync::Mutex::new(None));
    let (recorder, observed) = (store.clone(), seen.clone());
    let upstream = listen(
        Router::new().fallback(move |request: Request| {
            let (store, seen) = (recorder.clone(), observed.clone());
            async move {
                let snapshots = store.events(session.id).await.unwrap();
                let checkpointed = snapshots
                    .iter()
                    .any(|e| matches!(e.kind, EventKind::Snapshot));
                let bytes = axum::body::to_bytes(request.into_body(), usize::MAX)
                    .await
                    .unwrap();
                *seen.lock().unwrap() = Some((checkpointed, bytes.to_vec()));
                Response::new(Body::from("{}"))
            }
        }),
        &mut servers,
    )
    .await;
    let app = router(
        store.clone(),
        &branch,
        Upstreams {
            anthropic: &upstream,
            ..Default::default()
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let addr = listen(app, &mut servers).await;
    let mut request = Client::new()
        .post(format!("{addr}/anthropic/v1/messages"))
        .header("content-type", "application/json")
        .body(body);
    if let Some(encoding) = encoding {
        request = request.header("content-encoding", encoding);
    }
    assert_eq!(request.send().await.unwrap().status(), StatusCode::OK);
    seen.lock()
        .unwrap()
        .take()
        .expect("upstream was not called")
}

#[tokio::test]
async fn uninspectable_inference_requests_are_checkpointed_before_dispatch() {
    let gzip = |bytes: &[u8]| {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(bytes).unwrap();
        gz.finish().unwrap()
    };
    // A tool-free request whose decoded size exceeds the recording limit.
    let mut huge = br#"{"model":"m","pad":""#.to_vec();
    huge.resize(65 * 1024 * 1024, b'q');
    huge.extend_from_slice(br#""}"#);
    let bomb = gzip(&huge);
    let tool_free = br#"{"model":"m","messages":[]}"#;
    let cases: [(&str, Vec<u8>, Option<&str>, bool); 7] = [
        ("decoded past the limit", bomb, Some("gzip"), true),
        ("malformed JSON", br#"{"model":"#.to_vec(), None, true),
        ("empty body", Vec::new(), None, true),
        (
            "unknown encoding",
            tool_free.to_vec(),
            Some("x-custom"),
            true,
        ),
        ("corrupt gzip", b"not gzip".to_vec(), Some("gzip"), true),
        ("tool-free gzip", gzip(tool_free), Some("gzip"), false),
        ("tool-free JSON", tool_free.to_vec(), None, false),
    ];
    for (name, body, encoding, expected) in cases {
        let (checkpointed, received) = checkpointed_before_dispatch(body.clone(), encoding).await;
        assert_eq!(checkpointed, expected, "{name}");
        assert_eq!(received, body, "{name}: body must be forwarded unchanged");
    }
}

#[tokio::test]
async fn blackbox_credentials_never_reach_the_provider() {
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (_, branch) = store.create_session("credentials").await.unwrap();
    let mut servers = JoinSet::new();
    let upstream = listen(
        Router::new().fallback(|request: Request| async move {
            let show = |name| {
                request
                    .headers()
                    .get_all(name)
                    .iter()
                    .map(|v| v.to_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            };
            let body = json!({
                "cookie": show(header::COOKIE),
                "authorization": show(header::AUTHORIZATION),
                "x-api-key": show(HeaderName::from_static("x-api-key")),
            });
            Response::builder()
                .header("set-cookie", format!("blackbox_token_1={TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        }),
        &mut servers,
    )
    .await;
    let app = router(
        store,
        &branch,
        Upstreams {
            anthropic: &upstream,
            ..Default::default()
        },
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let addr = listen(app, &mut servers).await;
    let send = |auth: String| {
        Client::new()
            .get(format!("{addr}/anthropic/v1/models"))
            .header(
                "cookie",
                format!("blackbox_token_8787={TOKEN}; theme=dark; blackbox_token_9=stale"),
            )
            .header("x-api-key", "sk-ant-provider")
            .header("authorization", auth)
            .send()
    };

    // The recorder's own token in Authorization and every Blackbox cookie are removed.
    let response = send(format!("Bearer {TOKEN}")).await.unwrap();
    assert!(response.headers().get("set-cookie").is_none());
    let seen: serde_json::Value = response.json().await.unwrap();
    assert_eq!(seen["cookie"], json!(["theme=dark"]));
    assert_eq!(seen["authorization"], json!([]));
    assert_eq!(seen["x-api-key"], json!(["sk-ant-provider"]));

    // A provider key in Authorization is forwarded untouched.
    let seen: serde_json::Value = send("Bearer sk-provider".into())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(seen["authorization"], json!(["Bearer sk-provider"]));
    assert!(!seen.to_string().contains(TOKEN));
}

#[tokio::test]
async fn a_full_memory_budget_refuses_uploads_and_reports_itself() {
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (_, branch) = store.create_session("budget").await.unwrap();
    let mut servers = JoinSet::new();
    let upstream = listen(
        Router::new().fallback(|| async { "{\"ok\":true}" }),
        &mut servers,
    )
    .await;
    let proxy = blackbox_proxy::RecordingProxy::new(Upstreams {
        anthropic: &upstream,
        ..Default::default()
    })
    .unwrap()
    .with_memory_budget(0);
    assert_eq!(
        proxy.memory_stats().budget_bytes,
        blackbox_proxy::MIN_MEMORY_BUDGET
    );
    let app = proxy.router(store.clone(), &branch, ApiToken::new(TOKEN));
    let base = listen(app, &mut servers).await;
    let messages = format!("{base}/anthropic/v1/messages");
    let client = Client::new();

    // The status endpoint is behind the token like the rest of the API.
    let anonymous = client
        .get(format!("{base}/api/recorder"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let stats = || async {
        client
            .get(format!("{base}/api/recorder"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };

    // Two stalled maximum-size uploads reserve the whole minimum budget.
    let mut stalled = JoinSet::new();
    for _ in 0..2 {
        let (client, url) = (client.clone(), messages.clone());
        stalled.spawn(async move {
            let first = futures_util::stream::once(async {
                Ok::<_, std::io::Error>(Bytes::from_static(b"{"))
            });
            let body = futures_util::StreamExt::chain(first, futures_util::stream::pending());
            let _ = client
                .post(url)
                .header(
                    header::CONTENT_LENGTH,
                    blackbox_proxy::MAX_INFERENCE_REQUEST,
                )
                .body(reqwest::Body::wrap_stream(body))
                .send()
                .await;
        });
    }
    timeout(LIMIT, async {
        while stats().await["reserved_bytes"] != blackbox_proxy::MIN_MEMORY_BUDGET {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stalled uploads never reserved the budget");

    // A third upload waits for room, then is refused without reaching upstream.
    let refused = timeout(
        Duration::from_secs(20),
        client.post(&messages).body("{\"stream\":false}").send(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refused.headers()[header::RETRY_AFTER], "5");
    assert_eq!(stats().await["rejected_uploads"], 1);

    // Abandoned uploads give their budget back, and traffic flows again.
    stalled.abort_all();
    while stalled.join_next().await.is_some() {}
    let accepted = client
        .post(&messages)
        .body("{\"stream\":false}")
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), StatusCode::OK);
    accepted.bytes().await.unwrap();
    timeout(LIMIT, async {
        while stats().await["reserved_bytes"] != 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("budget was not released");
    proxy.finish().await;
}

#[tokio::test]
async fn credentials_reach_the_provider_but_are_masked_in_history() {
    const KEY: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    const GOOGLE: &str = "AIzaSyA-0123456789abcdefghijklmnopqrstu";
    for redact in [true, false] {
        let root = tempdir().unwrap();
        let store = Store::open(root.path()).await.unwrap();
        let (session, branch) = store.create_session("redact").await.unwrap();
        let mut servers = JoinSet::new();
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = received.clone();
        let upstream = listen(
            Router::new().fallback(move |request: Request| {
                let seen = seen.clone();
                async move {
                    let query = request.uri().query().unwrap_or("").to_owned();
                    let body = axum::body::to_bytes(request.into_body(), 1 << 20)
                        .await
                        .unwrap();
                    seen.lock().unwrap().push((query, body));
                    axum::Json(json!({
                        "content": [{"type": "text", "text": format!("your key is {KEY}")}],
                        "usage": {"input_tokens": 3, "output_tokens": 4}
                    }))
                }
            }),
            &mut servers,
        )
        .await;
        let proxy = blackbox_proxy::RecordingProxy::new(Upstreams {
            anthropic: &upstream,
            ..Default::default()
        })
        .unwrap();
        let proxy = if redact {
            proxy
        } else {
            proxy.without_redaction()
        };
        let app = proxy.router(store.clone(), &branch, ApiToken::new(TOKEN));
        let base = listen(app, &mut servers).await;
        let request = json!({
            "model": "claude-opus-5-5",
            "messages": [{"role": "user", "content": format!("export ANTHROPIC_API_KEY={KEY}")}]
        });
        let reply = Client::new()
            .post(format!("{base}/anthropic/v1/messages?key={GOOGLE}"))
            .json(&request)
            .send()
            .await
            .unwrap();
        // The client still gets the provider's exact answer.
        assert!(reply.text().await.unwrap().contains(KEY));
        let recorded = events(&store, session.id).await;
        proxy.finish().await;
        // The provider always gets the request exactly as sent.
        let (query, body) = received.lock().unwrap().pop().unwrap();
        assert_eq!(query, format!("key={GOOGLE}"));
        assert!(String::from_utf8_lossy(&body).contains(KEY));

        let stored = serde_json::to_string(&recorded).unwrap();
        assert_eq!(stored.contains(KEY), !redact, "{stored}");
        assert_eq!(stored.contains(GOOGLE), !redact, "{stored}");
        if redact {
            assert!(stored.contains("ANTHROPIC_API_KEY=[REDACTED]"));
            assert!(stored.contains("your key is [REDACTED]"));
            assert!(stored.contains("key=[REDACTED]"));
            drop(store);
            // Nothing in the database files holds the key either.
            for entry in std::fs::read_dir(root.path().join(".blackbox")).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    let bytes = std::fs::read(&path).unwrap();
                    assert!(
                        !bytes.windows(KEY.len()).any(|w| w == KEY.as_bytes()),
                        "{path:?}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn over_the_storage_quota_bodies_become_placeholders_but_usage_and_checkpoints_stay() {
    use blackbox_core::RecorderStatus;
    use blackbox_proxy::RecordingProxy;
    let project = tempdir().unwrap();
    std::fs::write(project.path().join("a.txt"), "kept").unwrap();
    let store = Store::open(project.path()).await.unwrap();
    let (session, branch) = store.create_session("quota").await.unwrap();
    let mut servers = JoinSet::new();
    let reply = json!({"id":"r1","usage":{"prompt_tokens":7,"completion_tokens":3}});
    let upstream = Router::new().fallback(move || {
        let reply = reply.clone();
        async move { axum::Json(reply) }
    });
    let upstream = listen(upstream, &mut servers).await;
    // Any stored history at all is over a one-byte quota.
    let app = RecordingProxy::new(Upstreams {
        openai: &upstream,
        anthropic: &upstream,
        llama: &upstream,
    })
    .unwrap()
    .with_storage_quota(1)
    .router(store.clone(), &branch, ApiToken::new(TOKEN));
    let proxy = listen(app, &mut servers).await;
    let client = Client::new();
    let status = || async {
        client
            .get(format!("{proxy}/api/recorder"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json::<RecorderStatus>()
            .await
            .unwrap()
    };
    timeout(LIMIT, async {
        while status().await.stored_bytes.is_none() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the stored history was never measured");

    let request = json!({"model":"m","messages":[{"role":"user","content":"hi"}]});
    let sent = serde_json::to_vec(&request).unwrap();
    let response = client
        .post(format!("{proxy}/openai/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(sent.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "traffic is never blocked"
    );
    let history = events(&store, session.id).await;
    let EventKind::Request { body, .. } = &history[0].kind else {
        panic!("{:?}", history[0].kind)
    };
    assert_eq!(body["omitted"], "storage quota reached; body not recorded");
    assert_eq!(body["bytes"], sent.len());
    let EventKind::Response { body, usage, .. } = &history[1].kind else {
        panic!("{:?}", history[1].kind)
    };
    assert_eq!(body["omitted"], "storage quota reached; body not recorded");
    let usage = usage.as_ref().expect("usage is still recorded");
    assert_eq!((usage.input_tokens, usage.output_tokens), (7, 3));

    // Checkpoints still work, so restores stay possible.
    let checkpoint = client
        .post(format!("{proxy}/api/sessions/{}/events", session.id))
        .bearer_auth(TOKEN)
        .json(&json!({"branch_id": branch.id}))
        .send()
        .await
        .unwrap();
    assert_eq!(checkpoint.status(), StatusCode::CREATED);
    let status = status().await;
    assert_eq!(status.storage_quota_bytes, Some(1));
    assert_eq!(status.omitted_for_quota, 2);
}

#[tokio::test]
async fn codex_websocket_probe_falls_back_without_recording_a_failed_request() {
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (session, branch) = store.create_session("Codex").await.unwrap();
    let mut servers = JoinSet::new();
    let app = router(
        store.clone(),
        &branch,
        Upstreams::default(),
        ApiToken::new(TOKEN),
    )
    .unwrap();
    let base = listen(app, &mut servers).await;
    for route in ["codex", "codex-api"] {
        let response = Client::new()
            .get(format!("{base}/{route}/responses"))
            .header(header::UPGRADE, "websocket")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
    assert!(store.events(session.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn gemini_streams_usage_and_checkpoints_before_tool_dispatch() {
    let root = tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let (session, branch) = store.create_session("gemini").await.unwrap();
    let mut servers = JoinSet::new();
    let gate = Arc::new(Notify::new());
    let sent = gate.clone();
    let upstream = Router::new().fallback(move |request: Request| {
        let gate = sent.clone();
        async move {
            assert!(request.uri().path().ends_with(":streamGenerateContent"));
            let body = async_stream::stream! {
                yield Ok::<_, std::io::Error>(Bytes::from_static(b"data: {\"candidates\":[]}\n\n"));
                gate.notified().await;
                yield Ok(Bytes::from_static(b"data: {\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":3,\"thoughtsTokenCount\":2,\"cachedContentTokenCount\":4}}\n\n"));
            };
            Response::builder().header(header::CONTENT_TYPE,"text/event-stream").body(Body::from_stream(body)).unwrap()
        }
    });
    let upstream = listen(upstream, &mut servers).await;
    let proxy = blackbox_proxy::RecordingProxy::new(Upstreams::default())
        .unwrap()
        .with_gemini_upstreams(&upstream, &upstream)
        .unwrap();
    let app = proxy.router(store.clone(), &branch, ApiToken::new(TOKEN));
    let base = listen(app, &mut servers).await;
    let mut response = Client::new()
        .post(format!(
            "{base}/gemini/v1beta/models/gemini-test:streamGenerateContent?alt=sse"
        ))
        .json(&json!({"contents":[],"tools":[{"functionDeclarations":[{"name":"edit"}]}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let first = timeout(LIMIT, response.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first, "data: {\"candidates\":[]}\n\n");
    gate.notify_one();
    response.bytes().await.unwrap();
    let history = timeout(LIMIT, async {
        loop {
            let history = store.events(session.id).await.unwrap();
            if history.len() == 3 {
                break history;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(history[0].kind, EventKind::Snapshot));
    assert!(matches!(&history[1].kind, EventKind::Request {provider,..} if provider == "gemini"));
    assert!(
        matches!(&history[2].kind, EventKind::Response {usage:Some(usage),..}
        if usage.input_tokens == 12 && usage.output_tokens == 5 && usage.cache_read_tokens == Some(4))
    );
    assert!(history[1].snapshot_id.is_some());
    let stats = store.usage_stats(Some(session.id)).await.unwrap();
    assert_eq!(stats.total.usage_reported, 1);
    assert!(
        stats
            .groups
            .iter()
            .any(|g| g.provider == "gemini" && g.model.as_deref() == Some("gemini-test"))
    );
}
