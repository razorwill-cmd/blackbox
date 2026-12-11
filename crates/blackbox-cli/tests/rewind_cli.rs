use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use blackbox_store::Store;
use tempfile::tempdir;

fn blackbox(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_blackbox"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    for name in ["src/lib.rs", "data.bin", "keep.txt", "new.txt"] {
        if let Ok(bytes) = fs::read(root.join(name)) {
            files.push((name.to_owned(), bytes));
        }
    }
    files
}

#[tokio::test]
async fn cli_rewind_saves_unrecorded_edits_that_restore_brings_back() {
    let project = tempdir().unwrap();
    let root = project.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u8 { 42 }\n").unwrap();
    fs::write(root.join("data.bin"), [0, 159, 255, 10]).unwrap();
    fs::write(root.join("keep.txt"), "checkpointed\n").unwrap();

    let store = Store::open(root).await.unwrap();
    let (session, branch) = store.create_session("cli rewind").await.unwrap();
    let (_, event) = store
        .checkpoint(session.id, branch.id, "checkpoint")
        .await
        .unwrap();
    let checkpoint = tree(root);

    // Edits made after the checkpoint and never recorded.
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u8 { 7 }\n").unwrap();
    fs::write(root.join("data.bin"), [1, 2, 3]).unwrap();
    fs::remove_file(root.join("keep.txt")).unwrap();
    fs::write(root.join("new.txt"), "created after\n").unwrap();
    let unrecorded = tree(root);

    // Run from the project directory to exercise the default `--project .`.
    let output = blackbox(
        root,
        &["rewind", &session.id.to_string(), &event.id.to_string()],
    );
    let (restored, safety_id) = restored_and_safety(output);
    assert!(restored.contains(event.snapshot_id.as_deref().unwrap()));
    assert_eq!(tree(root), checkpoint);

    // The safety capture is committed before the rewind changes any file.
    let safety = store.recent_captures(1).await.unwrap().pop().unwrap();
    assert_eq!(safety.label, "pre_rewind_safety");
    assert_eq!(safety.snapshot_id, safety_id);

    // `restore` brings the unrecorded edits back from the CLI alone...
    let (restored, undo_id) = restored_and_safety(blackbox(root, &["restore", &safety_id]));
    assert!(restored.contains(&safety_id));
    assert_eq!(tree(root), unrecorded);

    // ...and saves the rewound state too, so the undo can be undone by its dashboard-length prefix.
    restored_and_safety(blackbox(root, &["restore", &undo_id[..12]]));
    assert_eq!(tree(root), checkpoint);
}

/// Assert success and return the first output line and the printed safety hash.
fn restored_and_safety(output: Output) -> (String, String) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut lines = stdout.lines();
    let restored = lines.next().unwrap().to_owned();
    let safety = lines
        .next()
        .and_then(|line| line.strip_prefix("pre_rewind_safety "))
        .unwrap_or_else(|| panic!("no safety snapshot line in {stdout:?}"));
    assert_eq!(safety.len(), 64, "{stdout}");
    (restored, safety.to_owned())
}

#[tokio::test]
async fn cli_rewind_and_restore_failures_leave_files_and_history_untouched() {
    let project = tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("keep.txt"), "checkpointed\n").unwrap();
    let store = Store::open(root).await.unwrap();
    let (session, branch) = store.create_session("cli rewind").await.unwrap();
    store
        .checkpoint(session.id, branch.id, "checkpoint")
        .await
        .unwrap();
    fs::write(root.join("keep.txt"), "unrecorded\n").unwrap();
    let captures = store.snapshot_history().await.unwrap().len();

    let elsewhere = tempdir().unwrap();
    let project_arg = root.to_str().unwrap();
    let missing = blackbox(
        elsewhere.path(),
        &[
            "rewind",
            &session.id.to_string(),
            "9999",
            "--project",
            project_arg,
        ],
    );
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("event 9999"));
    assert!(missing.stdout.is_empty());
    assert_eq!(fs::read(root.join("keep.txt")).unwrap(), b"unrecorded\n");
    assert_eq!(store.snapshot_history().await.unwrap().len(), captures);

    let unknown = "0".repeat(64);
    let missing = blackbox(
        elsewhere.path(),
        &["restore", &unknown, "--project", project_arg],
    );
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains(&format!("no snapshot {unknown}")));
    assert!(missing.stdout.is_empty());
    assert_eq!(fs::read(root.join("keep.txt")).unwrap(), b"unrecorded\n");
    assert_eq!(store.snapshot_history().await.unwrap().len(), captures);

    // A directory without a recording is reported, not initialized.
    for args in [&["rewind", "1", "1"][..], &["restore", &unknown]] {
        let empty = blackbox(elsewhere.path(), args);
        assert!(!empty.status.success());
        assert!(!elsewhere.path().join(".blackbox").exists());
    }
}

#[tokio::test]
async fn cli_gc_previews_then_prunes_without_breaking_rewind() {
    let project = tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("keep.txt"), "checkpointed\n").unwrap();
    let store = Store::open(root).await.unwrap();
    let (session, branch) = store.create_session("cli gc").await.unwrap();
    let (_, event) = store
        .checkpoint(session.id, branch.id, "checkpoint")
        .await
        .unwrap();
    fs::write(root.join("keep.txt"), "loose capture\n").unwrap();
    store.snapshot_workspace().await.unwrap();

    let gc = |args: &[&str]| {
        let output = blackbox(root, &[&["gc"], args].concat());
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(
        gc(&[]),
        "Removed 0 captures, 0 snapshots, and 0 stored objects (0 bytes).\n"
    );
    let preview = gc(&["--prune-older-than", "0", "--dry-run"]);
    assert!(
        preview.starts_with("Would remove 1 captures, 1 snapshots, and 1 stored objects"),
        "{preview}"
    );
    assert_eq!(store.snapshot_history().await.unwrap().len(), 2);
    assert!(gc(&["--prune-older-than", "0"]).starts_with("Removed 1 captures"));
    assert_eq!(store.snapshot_history().await.unwrap().len(), 1);

    let rewind = blackbox(
        root,
        &["rewind", &session.id.to_string(), &event.id.to_string()],
    );
    assert!(
        rewind.status.success(),
        "{}",
        String::from_utf8_lossy(&rewind.stderr)
    );
    assert_eq!(fs::read(root.join("keep.txt")).unwrap(), b"checkpointed\n");
}
