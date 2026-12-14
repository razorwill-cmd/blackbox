use std::{fs, time::Duration};

use axum::{Json, Router, routing::post};
use blackbox_core::{Branch, ChangeKind, Event, EventKind, Session, SnapshotDiff, WsMessage};
use blackbox_proxy::{ApiToken, Upstreams, router};
use blackbox_store::Store;
use futures_util::StreamExt;
use reqwest::{Client, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

const TOKEN: &str = "test-token-0123456789abcdef0123456789";

fn signed(url: &str) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    request
}

struct App {
    root: TempDir,
    store: Store,
    session: Session,
    branch: Branch,
    url: String,
    client: Client,
    _servers: JoinSet<()>,
}

async fn listen(router: Router, servers: &mut JoinSet<()>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    servers.spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

impl App {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).await.unwrap();
        let (session, branch) = store.create_session("recording").await.unwrap();
        let mut servers = JoinSet::new();
        let provider = Router::new().route(
            "/v1/responses",
            post(|| async { Json(json!({"output_text":"ok"})) }),
        );
        let upstream = listen(provider, &mut servers).await;
        let router = router(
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
        let url = listen(router, &mut servers).await;
        let mut auth = reqwest::header::HeaderMap::new();
        auth.insert(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {TOKEN}").parse().unwrap(),
        );
        let client = Client::builder()
            .default_headers(auth)
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            root,
            store,
            session,
            branch,
            url,
            client,
            _servers: servers,
        }
    }

    fn events_path(&self) -> String {
        format!("/api/sessions/{}/events", self.session.id)
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> T {
        self.client
            .get(format!("{}{path}", self.url))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn checkpoint(&self) -> Event {
        let response = self
            .client
            .post(format!("{}{}", self.url, self.events_path()))
            .json(&json!({"branch_id": self.branch.id}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json().await.unwrap()
    }

    fn rewind(&self, session: i64, event: i64) -> reqwest::RequestBuilder {
        self.client.post(format!(
            "{}/api/sessions/{session}/rewind/{event}",
            self.url
        ))
    }
}

#[tokio::test]
async fn rewind_restores_selected_checkpoint_and_preserves_history() {
    let app = App::new().await;
    let root = app.root.path();
    fs::write(root.join(".gitignore"), "local.cache\n").unwrap();
    fs::write(root.join("source"), "first version\n").unwrap();
    fs::write(root.join("image"), [255, 0, 128]).unwrap();
    let first = app.checkpoint().await;
    fs::write(root.join("source"), "second version\n").unwrap();
    fs::remove_file(root.join("image")).unwrap();
    fs::write(root.join("new"), "newer").unwrap();
    let second = app.checkpoint().await;
    fs::write(root.join("source"), "unrecorded").unwrap();
    fs::write(root.join("local.cache"), "keep").unwrap();
    let response = app.rewind(app.session.id, first.id).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: Value = response.json().await.unwrap();
    let safety = app.store.recent_captures(1).await.unwrap().pop().unwrap();
    assert_eq!(safety.label, "pre_rewind_safety");
    assert_eq!(
        result,
        json!({"safety_snapshot_id": safety.snapshot_id, "event_id":first.id, "snapshot_id":first.snapshot_id, "session_id":app.session.id})
    );
    assert_eq!(fs::read(root.join("source")).unwrap(), b"first version\n");
    assert_eq!(fs::read(root.join("image")).unwrap(), [255, 0, 128]);
    assert!(!root.join("new").exists());
    assert_eq!(fs::read(root.join("local.cache")).unwrap(), b"keep");
    let history: Vec<Event> = app.get(&app.events_path()).await;
    assert_eq!(history, vec![first, second]);
    assert_eq!(
        app.get::<Vec<Session>>("/api/sessions").await,
        std::slice::from_ref(&app.session)
    );
    assert_eq!(
        app.get::<Vec<Branch>>(&format!("/api/sessions/{}/branches", app.session.id))
            .await,
        [app.branch]
    );
}

#[tokio::test]
async fn diff_compares_historical_text_and_binary_files() {
    let app = App::new().await;
    let root = app.root.path();
    fs::write(root.join("file"), "context\nold\n").unwrap();
    fs::write(root.join("removed"), "gone\n").unwrap();
    fs::write(root.join("unchanged"), "same").unwrap();
    let first = app.checkpoint().await.snapshot_id.unwrap();
    fs::write(root.join("file"), "context\nnew\n").unwrap();
    fs::write(root.join("binary"), [0, 255]).unwrap();
    fs::remove_file(root.join("removed")).unwrap();
    let second = app.checkpoint().await.snapshot_id.unwrap();
    fs::write(root.join("file"), "outside recorded history").unwrap();

    let diff: SnapshotDiff = app.get(&format!("/api/snapshots/{second}/diff")).await;
    assert_eq!(diff.snapshot_id, second);
    assert_eq!(diff.base_id.as_deref(), Some(first.as_str()));
    assert_eq!(
        diff.changes
            .iter()
            .map(|c| (c.path.as_str(), c.change))
            .collect::<Vec<_>>(),
        [
            ("binary", ChangeKind::Added),
            ("file", ChangeKind::Modified),
            ("removed", ChangeKind::Deleted)
        ]
    );
    assert!(diff.changes[0].patch.is_none());
    assert!(diff.changes[0].after.is_some());
    assert!(
        diff.changes[1]
            .patch
            .as_ref()
            .unwrap()
            .contains("-old\n+new\n")
    );
    assert!(diff.changes[2].patch.as_ref().unwrap().contains("-gone\n"));
    let initial: SnapshotDiff = app.get(&format!("/api/snapshots/{first}/diff")).await;
    assert!(initial.base_id.is_none());
    assert!(
        initial
            .changes
            .iter()
            .all(|c| c.change == ChangeKind::Added)
    );
    let same: SnapshotDiff = app
        .get(&format!("/api/snapshots/{second}/diff?base={second}"))
        .await;
    assert!(same.changes.is_empty());
}

#[tokio::test]
async fn invalid_rewinds_leave_workspace_untouched() {
    let app = App::new().await;
    let file = app.root.path().join("file");
    fs::write(&file, "checkpoint").unwrap();
    let event = app.checkpoint().await;
    fs::write(&file, "current").unwrap();
    let (other, _) = app.store.create_session("other").await.unwrap();
    let no_snapshot = app
        .store
        .log_event(
            app.session.id,
            app.branch.id,
            EventKind::Request {
                provider: "test".into(),
                body: json!({}),
            },
            None,
        )
        .await
        .unwrap();
    for (session_id, event_id, status) in [
        (other.id, event.id, StatusCode::NOT_FOUND),
        (app.session.id, -1, StatusCode::NOT_FOUND),
        (app.session.id, no_snapshot.id, StatusCode::CONFLICT),
    ] {
        assert_eq!(
            app.rewind(session_id, event_id)
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }
    assert_eq!(
        app.rewind(app.session.id, event.id)
            .header("Origin", "https://elsewhere.example")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(fs::read(&file).unwrap(), b"current");
    for path in ["/api/snapshots/missing/diff", "/api/sessions/-1/events"] {
        assert_eq!(
            app.client
                .get(format!("{}{path}", app.url))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn next_message(socket: &mut Socket) -> WsMessage {
    let frame = timeout(Duration::from_secs(4), socket.next())
        .await
        .expect("live event timed out")
        .unwrap()
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

#[tokio::test]
async fn antigravity_activity_is_authenticated_and_streamed_to_the_dashboard() {
    let app = App::new().await;
    let url = format!("{}/api/integrations/antigravity", app.url);
    let body = json!({"conversation_id":"conv-test", "event":"PostToolUse", "model":"gemini-test", "tool":"edit_file"});
    assert_eq!(
        Client::new()
            .post(&url)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let (mut socket, _) = connect_async(signed(&format!(
        "{}/ws",
        app.url.replace("http://", "ws://")
    )))
    .await
    .unwrap();
    assert_eq!(
        app.client
            .post(&url)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let WsMessage::SessionCreated(session) = next_message(&mut socket).await else {
        panic!("missing agent session")
    };
    assert_eq!(session.name, "Run · Antigravity · conv-test");
    assert!(matches!(
        next_message(&mut socket).await,
        WsMessage::BranchCreated(_)
    ));
    let WsMessage::EventLogged(event) = next_message(&mut socket).await else {
        panic!("missing activity")
    };
    assert_eq!(event.session_id, session.id);
    assert!(
        matches!(event.kind, EventKind::Activity { app, event, model: Some(model), tool: Some(tool) }
        if app == "Antigravity" && event == "PostToolUse" && model == "gemini-test" && tool == "edit_file")
    );
    assert_eq!(
        app.client
            .post(&url)
            .json(&json!({"conversation_id":"conv-test", "event":"unknown"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn connected_clients_receive_committed_provider_and_checkpoint_events() {
    let app = App::new().await;
    let ws_url = format!("{}/ws", app.url.replace("http://", "ws://"));
    let (mut left, _) = connect_async(signed(&ws_url)).await.unwrap();
    let (mut right, _) = connect_async(signed(&ws_url)).await.unwrap();

    let resp = app
        .client
        .post(format!("{}/api/sessions", app.url))
        .json(&json!({"name":"new session"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created: Value = resp.json().await.unwrap();
    let session: Session = serde_json::from_value(created["session"].clone()).unwrap();
    let branch: Branch = serde_json::from_value(created["branch"].clone()).unwrap();
    for socket in [&mut left, &mut right] {
        assert_eq!(
            next_message(socket).await,
            WsMessage::SessionCreated(session.clone())
        );
        assert_eq!(
            next_message(socket).await,
            WsMessage::BranchCreated(branch.clone())
        );
    }

    let checkpoint = app.checkpoint().await;
    let _: Value = app
        .client
        .post(format!("{}/openai/v1/responses", app.url))
        .json(&json!({"input":"test"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut delivered = Vec::new();
    for _ in 0..3 {
        let msg = next_message(&mut left).await;
        assert_eq!(msg, next_message(&mut right).await);
        let WsMessage::EventLogged(event) = msg else {
            panic!("expected an event");
        };
        delivered.push(event);
    }
    assert_eq!(delivered[0], checkpoint);
    assert!(matches!(delivered[1].kind, EventKind::Request { .. }));
    assert!(
        matches!(delivered[2].kind, EventKind::Response {request_id, ..} if request_id == delivered[1].id)
    );
    assert_eq!(delivered, app.get::<Vec<Event>>(&app.events_path()).await);
}

#[tokio::test]
async fn websocket_observes_checkpoint_from_an_independent_store() {
    let app = App::new().await;
    let (mut socket, _) = connect_async(signed(&format!(
        "{}/ws",
        app.url.replace("http://", "ws://")
    )))
    .await
    .unwrap();
    let mcp_store = Store::open(app.root.path()).await.unwrap();
    let (session, branch) = mcp_store.create_session("MCP").await.unwrap();
    let (_, event) = mcp_store
        .checkpoint(session.id, branch.id, "baseline")
        .await
        .unwrap();
    assert_eq!(
        next_message(&mut socket).await,
        WsMessage::SessionCreated(session)
    );
    assert_eq!(
        next_message(&mut socket).await,
        WsMessage::BranchCreated(branch)
    );
    assert_eq!(
        next_message(&mut socket).await,
        WsMessage::EventLogged(event)
    );
}

#[tokio::test]
async fn history_and_live_feed_require_the_token() {
    let app = App::new().await;
    let kept = app.checkpoint().await;
    fs::write(app.root.path().join("note.txt"), "unrecorded").unwrap();
    let anonymous = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let url = |path: &str| format!("{}{path}", app.url);

    // No token, a wrong Bearer token, and a cookie meant for another port.
    let port = app.url.rsplit(':').next().unwrap().to_owned();
    for request in [
        anonymous.get(url("/api/sessions")),
        anonymous
            .get(url("/api/sessions"))
            .bearer_auth("wrong-token-0123456789abcdef0123456789"),
        anonymous
            .get(url("/api/sessions"))
            .header("cookie", format!("blackbox_token_1={TOKEN}")),
        anonymous.post(url(&format!(
            "/api/sessions/{}/rewind/{}",
            app.session.id, kept.id
        ))),
        anonymous
            .post(url(&app.events_path()))
            .json(&json!({"branch_id": app.branch.id})),
    ] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body: serde_json::Value = response.json().await.unwrap();
        assert!(body["error"].as_str().unwrap().contains("blackbox start"));
    }
    // The refused rewind and checkpoint changed nothing.
    assert_eq!(
        fs::read_to_string(app.root.path().join("note.txt")).unwrap(),
        "unrecorded"
    );
    assert_eq!(app.store.events(app.session.id).await.unwrap().len(), 1);
    let ws = format!("{}/ws", app.url.replace("http://", "ws://"));
    assert!(connect_async(&ws).await.is_err());

    // A wrong link is refused; the right one sets a cookie for this port only.
    let bad = anonymous.get(url("/auth?token=nope")).send().await.unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    let login = anonymous
        .get(url(&format!("/auth?token={TOKEN}")))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    assert_eq!(login.headers()["location"], "/");
    let cookie = login.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(cookie.starts_with(&format!("blackbox_token_{port}={TOKEN};")));
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    let pair = cookie.split(';').next().unwrap().to_owned();
    let sessions = anonymous
        .get(url("/api/sessions"))
        .header("cookie", &pair)
        .send()
        .await
        .unwrap();
    assert_eq!(sessions.status(), StatusCode::OK);
    let mut request = {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        ws.as_str().into_client_request().unwrap()
    };
    request
        .headers_mut()
        .insert("cookie", pair.parse().unwrap());
    assert!(connect_async(request).await.is_ok());

    // Provider routes stay open: agents authenticate to their provider.
    let provider = anonymous
        .post(url("/openai/v1/responses"))
        .json(&json!({"input":"hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(provider.status(), StatusCode::OK);
}

#[tokio::test]
async fn session_stats_count_usage_failures_and_unknowns_without_bodies() {
    use blackbox_core::{HttpMetadata, SessionStats, TokenUsage};
    let app = App::new().await;
    let (session, branch) = (app.session.id, app.branch.id);
    let http = |method: &str, path: &str, complete: bool| HttpMetadata {
        method: method.into(),
        path_and_query: path.into(),
        content_type: Some("application/json".into()),
        content_encoding: None,
        complete,
    };
    let request = |body| EventKind::Request {
        provider: "anthropic".into(),
        body,
    };
    let response = |status, body, usage| EventKind::Response {
        request_id: 0,
        status,
        body,
        usage,
    };
    let usage = |input, output, cost| {
        Some(TokenUsage {
            input_tokens: input,
            output_tokens: output,
            cost_usd_micros: cost,
            ..Default::default()
        })
    };
    let store = &app.store;
    store
        .log_http_event(
            session,
            branch,
            request(json!({"secret":"body"})),
            http("POST", "/v1/messages", true),
        )
        .await
        .unwrap();
    // Priced, unpriced, unreported, failed and non-inference responses.
    for (status, path, usage, complete) in [
        (200, "/v1/messages", usage(100, 20, Some(1500)), true),
        (200, "/v1/messages?beta=true", usage(10, 5, None), true),
        (200, "/v1/messages", None, false),
        (529, "/v1/messages", None, true),
        (200, "/v1/models", None, true),
    ] {
        store
            .log_http_event(
                session,
                branch,
                response(status, json!({}), usage),
                http(
                    if path == "/v1/models" { "GET" } else { "POST" },
                    path,
                    complete,
                ),
            )
            .await
            .unwrap();
    }
    store
        .log_http_event(
            session,
            branch,
            response(200, json!({"omitted":"too big","bytes":1}), None),
            http("POST", "/v1/messages", true),
        )
        .await
        .unwrap();
    app.checkpoint().await;
    let (empty, _) = store.create_session("empty").await.unwrap();

    let anonymous = Client::new()
        .get(format!("{}/api/stats/sessions", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let stats: Vec<SessionStats> = app.get("/api/stats/sessions").await;
    assert_eq!(stats.len(), 2);
    let first = &stats[0];
    assert_eq!(first.session_id, session);
    assert_eq!(
        (
            first.events,
            first.requests,
            first.responses,
            first.checkpoints
        ),
        (8, 1, 6, 1)
    );
    assert_eq!(first.branches, 1);
    assert_eq!(first.failed_responses, 1);
    // The interrupted body and the size placeholder.
    assert_eq!(first.incomplete, 2);
    // Four successful POST /messages responses; the model listing and 529 are not billable.
    assert_eq!(first.usage_expected, 4);
    assert_eq!(
        (
            first.usage_reported,
            first.input_tokens,
            first.output_tokens
        ),
        (2, 110, 25)
    );
    assert_eq!((first.priced, first.cost_usd_micros), (1, 1500));
    assert!(first.last_event_ms.is_some());
    assert_eq!(
        stats[1],
        SessionStats {
            session_id: empty.id,
            branches: 1,
            ..Default::default()
        }
    );
    // No body content leaks into the totals.
    let text = app
        .client
        .get(format!("{}/api/stats/sessions", app.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!text.contains("secret"));
}

#[tokio::test]
async fn session_names_are_required_and_bounded() {
    let app = App::new().await;
    let post = |name: String| {
        app.client
            .post(format!("{}/api/sessions", app.url))
            .json(&json!({ "name": name }))
            .send()
    };
    assert_eq!(
        post("   ".into()).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post("é".repeat(201)).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let created = post("é".repeat(200)).await.unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let body: Value = created.json().await.unwrap();
    assert_eq!(
        body["session"]["name"].as_str().unwrap().chars().count(),
        200
    );
    assert_eq!(body["branch"]["name"], "main");
}

#[tokio::test]
async fn usage_stats_group_by_provider_model_and_time_without_bodies() {
    use blackbox_core::{HttpMetadata, TokenUsage, UsageStats};
    let app = App::new().await;
    let store = &app.store;
    let (session, branch) = (app.session.id, app.branch.id);
    let http = |path: &str, complete: bool| HttpMetadata {
        method: "POST".into(),
        path_and_query: path.into(),
        content_type: None,
        content_encoding: None,
        complete,
    };
    let request = |provider: &str, body| EventKind::Request {
        provider: provider.into(),
        body,
    };
    let response = |request_id, status, usage| EventKind::Response {
        request_id,
        status,
        body: json!({"text": "private reply"}),
        usage,
    };
    let opus = store
        .log_http_event(
            session,
            branch,
            request(
                "anthropic",
                json!({"model": "claude-opus-5-5", "secret": "prompt"}),
            ),
            http("/v1/messages", true),
        )
        .await
        .unwrap();
    let cached = TokenUsage {
        input_tokens: 1000,
        output_tokens: 50,
        cost_usd_micros: Some(900),
        cache_read_tokens: Some(800),
        cache_write_tokens: Some(100),
    };
    store
        .log_http_event(
            session,
            branch,
            response(opus, 200, Some(cached)),
            http("/v1/messages", true),
        )
        .await
        .unwrap();
    let again = store
        .log_http_event(
            session,
            branch,
            request("anthropic", json!({"model": "claude-opus-5-5"})),
            http("/v1/messages", true),
        )
        .await
        .unwrap();
    store
        .log_http_event(
            session,
            branch,
            response(again, 529, None),
            http("/v1/messages", true),
        )
        .await
        .unwrap();
    let gpt = store
        .log_http_event(
            session,
            branch,
            request("openai", json!({"omitted": "too big", "bytes": 9})),
            http("/v1/chat/completions", true),
        )
        .await
        .unwrap();
    let plain = TokenUsage {
        input_tokens: 10,
        output_tokens: 5,
        ..Default::default()
    };
    store
        .log_http_event(
            session,
            branch,
            response(gpt, 200, Some(plain)),
            http("/v1/chat/completions", false),
        )
        .await
        .unwrap();
    app.checkpoint().await;
    // Another session's traffic counts only in the all-sessions view.
    let (other, other_branch) = store.create_session("other").await.unwrap();
    store
        .log_http_event(
            other.id,
            other_branch.id,
            request("llama", json!({})),
            http("/completion", true),
        )
        .await
        .unwrap();

    let stats: UsageStats = app
        .get(&format!("/api/stats/usage?session={session}"))
        .await;
    assert_eq!(stats.session_id, Some(session));
    let t = &stats.total;
    assert_eq!(
        (t.requests, t.responses, t.failed, t.interrupted, t.omitted),
        (3, 3, 1, 1, 1)
    );
    assert_eq!((t.usage_expected, t.usage_reported, t.priced), (2, 2, 1));
    assert_eq!(
        (t.input_tokens, t.output_tokens, t.cost_usd_micros),
        (1010, 55, 900)
    );
    assert_eq!(
        (t.cache_reported, t.cache_read_tokens, t.cache_write_tokens),
        (1, 800, 100)
    );
    let names: Vec<_> = stats
        .groups
        .iter()
        .map(|g| (g.provider.as_str(), g.model.as_deref(), g.totals.requests))
        .collect();
    assert_eq!(
        names,
        [
            ("anthropic", Some("claude-opus-5-5"), 2),
            ("openai", None, 1)
        ]
    );
    assert_eq!(stats.groups[0].totals.failed, 1);
    assert_eq!(stats.bucket_ms, 60_000);
    assert_eq!(
        stats
            .buckets
            .iter()
            .map(|b| b.totals.requests + b.totals.responses)
            .sum::<u64>(),
        6
    );

    let all: UsageStats = app.get("/api/stats/usage").await;
    assert_eq!((all.session_id, all.total.requests), (None, 4));
    let text = app
        .client
        .get(format!("{}/api/stats/usage", app.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!text.contains("secret") && !text.contains("private"));
    let missing = app
        .client
        .get(format!("{}/api/stats/usage?session=999", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let anonymous = Client::new()
        .get(format!("{}/api/stats/usage", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn recorder_status_names_the_recording_session() {
    use blackbox_core::RecorderStatus;
    let app = App::new().await;
    let status: RecorderStatus = app.get("/api/recorder").await;
    assert_eq!(
        (status.session_id, status.branch_id),
        (app.session.id, app.branch.id)
    );
    assert!(status.redact);
    assert!(status.started_at_ms > 1_700_000_000_000);
    assert!(status.budget_bytes >= blackbox_proxy::MIN_MEMORY_BUDGET);
    let anonymous = Client::new()
        .get(format!("{}/api/recorder", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn restore_preview_lists_changes_and_protected_paths_without_writing() {
    use blackbox_core::RestorePreview;
    let app = App::new().await;
    let root = app.root.path();
    fs::write(root.join("a.txt"), "one").unwrap();
    fs::write(root.join("c.txt"), "gone soon").unwrap();
    fs::write(root.join("keep.txt"), "then").unwrap();
    let event = app.checkpoint().await;
    let id = event.snapshot_id.unwrap();
    fs::write(root.join("a.txt"), "two").unwrap();
    fs::write(root.join("b.txt"), "new").unwrap();
    fs::remove_file(root.join("c.txt")).unwrap();
    fs::write(root.join("keep.txt"), "now").unwrap();
    fs::write(root.join(".blackboxignore"), "keep.txt\n").unwrap();
    let captures = app.store.recent_captures(100).await.unwrap().len();

    let preview: RestorePreview = app
        .get(&format!("/api/snapshots/{id}/restore-preview"))
        .await;
    let changes: Vec<_> = preview
        .changes
        .iter()
        .map(|c| (c.path.as_str(), c.change))
        .collect();
    assert_eq!(
        changes,
        [
            (".blackboxignore", ChangeKind::Deleted),
            ("a.txt", ChangeKind::Modified),
            ("b.txt", ChangeKind::Deleted),
            ("c.txt", ChangeKind::Added),
        ]
    );
    assert_eq!(preview.protected, ["keep.txt"]);
    assert_eq!(preview.snapshot_id, id);
    // Nothing was restored or recorded.
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "two");
    assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "now");
    assert!(!root.join("c.txt").exists());
    assert_eq!(
        app.store.recent_captures(100).await.unwrap().len(),
        captures
    );

    let status = |path: String| {
        let request = app.client.get(format!("{}{path}", app.url));
        async move { request.send().await.unwrap().status() }
    };
    assert_eq!(
        status("/api/snapshots/zz/restore-preview".into()).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status(format!("/api/snapshots/{}/restore-preview", "0".repeat(64))).await,
        StatusCode::NOT_FOUND
    );
    let anonymous = Client::new()
        .get(format!("{}/api/snapshots/{id}/restore-preview", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn restoring_the_safety_snapshot_undoes_a_rewind() {
    use blackbox_core::SnapshotRecord;
    let app = App::new().await;
    let root = app.root.path();
    fs::write(root.join("a.txt"), "checkpointed").unwrap();
    let event = app.checkpoint().await;
    fs::write(root.join("a.txt"), "later edit").unwrap();
    let rewound: Value = app
        .rewind(app.session.id, event.id)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(root.join("a.txt")).unwrap(),
        "checkpointed"
    );
    let safety = rewound["safety_snapshot_id"].as_str().unwrap();

    let undo: Value = app
        .client
        .post(format!("{}/api/snapshots/{safety}/restore", app.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(root.join("a.txt")).unwrap(),
        "later edit"
    );
    assert_eq!(undo["snapshot_id"], safety);
    // The undo saved the rewound workspace in turn.
    let captures: Vec<SnapshotRecord> = app.get("/api/snapshots?limit=1").await;
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0].label, "pre_rewind_safety");
    assert_eq!(captures[0].snapshot_id, undo["safety_snapshot_id"]);

    // Page back through captures, and filter by label.
    let all: Vec<SnapshotRecord> = app.get("/api/snapshots").await;
    assert!(all.len() >= 3, "{all:?}");
    let first: Vec<SnapshotRecord> = app.get("/api/snapshots?limit=1").await;
    let older: Vec<SnapshotRecord> = app
        .get(&format!("/api/snapshots?limit=10&before={}", first[0].id))
        .await;
    assert_eq!(older, all[1..]);
    let safety_only: Vec<SnapshotRecord> = app.get("/api/snapshots?label=pre_rewind_safety").await;
    assert_eq!(safety_only.len(), 2);
    assert!(safety_only.iter().all(|r| r.label == "pre_rewind_safety"));
    let none: Vec<SnapshotRecord> = app
        .get(&format!(
            "/api/snapshots?label=pre_rewind_safety&before={}",
            safety_only[1].id
        ))
        .await;
    assert!(none.is_empty());

    let bad = app
        .client
        .get(format!("{}/api/snapshots?limit=0", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let anonymous = Client::new()
        .post(format!("{}/api/snapshots/{safety}/restore", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn session_events_are_paged_newest_first() {
    use blackbox_core::Event;
    let app = App::new().await;
    fs::write(app.root.path().join("a.txt"), "x").unwrap();
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(app.checkpoint().await.id);
    }
    let all: Vec<Event> = app.get(&app.events_path()).await;
    assert_eq!(all.iter().map(|e| e.id).collect::<Vec<_>>(), ids);
    // The newest page, oldest first, then the pages before it.
    let app = &app;
    let page = |query: String| {
        let path = format!("{}?{query}", app.events_path());
        async move {
            app.get::<Vec<Event>>(&path)
                .await
                .iter()
                .map(|e| e.id)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(page("limit=2".into()).await, ids[3..]);
    assert_eq!(page(format!("limit=2&before={}", ids[3])).await, ids[1..3]);
    assert_eq!(page(format!("limit=2&before={}", ids[1])).await, ids[..1]);
    assert!(page(format!("limit=2&before={}", ids[0])).await.is_empty());
    for bad in ["limit=0", "limit=5001"] {
        let response = app
            .client
            .get(format!("{}{}?{bad}", app.url, app.events_path()))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test]
async fn a_restore_is_refused_when_the_project_changed_after_its_preview() {
    use blackbox_core::RestorePreview;
    let app = App::new().await;
    let root = app.root.path();
    fs::write(root.join("a.txt"), "checkpointed").unwrap();
    let id = app.checkpoint().await.snapshot_id.unwrap();
    fs::write(root.join("a.txt"), "edited").unwrap();
    let preview: RestorePreview = app
        .get(&format!("/api/snapshots/{id}/restore-preview"))
        .await;
    assert_eq!(preview.workspace.len(), 64);
    // Another editor writes a file the preview did not show.
    fs::write(root.join("new.txt"), "written after the preview").unwrap();
    let restore = |workspace: &str| {
        app.client
            .post(format!(
                "{}/api/snapshots/{id}/restore?workspace={workspace}",
                app.url
            ))
            .send()
    };
    let refused = restore(&preview.workspace).await.unwrap();
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let body: Value = refused.json().await.unwrap();
    assert!(
        body["error"].as_str().unwrap().contains("preview"),
        "{body}"
    );
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "edited");
    assert!(root.join("new.txt").exists());
    // A malformed fingerprint is a client error, not a restore.
    assert_eq!(
        restore("abc").await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    // Previewing again shows the new file, and that preview's restore runs.
    let again: RestorePreview = app
        .get(&format!("/api/snapshots/{id}/restore-preview"))
        .await;
    assert_ne!(again.workspace, preview.workspace);
    assert!(again.changes.iter().any(|c| c.path == "new.txt"));
    restore(&again.workspace)
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        fs::read_to_string(root.join("a.txt")).unwrap(),
        "checkpointed"
    );
    assert!(!root.join("new.txt").exists());
}

#[tokio::test]
async fn storage_stats_and_gc_preview_then_delete_only_when_confirmed() {
    use blackbox_core::{GcResult, StorageStats};
    let app = App::new().await;
    let root = app.root.path();
    fs::write(root.join("a.txt"), "kept").unwrap();
    app.checkpoint().await;
    app.checkpoint().await;
    let stray = root.join(".blackbox/objects").join("ab".repeat(32));
    fs::write(&stray, b"unreferenced").unwrap();

    let stats: StorageStats = app.get("/api/storage").await;
    assert_eq!(stats.captures, 2);
    assert_eq!(stats.snapshots, 1, "identical checkpoints share a manifest");
    assert_eq!(stats.timeline_snapshots, 1);
    assert_eq!(stats.safety_captures, 0);
    assert_eq!(stats.objects, 2);
    assert!(stats.database_bytes > 0 && stats.object_bytes > 0);
    assert!(stats.oldest_capture_ms.is_some());

    let preview: GcResult = app.get("/api/gc").await;
    assert!(preview.dry_run);
    assert_eq!((preview.objects_removed, preview.bytes_freed), (1, 12));
    assert!(stray.exists(), "a preview deletes nothing");

    let post = |body: Value| {
        let request = app.client.post(format!("{}/api/gc", app.url)).json(&body);
        async move { request.send().await.unwrap() }
    };
    assert_eq!(post(json!({})).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        post(json!({"confirm": true, "prune_older_than_days": 0}))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert!(stray.exists());
    let done: GcResult = post(json!({"confirm": true, "prune_older_than_days": 30}))
        .await
        .json()
        .await
        .unwrap();
    assert!(!done.dry_run);
    assert_eq!(done.prune_older_than_days, Some(30));
    assert_eq!((done.objects_removed, done.captures_removed), (1, 0));
    assert!(!stray.exists());
    let after: StorageStats = app.get("/api/storage").await;
    assert_eq!((after.captures, after.objects), (2, 1));

    let anonymous = Client::new()
        .post(format!("{}/api/gc", app.url))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn privacy_status_reports_masking_and_exclusions() {
    use blackbox_core::PrivacyStatus;
    let app = App::new().await;
    let status: PrivacyStatus = app.get("/api/privacy").await;
    assert!(status.token_required && status.redact);
    assert_eq!(
        status.listen, None,
        "this test router was not told its address"
    );
    assert!(status.exclusions.defaults.iter().any(|d| d == ".env"));
    assert!(!status.exclusions.ignore_file);
    assert_eq!(status.exclusions.error, None);

    fs::write(
        app.root.path().join(".blackboxignore"),
        "# local data\nbuild-cache/\n\n!tests/fixtures/test.pem\n",
    )
    .unwrap();
    let status: PrivacyStatus = app.get("/api/privacy").await;
    assert!(status.exclusions.ignore_file);
    assert_eq!(
        status.exclusions.rules,
        ["build-cache/", "!tests/fixtures/test.pem"]
    );

    fs::remove_file(app.root.path().join(".blackboxignore")).unwrap();
    fs::create_dir(app.root.path().join(".blackboxignore")).unwrap();
    let status: PrivacyStatus = app.get("/api/privacy").await;
    assert!(status.exclusions.error.is_some());

    let anonymous = Client::new()
        .get(format!("{}/api/privacy", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn runs_are_listed_newest_first_behind_the_token() {
    use blackbox_core::{Capability, CapabilityState, RecorderMode, RunCapabilities, RunRecord};
    let app = App::new().await;
    let unknown = Capability {
        state: CapabilityState::Unavailable,
        detail: "not observed".into(),
    };
    let capabilities = RunCapabilities {
        provider_traffic: unknown.clone(),
        tool_lifecycle: unknown.clone(),
        terminal_output: unknown.clone(),
        workspace_observation: unknown.clone(),
        recovery_checkpoints: unknown,
    };
    let mut ids = Vec::new();
    for uid in ["one", "two", "three"] {
        let run = app
            .store
            .insert_run(blackbox_store::NewRun {
                uid,
                session_id: app.session.id,
                recorder: RecorderMode::Owned,
                adapter: "generic",
                program: "agent",
                argument_count: 0,
                capabilities: &capabilities,
                checkpoint_event_id: None,
            })
            .await
            .unwrap();
        ids.push(run.id);
    }
    let listed: Vec<RunRecord> = app.get("/api/runs").await;
    assert_eq!(
        listed.iter().map(|r| r.id).collect::<Vec<_>>(),
        [ids[2], ids[1], ids[0]]
    );
    assert_eq!(listed[0].capabilities, capabilities);
    assert_eq!(listed[0].ended_at_ms, None);
    let older: Vec<RunRecord> = app
        .get(&format!("/api/runs?limit=1&before={}", ids[2]))
        .await;
    assert_eq!(older.len(), 1);
    assert_eq!(older[0].uid, "two");
    let one: RunRecord = app.get(&format!("/api/runs/{}", ids[0])).await;
    assert_eq!(one.uid, "one");

    let status = |path: &str| {
        let url = format!("{}{path}", app.url);
        let client = &app.client;
        async move { client.get(url).send().await.unwrap().status() }
    };
    assert_eq!(status("/api/runs/999").await, StatusCode::NOT_FOUND);
    assert_eq!(status("/api/runs?limit=0").await, StatusCode::BAD_REQUEST);
    assert_eq!(status("/api/runs?limit=501").await, StatusCode::BAD_REQUEST);
    assert_eq!(
        status("/api/runs?arguments=1").await,
        StatusCode::BAD_REQUEST
    );
    let anonymous = Client::new()
        .get(format!("{}/api/runs", app.url))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}
