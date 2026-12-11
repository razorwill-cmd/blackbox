use std::{collections::BTreeSet, fs};

use blackbox_core::{EventKind, SnapshotEntry, SnapshotManifest, TokenUsage};
use serde_json::json;
use tempfile::tempdir;

use crate::{Result, Store, restore_workspace, snapshot_workspace};

#[tokio::test]
async fn sessions_events_and_snapshot_links_survive_reopen() -> Result<()> {
    let project = tempdir()?;
    let db = Store::open(project.path()).await?;
    let (session, main) = db.create_session("first recording").await?;
    assert_eq!(main.name, "main");
    assert_eq!(main.session_id, session.id);
    assert_eq!(main.fork_event_id, None);
    let (other, _) = db.create_session("another recording").await?;

    let request = EventKind::Request {
        provider: "openai".into(),
        body: json!({"messages":[{"role":"user","content":"hi"}]}),
    };
    let first = db
        .log_event(session.id, main.id, request.clone(), None)
        .await?;
    assert_eq!(first.kind, request);
    assert!(first.created_at_ms >= session.created_at_ms);
    let response = EventKind::Response {
        request_id: first.id,
        status: 200,
        body: json!({"text":"hello"}),
        usage: Some(TokenUsage {
            input_tokens: 4,
            output_tokens: 1,
            cost_usd_micros: Some(5),
            ..Default::default()
        }),
    };
    fs::write(project.path().join("recorded"), [0, 128, 255])?;
    let manifest = snapshot_workspace(project.path()).await?;
    let id = db.save_snapshot(&manifest).await?;
    assert_eq!(db.save_snapshot(&manifest).await?, id);
    let last = db
        .log_event(session.id, main.id, response.clone(), Some(&id))
        .await?;
    assert_eq!(last.kind, response);
    assert_eq!(last.snapshot_id.as_deref(), Some(id.as_str()));
    assert!(last.id > first.id);

    assert!(
        db.log_event(other.id, main.id, EventKind::Snapshot, Some(&id))
            .await
            .is_err()
    );
    assert!(
        db.log_event(session.id, main.id, EventKind::Snapshot, Some("missing"))
            .await
            .is_err()
    );
    drop(db);
    let reopened = Store::open(project.path()).await?;
    assert_eq!(reopened.sessions().await?, [session.clone(), other.clone()]);
    assert_eq!(reopened.branches(session.id).await?, [main]);
    assert_eq!(reopened.events(session.id).await?, [first, last]);
    assert!(reopened.events(other.id).await?.is_empty());
    assert_eq!(reopened.load_snapshot(&id).await?, manifest);
    Ok(())
}

#[tokio::test]
async fn restores_exact_tree_and_bytes_preserving_ignored_state() -> Result<()> {
    let project = tempdir()?;
    let root = project.path();
    let binary: Vec<u8> = (0..=255).cycle().take(100_003).collect();
    fs::create_dir_all(root.join("src/empty"))?;
    fs::create_dir(root.join(".git"))?;
    fs::write(root.join(".git/config"), b"git metadata")?;
    fs::write(root.join(".gitignore"), b"*.cache\n")?;
    fs::write(root.join("src/scratch.cache"), b"ignored")?;
    fs::write(root.join("src/data"), &binary)?;
    fs::write(root.join("copy"), &binary)?;
    fs::write(root.join(".hidden"), b"")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join("src/data"), fs::Permissions::from_mode(0o751))?;
    }

    let manifest = snapshot_workspace(root).await?;
    let keys = manifest
        .entries
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        keys,
        BTreeSet::from([
            ".gitignore",
            ".hidden",
            "copy",
            "src",
            "src/data",
            "src/empty"
        ])
    );
    let hash = blake3::hash(&binary).to_hex();
    let blob = fs::read(root.join(".blackbox/objects").join(hash.as_str()))?;
    assert_eq!(zstd::decode_all(blob.as_slice())?, binary);
    assert_eq!(fs::read_dir(root.join(".blackbox/objects"))?.count(), 3);
    assert_eq!(manifest, snapshot_workspace(root).await?);

    fs::write(root.join("src/data"), b"changed")?;
    fs::remove_file(root.join("copy"))?;
    fs::create_dir(root.join("copy"))?;
    fs::write(root.join("copy/new"), b"became a directory")?;
    fs::remove_dir(root.join("src/empty"))?;
    fs::write(root.join("src/empty"), b"became a file")?;
    fs::remove_file(root.join(".hidden"))?;
    fs::remove_file(root.join(".gitignore"))?;
    fs::write(root.join("src/scratch.cache"), b"keep latest cache")?;
    fs::create_dir_all(root.join("added/nested"))?;
    fs::write(root.join("added/nested/new"), b"new file")?;

    restore_workspace(root, &manifest, None).await?;
    assert_eq!(fs::read(root.join("src/data"))?, binary);
    assert_eq!(fs::read(root.join("copy"))?, binary);
    assert_eq!(fs::read(root.join(".hidden"))?, b"");
    assert!(root.join("src/empty").is_dir());
    assert!(!root.join("added").exists());
    assert_eq!(
        fs::read(root.join("src/scratch.cache"))?,
        b"keep latest cache"
    );
    assert_eq!(fs::read(root.join(".git/config"))?, b"git metadata");
    assert_eq!(snapshot_workspace(root).await?, manifest);
    restore_workspace(root, &manifest, None).await?;
    assert_eq!(snapshot_workspace(root).await?, manifest);
    Ok(())
}

#[tokio::test]
async fn damaged_or_missing_blob_leaves_live_files_intact() -> Result<()> {
    let project = tempdir()?;
    let root = project.path();
    fs::write(root.join("a"), b"older")?;
    fs::write(root.join("b"), b"bytes")?;
    let manifest = snapshot_workspace(root).await?;
    fs::write(root.join("a"), b"current")?;
    fs::write(root.join("b"), b"other")?;
    let blob = root
        .join(".blackbox/objects")
        .join(blake3::hash(b"bytes").to_hex().as_str());
    fs::write(&blob, zstd::encode_all(&b"wrong"[..], 3)?)?;
    assert!(restore_workspace(root, &manifest, None).await.is_err());
    assert_eq!(fs::read(root.join("a"))?, b"current");
    fs::remove_file(blob)?;
    assert!(restore_workspace(root, &manifest, None).await.is_err());
    assert_eq!(fs::read(root.join("a"))?, b"current");
    Ok(())
}

#[tokio::test]
async fn invalid_paths_objects_and_non_directory_parents_are_rejected() -> Result<()> {
    let project = tempdir()?;
    for path in [
        "",
        "../outside",
        "/absolute",
        "a//b",
        ".blackbox",
        "a/.git",
        "./x",
        "missing/parent",
    ] {
        let mut manifest = SnapshotManifest::default();
        manifest
            .entries
            .insert(path.into(), SnapshotEntry::Directory);
        assert!(
            restore_workspace(project.path(), &manifest, None)
                .await
                .is_err(),
            "{path}"
        );
    }
    let mut manifest = SnapshotManifest::default();
    manifest.entries.insert(
        "a".into(),
        SnapshotEntry::File {
            hash: "../outside".into(),
            size: 0,
            mode: None,
        },
    );
    assert!(
        restore_workspace(project.path(), &manifest, None)
            .await
            .is_err()
    );
    manifest.entries.insert(
        "a".into(),
        SnapshotEntry::Symlink {
            target: "..".into(),
        },
    );
    manifest
        .entries
        .insert("a/b".into(), SnapshotEntry::Directory);
    assert!(
        restore_workspace(project.path(), &manifest, None)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn directory_collision_rolls_back_without_losing_ignored_files() -> Result<()> {
    let project = tempdir()?;
    let root = project.path();
    fs::write(root.join(".gitignore"), b"*.cache\n")?;
    fs::write(root.join("a"), b"old")?;
    fs::write(root.join("z"), b"file")?;
    let manifest = snapshot_workspace(root).await?;
    fs::write(root.join("a"), b"latest")?;
    fs::remove_file(root.join("z"))?;
    fs::create_dir(root.join("z"))?;
    fs::write(root.join("z/work.cache"), b"keep")?;
    assert!(restore_workspace(root, &manifest, None).await.is_err());
    assert_eq!(fs::read(root.join("a"))?, b"latest");
    assert_eq!(fs::read(root.join("z/work.cache"))?, b"keep");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn restore_replaces_symlinks_without_following_them() -> Result<()> {
    use std::os::unix::fs::symlink;
    let project = tempdir()?;
    let root = project.path();
    let elsewhere = tempdir()?;
    fs::write(elsewhere.path().join("x"), b"outside")?;
    fs::create_dir(root.join("d"))?;
    fs::write(root.join("d/x"), b"inside")?;
    symlink("missing", root.join("dangling"))?;
    let manifest = snapshot_workspace(root).await?;
    fs::remove_dir_all(root.join("d"))?;
    symlink(elsewhere.path(), root.join("d"))?;
    fs::remove_file(root.join("dangling"))?;

    restore_workspace(root, &manifest, None).await?;
    assert_eq!(fs::read(root.join("d/x"))?, b"inside");
    assert_eq!(fs::read(elsewhere.path().join("x"))?, b"outside");
    assert_eq!(
        fs::read_link(root.join("dangling"))?,
        std::path::Path::new("missing")
    );
    Ok(())
}

#[tokio::test]
async fn rewind_preserves_work_ignored_by_newer_rules() -> Result<()> {
    let project = tempdir()?;
    let root = project.path();
    fs::write(root.join(".gitignore"), b"*.cache\n")?;
    let manifest = snapshot_workspace(root).await?;
    fs::write(root.join(".gitignore"), b"*.local\n")?;
    fs::write(root.join("untracked.local"), b"local work")?;
    restore_workspace(root, &manifest, None).await?;
    assert_eq!(fs::read(root.join(".gitignore"))?, b"*.cache\n");
    assert_eq!(fs::read(root.join("untracked.local"))?, b"local work");
    Ok(())
}

#[tokio::test]
async fn checkpoint_receipt_and_event_commit_together() -> Result<()> {
    let project = tempdir()?;
    let store = Store::open(project.path()).await?;
    let (session, branch) = store.create_session("capture").await?;
    let (_, unrelated_branch) = store.create_session("other").await?;
    fs::write(project.path().join("file"), b"contents")?;
    assert!(
        store
            .checkpoint(session.id, unrelated_branch.id, "invalid")
            .await
            .is_err()
    );
    assert!(store.snapshot_history().await?.is_empty());
    assert!(store.events(session.id).await?.is_empty());

    let (receipt, event) = store.checkpoint(session.id, branch.id, "baseline").await?;
    assert_eq!(event.snapshot_id.as_ref(), Some(&receipt.snapshot_id));
    assert_eq!(store.snapshot_history().await?, [receipt]);
    assert_eq!(store.events(session.id).await?, [event]);
    Ok(())
}

#[tokio::test]
async fn runs_keep_their_first_end_and_page_newest_first() -> Result<()> {
    use blackbox_core::{Capability, CapabilityState, RecorderMode, RunCapabilities, RunOutcome};
    let project = tempdir()?;
    let db = Store::open(project.path()).await?;
    let (session, branch) = db.create_session("Run").await?;
    let (_, checkpoint) = db.checkpoint(session.id, branch.id, "run_start").await?;
    let off = Capability {
        state: CapabilityState::Disabled,
        detail: "off".into(),
    };
    let capabilities = RunCapabilities {
        provider_traffic: Capability {
            state: CapabilityState::Configured,
            detail: "set".into(),
        },
        tool_lifecycle: off.clone(),
        terminal_output: off.clone(),
        workspace_observation: off.clone(),
        recovery_checkpoints: off,
    };
    let new = |uid| crate::NewRun {
        uid,
        session_id: session.id,
        recorder: RecorderMode::Owned,
        adapter: "generic",
        program: "agent",
        argument_count: 2,
        capabilities: &capabilities,
        checkpoint_event_id: Some(checkpoint.id),
    };
    let first = db.insert_run(new("a")).await?;
    assert_eq!(first.ended_at_ms, None);
    assert_eq!(first.capabilities, capabilities);
    assert!(db.insert_run(new("a")).await.is_err(), "run IDs are unique");
    db.set_run_pid(first.id, 42).await?;
    let ended = db
        .finish_run(first.id, RunOutcome::Exited, Some(3), None)
        .await?;
    assert_eq!(ended.pid, Some(42));
    assert_eq!(ended.outcome, Some(RunOutcome::Exited));
    assert_eq!(ended.exit_code, Some(3));
    assert!(ended.ended_at_ms.is_some());
    let again = db
        .finish_run(first.id, RunOutcome::Signaled, None, Some(9))
        .await?;
    assert_eq!(again, ended, "a later end does not overwrite the first");

    let second = db.insert_run(new("b")).await?;
    let ids = |runs: Vec<blackbox_core::RunRecord>| runs.iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(ids(db.runs_page(None, 10).await?), [second.id, first.id]);
    assert_eq!(ids(db.runs_page(Some(second.id), 10).await?), [first.id]);
    assert_eq!(ids(db.runs_page(None, 1).await?), [second.id]);
    Ok(())
}
