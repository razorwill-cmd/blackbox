//! `.blackbox/config.toml` as `blackbox start` and `blackbox config` see it.
use std::{fs, path::Path, process::Stdio, time::Duration};

use tempfile::tempdir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Command,
    time::timeout,
};

fn write_config(root: &Path, text: &str) {
    fs::create_dir_all(root.join(".blackbox")).unwrap();
    fs::write(root.join(".blackbox/config.toml"), text).unwrap();
}

fn blackbox(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_blackbox"));
    command.current_dir(root).kill_on_drop(true);
    command
}

async fn get(port: u16, path: &str, token: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn config_command_prints_the_merged_settings() {
    let project = tempdir().unwrap();
    let root = project.path();
    let defaults = blackbox(root).arg("config").output().await.unwrap();
    assert!(defaults.status.success());
    let text = String::from_utf8(defaults.stdout).unwrap();
    assert!(text.contains("port = 8787"), "{text}");
    assert!(text.contains("redact = true"), "{text}");
    assert!(
        text.contains("anthropic = \"https://api.anthropic.com\""),
        "{text}"
    );

    write_config(
        root,
        "redact = false\n[upstreams]\nllama = \"http://127.0.0.1:9\"\n",
    );
    let custom = blackbox(root).arg("config").output().await.unwrap();
    let text = String::from_utf8(custom.stdout).unwrap();
    assert!(text.contains("redact = false"), "{text}");
    assert!(text.contains("llama = \"http://127.0.0.1:9\""), "{text}");
}

#[tokio::test]
async fn start_refuses_an_invalid_config_before_listening() {
    let project = tempdir().unwrap();
    let root = project.path();
    write_config(root, "port = 8787\nmemroy_budget_mib = 256\n");
    let output = timeout(
        Duration::from_secs(20),
        blackbox(root).arg("start").output(),
    )
    .await
    .expect("start should fail fast")
    .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("config.toml"), "{error}");
    assert!(error.contains("memroy_budget_mib"), "{error}");
    // Nothing was recorded: start stopped before opening the history.
    assert!(!root.join(".blackbox/history.sqlite3").exists());
}

#[tokio::test]
async fn start_uses_the_config_file_and_flags_override_it() {
    let project = tempdir().unwrap();
    let root = project.path();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    write_config(root, &format!("port = {port}\nmemory_budget_mib = 256\n"));
    let mut child = blackbox(root)
        .args(["start", "--memory-budget", "384"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let link = timeout(Duration::from_secs(20), lines.next_line())
        .await
        .expect("start printed no dashboard link")
        .unwrap()
        .unwrap();
    // The port came from the file.
    assert!(
        link.starts_with(&format!("Dashboard: http://127.0.0.1:{port}/auth?token=")),
        "{link}"
    );
    let token = link.rsplit('=').next().unwrap();
    let response = get(port, "/api/recorder", token).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    // The flag beat the file's 256 MiB.
    assert!(
        response.contains(&format!("\"budget_bytes\":{}", 384u64 << 20)),
        "{response}"
    );
    child.kill().await.unwrap();
}

/// One raw HTTP/1.1 request; returns the whole response.
async fn send(port: u16, method: &str, path: &str, headers: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn the_dashboard_reads_and_saves_checked_settings_for_the_next_start() {
    let project = tempdir().unwrap();
    let root = project.path();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    write_config(root, &format!("port = {port}\nmemory_budget_mib = 256\n"));
    let mut child = blackbox(root)
        .args(["start", "--memory-budget", "384"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let link = timeout(Duration::from_secs(20), lines.next_line())
        .await
        .expect("start printed no dashboard link")
        .unwrap()
        .unwrap();
    let token = link.rsplit('=').next().unwrap().to_owned();
    let auth = format!("Authorization: Bearer {token}\r\n");
    let body = |response: &str| -> serde_json::Value {
        serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap()
    };

    let response = send(port, "GET", "/api/config", &auth, "").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let config = body(&response);
    assert_eq!(config["path"], ".blackbox/config.toml");
    assert_eq!(config["file"]["memory_budget_mib"], 256);
    assert_eq!(config["running"]["memory_budget_mib"], 384);
    assert_eq!(config["flags"], serde_json::json!(["memory_budget_mib"]));
    assert_eq!(config["defaults"]["port"], 8787);
    let first = config["revision"].as_str().unwrap().to_owned();
    assert_eq!(first.len(), 64, "{first}");

    // A save must name the revision it read.
    let saved = format!(r#"{{"port":{port},"memory_budget_mib":200,"redact":false}}"#);
    let response = send(port, "PUT", "/api/config", &auth, &saved).await;
    assert!(response.starts_with("HTTP/1.1 428"), "{response}");
    let stale = format!("{auth}If-Match: \"{}\"\r\n", "0".repeat(64));
    let response = send(port, "PUT", "/api/config", &stale, &saved).await;
    assert!(response.starts_with("HTTP/1.1 412"), "{response}");

    // Two saves based on the same read: exactly one wins, the other is refused.
    let current = format!("{auth}If-Match: \"{first}\"\r\n");
    let other = format!(r#"{{"port":{port},"memory_budget_mib":300}}"#);
    let (a, b) = tokio::join!(
        send(port, "PUT", "/api/config", &current, &saved),
        send(port, "PUT", "/api/config", &current, &other)
    );
    let won = [&a, &b]
        .iter()
        .filter(|r| r.starts_with("HTTP/1.1 200"))
        .count();
    let lost = [&a, &b]
        .iter()
        .filter(|r| r.starts_with("HTTP/1.1 412"))
        .count();
    assert_eq!((won, lost), (1, 1), "{a}\n{b}");
    // Save the masking change on top of whichever won.
    let response = send(port, "GET", "/api/config", &auth, "").await;
    let revision = body(&response)["revision"].as_str().unwrap().to_owned();
    assert_ne!(revision, first);
    let current = format!("{auth}If-Match: {revision}\r\n");
    let response = send(port, "PUT", "/api/config", &current, &saved).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let config = body(&response);
    let current = format!(
        "{auth}If-Match: {}\r\n",
        config["revision"].as_str().unwrap()
    );
    // Saved for the next start: masking off, but the flag still wins the budget.
    assert_eq!(config["running"]["redact"], true);
    assert_eq!(config["next"]["redact"], false);
    assert_eq!(config["next"]["memory_budget_mib"], 384);
    let text = fs::read_to_string(root.join(".blackbox/config.toml")).unwrap();
    assert!(
        text.contains("memory_budget_mib = 200") && text.contains("redact = false"),
        "{text}"
    );

    // Anything start would refuse is refused, and the file is left alone.
    for bad in [
        r#"{"memory_budget_mib":64}"#,
        r#"{"port":0}"#,
        r#"{"upstreams":{"openai":"ftp://example.com"}}"#,
        r#"{"upstreams":{"llama":"http://127.0.0.1:8080/?x=1"}}"#,
    ] {
        let response = send(port, "PUT", "/api/config", &current, bad).await;
        assert!(response.starts_with("HTTP/1.1 400"), "{bad}: {response}");
    }
    let response = send(port, "PUT", "/api/config", &current, r#"{"prot":1}"#).await;
    assert!(response.starts_with("HTTP/1.1 422"), "{response}");
    assert_eq!(
        fs::read_to_string(root.join(".blackbox/config.toml")).unwrap(),
        text
    );

    let response = send(port, "PUT", "/api/config", "", &saved).await;
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    let foreign = format!("{current}Origin: http://evil.example\r\n");
    let response = send(port, "PUT", "/api/config", &foreign, &saved).await;
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");

    let leftovers: Vec<_> = fs::read_dir(root.join(".blackbox"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // The recorder names its project and executable, for setup commands.
    let response = send(port, "GET", "/api/recorder", &auth, "").await;
    let status = body(&response);
    assert_eq!(
        fs::canonicalize(status["executable"].as_str().unwrap()).unwrap(),
        fs::canonicalize(env!("CARGO_BIN_EXE_blackbox")).unwrap()
    );
    let project_path = status["project"].as_str().unwrap().to_owned();
    assert_eq!(
        fs::canonicalize(project_path).unwrap(),
        fs::canonicalize(root).unwrap()
    );
    child.kill().await.unwrap();
}
