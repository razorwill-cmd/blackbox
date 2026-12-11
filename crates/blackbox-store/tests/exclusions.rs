//! `.blackboxignore` and the built-in secret-file exclusions.
use std::{fs, path::Path};

use blackbox_store::{Result, Store, restore_workspace, snapshot_workspace};
use tempfile::tempdir;

const SECRET: &str = "sk-live-SECRET-VALUE-0123456789";

fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// Every byte Blackbox stored for this project, decompressed where possible.
fn stored_bytes(root: &Path) -> Vec<u8> {
    let mut all = Vec::new();
    for entry in walk(&root.join(".blackbox")) {
        let bytes = fs::read(&entry).unwrap();
        if let Ok(plain) = zstd::decode_all(bytes.as_slice()) {
            all.extend(plain);
        }
        all.extend(bytes);
    }
    all
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

#[tokio::test]
async fn secret_files_never_enter_snapshots_or_stored_objects() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    for path in [
        ".env",
        "app/.env.local",
        "deploy/server.pem",
        "home/.ssh/id_ed25519",
        "home/.aws/credentials",
        "build-cache/token.txt",
        "tests/other.key",
    ] {
        write(root, path, &format!("{path}={SECRET}"));
    }
    write(root, ".env.example", "API_KEY=changeme");
    write(root, "tests/fixture.pem", "public test certificate");
    write(root, "src/main.rs", "fn main() {}");
    write(
        root,
        ".blackboxignore",
        "build-cache/\n!tests/fixture.pem\n",
    );

    let manifest = snapshot_workspace(root).await?;
    let keys: Vec<&str> = manifest.entries.keys().map(String::as_str).collect();
    for kept in [
        ".blackboxignore",
        ".env.example",
        "src/main.rs",
        "tests/fixture.pem",
    ] {
        assert!(keys.contains(&kept), "{kept} should be captured: {keys:?}");
    }
    for key in &keys {
        assert!(
            !key.contains(".env") || *key == ".env.example",
            "{key} must be excluded"
        );
        assert!(
            !key.ends_with(".key") && !key.ends_with("server.pem"),
            "{key}"
        );
        assert!(!key.contains(".ssh") && !key.contains(".aws"), "{key}");
        assert!(!key.starts_with("build-cache"), "{key}");
    }
    // The secret is in no stored object, manifest or database page.
    assert!(!contains(&stored_bytes(root), SECRET));
    Ok(())
}

#[tokio::test]
async fn rewind_never_writes_replaces_or_deletes_excluded_files() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    write(root, "app.txt", "old app");
    write(root, "config.local", "old config");
    write(root, "old.key", "old key");
    // Negated at capture time, so this snapshot holds old.key.
    write(root, ".blackboxignore", "!old.key\n");
    let target = snapshot_workspace(root).await?;
    assert!(target.entries.contains_key("old.key"));
    assert!(target.entries.contains_key("config.local"));

    // Now exclude both, change everything, and add an excluded .env.
    write(root, ".blackboxignore", "config.local\n");
    write(root, "app.txt", "new app");
    write(root, "config.local", "live config");
    fs::remove_file(root.join("old.key"))?;
    write(root, ".env", SECRET);
    write(root, "later.txt", "created after the snapshot");

    restore_workspace(root, &target, None).await?;
    assert_eq!(fs::read_to_string(root.join("app.txt"))?, "old app");
    assert!(!root.join("later.txt").exists());
    // Protected: not overwritten, not deleted, and not recreated.
    assert_eq!(
        fs::read_to_string(root.join("config.local"))?,
        "live config"
    );
    assert_eq!(fs::read_to_string(root.join(".env"))?, SECRET);
    assert!(!root.join("old.key").exists());
    // The restored .blackboxignore is the snapshot's own version.
    assert_eq!(
        fs::read_to_string(root.join(".blackboxignore"))?,
        "!old.key\n"
    );

    // Selecting an excluded path restores nothing.
    write(root, ".blackboxignore", "config.local\n");
    restore_workspace(root, &target, Some(&["config.local".into()])).await?;
    assert_eq!(
        fs::read_to_string(root.join("config.local"))?,
        "live config"
    );
    Ok(())
}

#[tokio::test]
async fn an_excluded_file_blocks_replacing_its_parent_directory() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    write(root, "settings", "a file in the snapshot");
    let target = snapshot_workspace(root).await?;
    fs::remove_file(root.join("settings"))?;
    write(root, "settings/.env", SECRET);
    write(root, "settings/visible.txt", "captured");

    let error = restore_workspace(root, &target, None).await.unwrap_err();
    assert!(error.to_string().contains("settings"), "{error}");
    // Rolled back: the directory and its excluded file are intact.
    assert_eq!(fs::read_to_string(root.join("settings/.env"))?, SECRET);
    assert_eq!(
        fs::read_to_string(root.join("settings/visible.txt"))?,
        "captured"
    );
    Ok(())
}

#[tokio::test]
async fn an_invalid_ignore_file_stops_capture_instead_of_capturing_secrets() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    write(root, "secret.txt", SECRET);
    write(root, ".blackboxignore", "secret.txt\nsecrets{b\n");
    let error = snapshot_workspace(root).await.unwrap_err();
    assert!(error.to_string().contains(".blackboxignore"), "{error}");

    fs::remove_file(root.join(".blackboxignore"))?;
    fs::create_dir(root.join(".blackboxignore"))?;
    assert!(snapshot_workspace(root).await.is_err());

    // Garbage collection does not walk the workspace, so it still works.
    let store = Store::open(root).await?;
    store.collect_garbage(None, true).await?;
    Ok(())
}

#[tokio::test]
async fn undoing_a_restore_keeps_files_its_safety_snapshot_excluded() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let store = Store::open(root).await?;
    write(root, "app.txt", "checkpointed");
    let checkpoint = store.snapshot_workspace().await?;

    // Exclude notes.txt, then restore the checkpoint, which has no
    // .blackboxignore. The safety snapshot cannot contain notes.txt.
    write(root, "app.txt", "later edit");
    write(root, "notes.txt", "private notes");
    write(root, ".blackboxignore", "notes.txt\n");
    let safety = store.restore_workspace(&checkpoint, None).await?;
    assert!(!root.join(".blackboxignore").exists());
    assert_eq!(fs::read_to_string(root.join("notes.txt"))?, "private notes");
    let safety = store.load_snapshot(&safety.snapshot_id).await?;
    assert!(!safety.entries.contains_key("notes.txt"));
    let rules = safety.exclusions.as_deref().unwrap_or_default();
    assert!(rules.iter().any(|r| r == "notes.txt"));
    assert!(
        rules.iter().any(|r| r == ".env"),
        "built-in rules are kept too"
    );

    // Undo. Nothing excludes notes.txt now, but the safety snapshot's own
    // rules did, so its absence there is no reason to delete it.
    let id = store.save_snapshot(&safety).await?;
    let preview = store.restore_preview(&id).await?;
    assert_eq!(preview.protected, ["notes.txt"]);
    assert!(preview.changes.iter().all(|c| c.path != "notes.txt"));
    store.restore_workspace(&safety, None).await?;
    assert_eq!(fs::read_to_string(root.join("notes.txt"))?, "private notes");
    assert_eq!(fs::read_to_string(root.join("app.txt"))?, "later edit");
    assert_eq!(
        fs::read_to_string(root.join(".blackboxignore"))?,
        "notes.txt\n"
    );
    Ok(())
}

#[tokio::test]
async fn snapshots_without_recorded_rules_restore_as_before() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let store = Store::open(root).await?;
    write(root, "app.txt", "checkpointed");
    let mut old = store.snapshot_workspace().await?;
    // As recorded by an earlier release.
    old.exclusions = None;
    write(root, "notes.txt", "created later");
    store.restore_workspace(&old, None).await?;
    assert!(!root.join("notes.txt").exists());
    Ok(())
}
