//! Studio in a real headless browser: the embedded dashboard loads, signs in
//! through the printed link, calls the authenticated API and renders each
//! page. Uses Chrome or Chromium from `BLACKBOX_BROWSER` or `PATH`.
//! Without one the test is skipped, unless `BLACKBOX_REQUIRE_BROWSER` is set,
//! as it is in CI.
use std::{path::PathBuf, process::Stdio, time::Duration};

use tempfile::tempdir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

fn browser() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("BLACKBOX_BROWSER") {
        return Some(PathBuf::from(path));
    }
    let path = std::env::var_os("PATH")?;
    [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
    ]
    .iter()
    .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
    .find(|candidate| candidate.is_file())
}

/// The page's DOM after its scripts have run and its requests have settled.
async fn render(browser: &PathBuf, profile: &std::path::Path, url: &str) -> String {
    let output = timeout(
        Duration::from_secs(60),
        Command::new(browser)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--virtual-time-budget=8000",
                "--dump-dom",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(url)
            .kill_on_drop(true)
            .stderr(Stdio::null())
            .output(),
    )
    .await
    .expect("the browser did not finish")
    .expect("the browser did not start");
    assert!(
        output.status.success(),
        "browser exited with {}",
        output.status
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
async fn studio_signs_in_and_renders_its_pages_in_a_real_browser() {
    let Some(browser) = browser() else {
        assert!(
            std::env::var_os("BLACKBOX_REQUIRE_BROWSER").is_none(),
            "BLACKBOX_REQUIRE_BROWSER is set but no Chrome or Chromium was found"
        );
        eprintln!("skipped: no Chrome or Chromium found; set BLACKBOX_BROWSER");
        return;
    };
    let project = tempdir().unwrap();
    let profile = tempdir().unwrap();
    std::fs::write(project.path().join("a.txt"), "hello").unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let mut child = Command::new(env!("CARGO_BIN_EXE_blackbox"))
        .current_dir(project.path())
        .args(["start", "--project", ".", "--port", &port.to_string()])
        .kill_on_drop(true)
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
    let link = link.trim_start_matches("Dashboard: ").to_owned();
    assert!(link.contains("/auth?token="), "{link}");

    // Each page is opened through the sign-in link; the redirect keeps the
    // page address, so this also checks that sign-in lands on the right page.
    let pages: [(&str, &[&str]); 4] = [
        ("overview", &["Welcome to Blackbox Studio", "Total events"]),
        // "Running with" appears only once the authenticated settings call answered.
        (
            "settings",
            &["Accent", "Storage quota (MiB)", "Running with"],
        ),
        (
            "integrations",
            &["claude mcp add", "/openai/v1", "/llama/v1"],
        ),
        ("checkpoints", &["Safety snapshots", "No restores yet"]),
    ];
    for (page, expected) in pages {
        let dom = render(&browser, profile.path(), &format!("{link}#/{page}")).await;
        for text in expected {
            assert!(dom.contains(text), "#/{page} is missing {text:?}:\n{dom}");
        }
        assert!(
            !dom.contains("not signed in"),
            "#/{page} rendered signed out:\n{dom}"
        );
    }
}
