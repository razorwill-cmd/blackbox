use std::{
    fs,
    path::{Path, PathBuf},
};

use blackbox_core::{ChangeKind, EventKind, PRE_REWIND_SAFETY};
use blackbox_store::{Error, Result, Store, restore_workspace, snapshot_workspace};
use serde_json::json;
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use tempfile::tempdir;

async fn connection(root: &Path) -> Result<SqliteConnection> {
    Ok(SqliteConnection::connect_with(
        &SqliteConnectOptions::new().filename(root.join(".blackbox/history.sqlite3")),
    )
    .await?)
}

#[tokio::test]
async fn session_branch_and_event_crud_preserve_fork_integrity() -> Result<()> {
    let tmp = tempdir()?;
    let db = Store::open(tmp.path()).await?;
    let (session, main) = db.create_session("original").await?;
    let id = session.id;
    db.rename_session(id, "renamed").await?;
    assert_eq!(db.session(id).await?.name, "renamed");
    let origin = db.log_event(id, main.id, EventKind::Snapshot, None).await?;
    let fork = db.create_branch(id, "experiment", Some(origin.id)).await?;
    db.rename_branch(id, fork.id, "revision").await?;
    assert_eq!(db.branch(id, fork.id).await?.name, "revision");
    assert_eq!(db.branches(id).await?.len(), 2);
    assert!(db.delete_event(id, origin.id).await.is_err());
    assert!(db.delete_branch(id, main.id).await.is_err());
    assert_eq!(db.event(id, origin.id).await?, origin);
    let e = db.log_event(id, fork.id, EventKind::Snapshot, None).await?;
    let kind = EventKind::Request {
        provider: "test".into(),
        body: json!({"prompt":"changed"}),
    };
    db.update_event(id, e.id, kind.clone(), None).await?;
    assert_eq!(db.event(id, e.id).await?.kind, kind);
    db.delete_event(id, e.id).await?;
    assert!(db.event(id, e.id).await.unwrap_err().is_not_found());
    db.delete_branch(id, fork.id).await?;
    assert_eq!(db.branches(id).await?, [main]);
    db.delete_session(id).await?;
    assert!(db.sessions().await?.is_empty());
    assert!(db.events(id).await?.is_empty());
    assert!(db.branches(id).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn independent_pools_migrate_concurrently_and_read_while_writing() -> Result<()> {
    let tmp = tempdir()?;
    let (a, b) = tokio::try_join!(Store::open(tmp.path()), Store::open(tmp.path()))?;
    let mut raw = connection(tmp.path()).await?;
    assert_eq!(
        sqlx::query_scalar::<_, String>("PRAGMA journal_mode")
            .fetch_one(&mut raw)
            .await?,
        "wal"
    );
    let mut reader = raw.begin().await?;
    let n = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sessions");
    assert_eq!(n.fetch_one(&mut *reader).await?, 0);
    let (s, _) = a.create_session("parallel writer").await?;
    assert_eq!(b.session(s.id).await?, s);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sessions")
            .fetch_one(&mut *reader)
            .await?,
        0
    );
    reader.commit().await?;
    Ok(())
}

#[tokio::test]
async fn full_rewind_has_a_recoverable_preimage_after_restart() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    fs::write(root.join("edited"), [0, 128, 255])?;
    fs::write(root.join("deleted"), "before")?;
    let target = snapshot_workspace(root).await?;
    fs::write(root.join("edited"), [0, 254, 253, 10])?;
    fs::remove_file(root.join("deleted"))?;
    fs::write(root.join("new"), [42, 0])?;
    let receipt = restore_workspace(root, &target, None).await?;
    assert_eq!(receipt.label, PRE_REWIND_SAFETY);
    assert_eq!(fs::read(root.join("edited"))?, [0, 128, 255]);
    assert_eq!(fs::read(root.join("deleted"))?, b"before");
    assert!(!root.join("new").exists());
    let reopened = Store::open_existing(root).await?;
    let history = reopened.snapshot_history().await?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[1], receipt);
    assert_eq!(
        reopened.load_snapshot(&history[0].snapshot_id).await?,
        target
    );
    let safety = reopened.load_snapshot(&receipt.snapshot_id).await?;
    let second = reopened.restore_workspace(&safety, None).await?;
    assert_eq!(second.snapshot_id, history[0].snapshot_id);
    assert_eq!(second.label, PRE_REWIND_SAFETY);
    assert_eq!(fs::read(root.join("edited"))?, [0, 254, 253, 10]);
    assert!(!root.join("deleted").exists());
    assert_eq!(fs::read(root.join("new"))?, [42, 0]);
    Ok(())
}

#[tokio::test]
async fn selective_rewind_limits_writes_and_deletions_but_saves_every_visible_file() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let db = Store::open(root).await?;
    fs::create_dir(root.join("dir"))?;
    for name in ["dir/old", "out", "outside"] {
        fs::write(root.join(name), "old")?;
    }
    let target = db.snapshot_workspace().await?;
    fs::remove_file(root.join("dir/old"))?;
    for name in ["dir/new", "out", "outside", "created"] {
        fs::write(root.join(name), "live")?;
    }
    let scope: Vec<PathBuf> = ["dir", "out", "created"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let receipt = db.restore_workspace(&target, Some(&scope)).await?;
    assert_eq!(fs::read(root.join("dir/old"))?, b"old");
    assert_eq!(fs::read(root.join("out"))?, b"old");
    assert_eq!(fs::read(root.join("outside"))?, b"live");
    assert!(!root.join("dir/new").exists());
    assert!(!root.join("created").exists());
    let safety = db.load_snapshot(&receipt.snapshot_id).await?;
    assert!(safety.entries.contains_key("outside"));
    assert!(!safety.entries.contains_key("dir/old"));
    assert!(safety.entries.contains_key("created"));
    db.restore_workspace(&target, Some(&[])).await?;
    assert_eq!(fs::read(root.join("outside"))?, b"live");
    for invalid in ["../escape", ".git", "/absolute", "dir/../out"] {
        assert!(
            db.restore_workspace(&target, Some(&[invalid.into()]))
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn failed_safety_commit_leaves_the_live_tree_untouched() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    fs::write(root.join("file"), "original")?;
    let target = snapshot_workspace(root).await?;
    fs::write(root.join("file"), "unrecorded")?;
    fs::write(root.join("new"), "important")?;
    let mut raw = connection(root).await?;
    sqlx::query("CREATE TRIGGER reject_safety BEFORE INSERT ON snapshot_history WHEN NEW.label = 'pre_rewind_safety' BEGIN SELECT RAISE(ABORT, 'simulated commit failure'); END").execute(&mut raw).await?;
    assert!(restore_workspace(root, &target, None).await.is_err());
    assert_eq!(fs::read(root.join("file"))?, b"unrecorded");
    assert_eq!(fs::read(root.join("new"))?, b"important");
    assert_eq!(Store::open(root).await?.snapshot_history().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn historical_diff_is_unified_and_independent_of_live_files() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let db = Store::open(root).await?;
    fs::write(root.join("file"), "context\nold\n")?;
    fs::write(root.join("gone"), "deleted\n")?;
    let before = db.snapshot_workspace().await?;
    fs::write(root.join("file"), "context\nnew\n")?;
    fs::remove_file(root.join("gone"))?;
    fs::write(root.join("binary"), [0, 255])?;
    let after = db.snapshot_workspace().await?;
    fs::write(root.join("file"), "unrecorded\n")?;
    let changes = db.diff_snapshots(&before, &after).await?;
    assert_eq!(
        changes
            .iter()
            .map(|c| (c.path.as_str(), c.change))
            .collect::<Vec<_>>(),
        [
            ("binary", ChangeKind::Added),
            ("file", ChangeKind::Modified),
            ("gone", ChangeKind::Deleted)
        ]
    );
    assert!(changes[0].patch.is_none());
    let patch = changes[1].patch.as_ref().unwrap();
    assert!(patch.starts_with("--- a/file\n+++ b/file\n@@"));
    assert!(patch.contains(" context\n-old\n+new\n"));
    assert!(changes[2].patch.as_ref().unwrap().contains("-deleted\n"));
    assert!(db.diff_snapshots(&after, &after).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn ignored_collision_is_preserved_and_selection_cannot_cross_a_symlink() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let db = Store::open(root).await?;
    fs::write(root.join("local"), "initial")?;
    fs::create_dir(root.join("dir"))?;
    fs::write(root.join("dir/file"), "original")?;
    let target = db.snapshot_workspace().await?;
    fs::write(root.join(".gitignore"), "local\n")?;
    fs::write(root.join("local"), "ignored edit")?;
    assert!(db.restore_workspace(&target, None).await.is_err());
    assert_eq!(fs::read(root.join("local"))?, b"ignored edit");
    #[cfg(unix)]
    {
        let outside = tempdir()?;
        fs::write(outside.path().join("file"), "external")?;
        fs::remove_dir_all(root.join("dir"))?;
        std::os::unix::fs::symlink(outside.path(), root.join("dir"))?;
        assert!(
            db.restore_workspace(&target, Some(&["dir/file".into()]))
                .await
                .is_err()
        );
        assert_eq!(fs::read(outside.path().join("file"))?, b"external");
        assert_eq!(fs::read_link(root.join("dir"))?, outside.path());
    }
    Ok(())
}

#[tokio::test]
async fn concurrent_rewinds_form_a_serial_recovery_chain() -> Result<()> {
    let tmp = tempdir()?;
    let (a, b) = tokio::try_join!(Store::open(tmp.path()), Store::open(tmp.path()))?;
    let file = tmp.path().join("work");
    fs::write(&file, "A")?;
    let first = a.snapshot_workspace().await?;
    fs::write(&file, "B")?;
    let second = b.snapshot_workspace().await?;
    fs::write(&file, "unrecorded")?;
    let (to_a, to_b) = tokio::try_join!(
        a.restore_workspace(&first, None),
        b.restore_workspace(&second, None)
    )?;
    let original = if to_a.id < to_b.id {
        assert_eq!(fs::read(&file)?, b"B");
        assert_eq!(a.load_snapshot(&to_b.snapshot_id).await?, first);
        to_a
    } else {
        assert_eq!(fs::read(&file)?, b"A");
        assert_eq!(a.load_snapshot(&to_a.snapshot_id).await?, second);
        to_b
    };
    a.restore_workspace(&a.load_snapshot(&original.snapshot_id).await?, None)
        .await?;
    assert_eq!(fs::read(file)?, b"unrecorded");
    Ok(())
}

#[tokio::test]
async fn snapshot_prefixes_resolve_only_when_unique() -> Result<()> {
    let tmp = tempdir()?;
    let db = Store::open(tmp.path()).await?;
    let mut raw = connection(tmp.path()).await?;
    let (a, b) = (
        format!("abcd1{}", "0".repeat(59)),
        format!("abcd2{}", "0".repeat(59)),
    );
    for id in [&a, &b] {
        sqlx::query("INSERT INTO snapshots(id, manifest) VALUES (?, '{\"entries\":{}}')")
            .bind(id)
            .execute(&mut raw)
            .await?;
    }
    assert_eq!(db.resolve_snapshot(&a).await?, a);
    assert_eq!(db.resolve_snapshot("ABCD1").await?, a);
    assert_eq!(db.resolve_snapshot(" abcd2 ").await?, b);
    assert!(matches!(
        db.resolve_snapshot("abcd").await,
        Err(Error::AmbiguousSnapshot(_))
    ));
    assert!(
        db.resolve_snapshot("abce")
            .await
            .unwrap_err()
            .is_not_found()
    );
    for invalid in ["abc", "abcd%", "", &"a".repeat(65)] {
        assert!(matches!(
            db.resolve_snapshot(invalid).await,
            Err(Error::Invalid(_))
        ));
    }
    Ok(())
}

#[tokio::test]
async fn gc_sweeps_orphans_and_prunes_only_unreferenced_old_captures() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let objects = root.join(".blackbox/objects");
    let blob = |bytes: &[u8]| objects.join(blake3::hash(bytes).to_hex().as_str());
    let db = Store::open(root).await?;
    let (session, branch) = db.create_session("gc").await?;

    fs::write(root.join("file"), "on the timeline")?;
    let (kept, _) = db.checkpoint(session.id, branch.id, "checkpoint").await?;
    fs::write(root.join("file"), "loose capture")?;
    db.snapshot_workspace().await?;
    fs::write(root.join("file"), "unrecorded")?;
    let safety = db
        .restore_workspace(&db.load_snapshot(&kept.snapshot_id).await?, None)
        .await?;

    // An orphaned blob, a partial blob from a crashed capture, and an unrelated file.
    fs::write(objects.join("f".repeat(64)), "orphan")?;
    fs::write(objects.join(".tmpcrash"), "partial")?;
    fs::write(objects.join("NOTES"), "not ours")?;

    // Default: only unreferenced files go; every capture stays restorable.
    let swept = db.collect_garbage(None, false).await?;
    assert_eq!(
        (
            swept.captures_removed,
            swept.snapshots_removed,
            swept.objects_removed
        ),
        (0, 0, 2)
    );
    assert_eq!(swept.bytes_freed, 13);
    assert!(objects.join("NOTES").exists());
    for bytes in [&b"on the timeline"[..], b"loose capture", b"unrecorded"] {
        assert!(blob(bytes).exists());
    }

    // A dry run reports the prune without changing anything.
    let preview = db.collect_garbage(Some(i64::MAX), true).await?;
    assert_eq!(
        (
            preview.captures_removed,
            preview.snapshots_removed,
            preview.objects_removed
        ),
        (2, 2, 2)
    );
    assert_eq!(db.snapshot_history().await?.len(), 3);
    assert!(blob(b"loose capture").exists());

    // Pruning forgets the loose capture and the safety snapshot, never the timeline checkpoint.
    let pruned = db.collect_garbage(Some(i64::MAX), false).await?;
    assert_eq!(pruned, preview);
    let history = db.snapshot_history().await?;
    assert!(history.iter().all(|r| r.snapshot_id == kept.snapshot_id));
    assert!(
        db.resolve_snapshot(&safety.snapshot_id)
            .await
            .unwrap_err()
            .is_not_found()
    );
    assert!(!blob(b"loose capture").exists() && !blob(b"unrecorded").exists());
    fs::write(root.join("file"), "changed again")?;
    db.restore_workspace(&db.load_snapshot(&kept.snapshot_id).await?, None)
        .await?;
    assert_eq!(fs::read(root.join("file"))?, b"on the timeline");
    Ok(())
}
