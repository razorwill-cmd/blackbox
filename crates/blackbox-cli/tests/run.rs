//! `blackbox run` with deterministic fake agents: small shell scripts that
//! report what they received. No real agent or provider account is needed.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use blackbox_core::{CapabilityState, EventKind, RecorderMode, RunOutcome, RunRecord};
use tempfile::tempdir;

fn blackbox(project: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_blackbox"));
    command
        .current_dir(project)
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("CLAUDE_CODE_USE_BEDROCK")
        .env_remove("CLAUDE_CODE_USE_VERTEX")
        .env_remove("CLAUDE_CODE_USE_FOUNDRY");
    command
}

fn script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn runs(project: &Path) -> Vec<RunRecord> {
    let output = blackbox(project).args(["runs", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn arguments_reach_the_agent_unchanged_and_its_exit_code_is_returned() {
    let project = tempdir().unwrap();
    let tools = tempdir().unwrap();
    fs::write(project.path().join("a.txt"), "before").unwrap();
    let agent = script(
        tools.path(),
        "agent",
        r#"for arg in "$@"; do printf '[%s]\n' "$arg"; done
pwd
printf 'base=%s\n' "${ANTHROPIC_BASE_URL-unset}"
exit 7"#,
    );
    let output = blackbox(project.path())
        .arg("run")
        .arg("--")
        .arg(&agent)
        .args(["two words", "", "$HOME", "--flag=a;b", "*"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7), "{}", stderr(&output));
    let project_dir = fs::canonicalize(project.path()).unwrap();
    // Stdout is the agent's alone; the report goes to stderr.
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!(
            "[two words]\n[]\n[$HOME]\n[--flag=a;b]\n[*]\n{}\nbase=unset\n",
            project_dir.display()
        )
    );
    let report = stderr(&output);
    assert!(report.contains("with the generic adapter"), "{report}");
    assert!(report.contains("not configured"), "{report}");

    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(run.uid.len(), 32);
    assert_eq!(run.recorder, RecorderMode::Owned);
    assert_eq!(run.adapter, "generic");
    assert_eq!(run.program, "agent");
    assert_eq!(run.argument_count, 5);
    assert_eq!(run.outcome, Some(RunOutcome::Exited));
    assert_eq!(run.exit_code, Some(7));
    assert!(run.pid.is_some() && run.ended_at_ms.is_some());
    assert_eq!(
        run.capabilities.provider_traffic.state,
        CapabilityState::NotConfigured
    );
    assert_eq!(
        run.capabilities.recovery_checkpoints.state,
        CapabilityState::Manual
    );
    // Arguments are counted, never stored.
    let stored = serde_json::to_string(&run).unwrap();
    assert!(!stored.contains("two words") && !stored.contains("--flag"));
    assert!(run.checkpoint_event_id.is_some());
}

#[test]
fn a_program_that_cannot_start_exits_127_and_is_recorded() {
    let project = tempdir().unwrap();
    let output = blackbox(project.path())
        .args(["run", "--", "no-such-agent-program-xyz", "--secret=1"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(127));
    assert!(stderr(&output).contains("could not start no-such-agent-program-xyz"));
    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::FailedToStart));
    assert_eq!(run.pid, None);

    let usage = blackbox(project.path()).args(["run"]).output().unwrap();
    assert!(!usage.status.success());
}

#[test]
fn an_agent_ended_by_a_signal_is_reported_as_shells_do() {
    let project = tempdir().unwrap();
    let output = blackbox(project.path())
        .args(["run", "--", "sh", "-c", "kill -KILL $$"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(128 + 9));
    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(run.outcome, Some(RunOutcome::Signaled));
    assert_eq!(run.signal, Some(9));
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn ctrl_c_is_left_to_the_terminal_and_stop_requests_reach_the_agent() {
    let project = tempdir().unwrap();
    let tools = tempdir().unwrap();
    let marks = tools.path();
    let agent = script(
        tools.path(),
        "agent",
        &format!(
            r#"trap 'echo int >> "{m}/int"' INT
trap 'echo term > "{m}/term"; exit 3' TERM
echo ready > "{m}/ready"
while :; do sleep 0.05; done"#,
            m = marks.display()
        ),
    );
    let mut child = blackbox(project.path())
        .arg("run")
        .arg("--")
        .arg(&agent)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&marks.join("ready"));
    let pid = child.id() as libc::pid_t;
    // A Ctrl+C sent to Blackbox alone: it neither stops nor passes it on.
    unsafe { libc::kill(pid, libc::SIGINT) };
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        child.try_wait().unwrap().is_none(),
        "Ctrl+C stopped Blackbox"
    );
    assert!(!marks.join("int").exists(), "Ctrl+C was passed on twice");
    // A stop request is passed on, and the agent's status comes back.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(3));
    assert_eq!(fs::read_to_string(marks.join("term")).unwrap(), "term\n");
    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(run.exit_code, Some(3));
}

/// A provider that answers every Messages request, and counts them.
async fn fake_anthropic() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use axum::{Json, Router, routing::post};
    use std::sync::{Arc, atomic::AtomicUsize};
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let app = Router::new().route(
        "/v1/messages",
        post(move || {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async {
                Json(serde_json::json!({
                    "id": "msg_1", "type": "message", "role": "assistant",
                    "model": "claude-opus-5-5",
                    "content": [{"type": "text", "text": "hi"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 3, "output_tokens": 1}
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, count)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_claude_adapter_records_its_traffic_in_the_run_session() {
    let project = tempdir().unwrap();
    let tools = tempdir().unwrap();
    let (upstream, count) = fake_anthropic().await;
    fs::create_dir_all(project.path().join(".blackbox")).unwrap();
    fs::write(
        project.path().join(".blackbox/config.toml"),
        format!("[upstreams]\nanthropic = \"{upstream}\"\n"),
    )
    .unwrap();
    let claude = script(
        tools.path(),
        "claude",
        r#"curl -sf -H 'content-type: application/json' -H 'x-api-key: sk-ant-api03-not-a-real-key' \
  -d '{"model":"claude-opus-5-5","max_tokens":5,"messages":[{"role":"user","content":"hi"}]}' \
  "$ANTHROPIC_BASE_URL/v1/messages" > /dev/null"#,
    );
    let mut command = blackbox(project.path());
    command.arg("run").arg("--").arg(&claude);
    let output = tokio::task::spawn_blocking(move || command.output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(stderr(&output).contains("with the claude adapter"));

    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(run.adapter, "claude");
    assert_eq!(
        run.capabilities.provider_traffic.state,
        CapabilityState::Configured
    );
    assert_eq!(
        run.capabilities.recovery_checkpoints.state,
        CapabilityState::Automatic
    );
    let store = blackbox_store::Store::open_existing(project.path())
        .await
        .unwrap();
    let events = store.events(run.session_id.unwrap()).await.unwrap();
    let kinds: Vec<_> = events
        .iter()
        .map(|event| match &event.kind {
            EventKind::Request { provider, .. } => format!("request {provider}"),
            EventKind::Response { .. } => "response".into(),
            EventKind::Activity { .. } => "activity".into(),
            EventKind::Snapshot => "snapshot".into(),
        })
        .collect();
    assert_eq!(kinds, ["snapshot", "request anthropic", "response"]);
    assert_eq!(Some(events[0].id), run.checkpoint_event_id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preset_provider_is_left_alone() {
    let project = tempdir().unwrap();
    let tools = tempdir().unwrap();
    let claude = script(
        tools.path(),
        "claude",
        r#"printf '%s' "$ANTHROPIC_BASE_URL""#,
    );
    let output = blackbox(project.path())
        .env("ANTHROPIC_BASE_URL", "https://gateway.invalid")
        .arg("run")
        .arg("--")
        .arg(&claude)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "https://gateway.invalid"
    );
    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(
        run.capabilities.provider_traffic.state,
        CapabilityState::NotConfigured
    );
    assert!(
        run.capabilities
            .provider_traffic
            .detail
            .contains("ANTHROPIC_BASE_URL is already set")
    );
}

#[test]
fn attaching_uses_only_a_recorder_of_the_same_project() {
    let project = tempdir().unwrap();
    let other = tempdir().unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let mut start = blackbox(project.path())
        .args(["start", "--port", &port.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(start.stdout.as_mut().unwrap()),
        &mut line,
    )
    .unwrap();
    assert!(line.starts_with("Dashboard:"), "{line}");

    let attached = blackbox(project.path())
        .args(["run", "--attach", &port.to_string(), "--", "true"])
        .output()
        .unwrap();
    assert!(attached.status.success(), "{}", stderr(&attached));
    assert!(stderr(&attached).contains("(already running)"));
    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(run.recorder, RecorderMode::Attached);
    // `start` recorded into the project's first session.
    assert_eq!(run.session_id, Some(1));

    // Another project's token is refused, so nothing runs.
    let marker = other.path().join("ran");
    let refused = blackbox(other.path())
        .args(["run", "--attach", &port.to_string(), "--", "touch"])
        .arg(&marker)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("records another project"),
        "{}",
        stderr(&refused)
    );
    assert!(!marker.exists());

    start.kill().unwrap();
    start.wait().unwrap();
    let closed = blackbox(project.path())
        .args(["run", "--attach", &port.to_string(), "--", "true"])
        .output()
        .unwrap();
    assert!(!closed.status.success());
    assert!(stderr(&closed).contains("no Blackbox recorder answered"));
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_adapter_routes_api_key_traffic_and_captures_tool_checkpoint() {
    use axum::{Json, Router, routing::post};
    let project = tempdir().unwrap();
    let tools = tempdir().unwrap();
    let config_home = tempdir().unwrap();
    let app = Router::new().route(
        "/v1/responses",
        post(|| async {
            Json(serde_json::json!({
                "model": "example",
                "usage": {"input_tokens": 5, "output_tokens": 2}
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    fs::create_dir_all(project.path().join(".blackbox")).unwrap();
    fs::write(
        project.path().join(".blackbox/config.toml"),
        format!("[upstreams]\nopenai = \"http://{addr}\"\n"),
    )
    .unwrap();
    let codex = script(
        tools.path(),
        "codex",
        r#"
if [ "$1" = login ]; then echo "Logged in using an API key" >&2; exit 0; fi
[ "$1" = -c ] || exit 10
base=${2#openai_base_url=}
base=${base#\"}
base=${base%\"}
[ "$3" = exec ] || exit 11
curl -sf -H 'content-type: application/json' -d '{"tools":[{"type":"function","name":"edit"}]}' "$base/responses" >/dev/null
"#,
    );
    let mut command = blackbox(project.path());
    command
        .env("CODEX_HOME", config_home.path())
        .env_remove("OPENAI_BASE_URL")
        .env_remove("CODEX_OPENAI_BASE_URL")
        .args(["run", "--"])
        .arg(codex)
        .arg("exec");
    let output = tokio::task::spawn_blocking(move || command.output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(run.adapter, "codex");
    assert_eq!(
        run.capabilities.provider_traffic.state,
        CapabilityState::Configured
    );
    let store = blackbox_store::Store::open_existing(project.path())
        .await
        .unwrap();
    let events = store.events(run.session_id.unwrap()).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::Snapshot))
            .count(),
        2
    );
    assert!(events.iter().any(
        |event| matches!(&event.kind, EventKind::Response { usage: Some(usage), .. }
        if usage.input_tokens == 5 && usage.output_tokens == 2)
    ));
}

#[test]
fn codex_adapter_rejects_provider_overrides_before_launch() {
    let project = tempdir().unwrap();
    let tools = tempdir().unwrap();
    let config_home = tempdir().unwrap();
    let codex = script(tools.path(), "codex", "exit 99");
    let output = blackbox(project.path())
        .env("CODEX_HOME", config_home.path())
        .env_remove("OPENAI_BASE_URL")
        .env_remove("CODEX_OPENAI_BASE_URL")
        .args(["run", "--"])
        .arg(&codex)
        .args(["exec", "-c", "model_provider=\"other\"", "hello"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("Codex provider overrides"));
    assert!(runs(project.path()).is_empty());
}

#[test]
fn codex_adapter_preserves_user_provider_configuration() {
    let project = tempdir().unwrap();
    let tools = tempdir().unwrap();
    let config_home = tempdir().unwrap();
    fs::write(
        config_home.path().join("config.toml"),
        "model_provider = \"custom\"\n",
    )
    .unwrap();
    let codex = script(tools.path(), "codex", "exit 99");
    let output = blackbox(project.path())
        .env("CODEX_HOME", config_home.path())
        .env_remove("OPENAI_BASE_URL")
        .env_remove("CODEX_OPENAI_BASE_URL")
        .args(["run", "--"])
        .arg(&codex)
        .args(["exec", "hello"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("Codex model_provider is configured"));
    assert!(runs(project.path()).is_empty());
}

#[test]
fn gemini_adapter_selects_the_project_auth_mode() {
    for (mode, name, suffix) in [
        (
            "oauth-personal",
            "CODE_ASSIST_ENDPOINT",
            "/gemini-code-assist",
        ),
        ("gemini-api-key", "GOOGLE_GEMINI_BASE_URL", "/gemini"),
    ] {
        let project = tempdir().unwrap();
        let tools = tempdir().unwrap();
        fs::create_dir_all(project.path().join(".gemini")).unwrap();
        fs::write(
            project.path().join(".gemini/settings.json"),
            format!(r#"{{"security":{{"auth":{{"selectedType":"{mode}"}}}}}}"#),
        )
        .unwrap();
        let gemini = script(
            tools.path(),
            "gemini",
            r#"printf '%s\n' "${GOOGLE_GEMINI_BASE_URL-}" "${CODE_ASSIST_ENDPOINT-}""#,
        );
        let output = blackbox(project.path())
            .env_remove("GOOGLE_GEMINI_BASE_URL")
            .env_remove("CODE_ASSIST_ENDPOINT")
            .env_remove("GOOGLE_VERTEX_BASE_URL")
            .env_remove("GOOGLE_GENAI_USE_VERTEXAI")
            .env_remove("GOOGLE_GENAI_USE_GCA")
            .env("GEMINI_API_KEY", "test-key")
            .args(["run", "--"])
            .arg(gemini)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        assert!(String::from_utf8_lossy(&output.stdout).contains(suffix));
        assert!(stderr(&output).contains(name));
        let [run] = runs(project.path()).try_into().unwrap();
        assert_eq!(run.adapter, "gemini");
        assert_eq!(
            run.capabilities.provider_traffic.state,
            CapabilityState::Configured
        );
    }
}

#[test]
fn gemini_gateway_receives_google_api_key_without_recording_it() {
    let project = tempdir().unwrap();
    let tools = tempdir().unwrap();
    fs::create_dir_all(project.path().join(".gemini")).unwrap();
    fs::write(
        project.path().join(".gemini/settings.json"),
        r#"{"security":{"auth":{"selectedType":"gemini-api-key"}}}"#,
    )
    .unwrap();
    let gemini = script(
        tools.path(),
        "gemini",
        r#"test "$GEMINI_API_KEY" = "test-private-api-key""#,
    );
    let output = blackbox(project.path())
        .env_remove("GOOGLE_GEMINI_BASE_URL")
        .env_remove("CODE_ASSIST_ENDPOINT")
        .env_remove("GOOGLE_VERTEX_BASE_URL")
        .env_remove("GOOGLE_GENAI_USE_VERTEXAI")
        .env_remove("GOOGLE_GENAI_USE_GCA")
        .env_remove("GEMINI_API_KEY")
        .env("GOOGLE_API_KEY", "test-private-api-key")
        .args(["run", "--"])
        .arg(gemini)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!stderr(&output).contains("test-private-api-key"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("test-private-api-key"));
    assert!(
        !serde_json::to_string(&runs(project.path()))
            .unwrap()
            .contains("test-private-api-key")
    );
}

#[test]
fn run_points_to_the_projects_open_dashboard_and_keeps_its_own_session() {
    let project = tempdir().unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    fs::create_dir_all(project.path().join(".blackbox")).unwrap();
    fs::write(
        project.path().join(".blackbox/config.toml"),
        format!("port = {port}\n"),
    )
    .unwrap();
    let mut start = blackbox(project.path())
        .arg("start")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(start.stdout.as_mut().unwrap()),
        &mut line,
    )
    .unwrap();
    assert!(line.contains(&format!("127.0.0.1:{port}")), "{line}");
    let output = blackbox(project.path())
        .args(["run", "--", "true"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains(&format!("127.0.0.1:{port}/auth?token=")));
    let [run] = runs(project.path()).try_into().unwrap();
    assert_eq!(run.recorder, RecorderMode::Owned);
    assert_eq!(run.session_id, Some(2));
    start.kill().unwrap();
    start.wait().unwrap();
}
