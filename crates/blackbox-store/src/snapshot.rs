//! Project-locked snapshots and selective restore with durable recovery points.
use std::{
    collections::BTreeMap,
    fs::{self, File, FileType},
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
};

use blackbox_core::{
    ChangeKind, Event, FileDiff, PRE_REWIND_SAFETY, RestoreChange, RestorePreview, SnapshotEntry,
    SnapshotManifest, SnapshotRecord, StorageStats,
};
use ignore::{WalkBuilder, gitignore::Gitignore};
use tempfile::{NamedTempFile, TempDir};

use crate::{Error, Result, Store, checked_dir, exclude, exclusive_lock, local_dir, state_dir};

struct Workspace {
    root: PathBuf,
    state: PathBuf,
    objects: PathBuf,
    /// Exclusions read once, before any change, and used for the whole
    /// operation, even if a restore rewrites `.blackboxignore`.
    policy: Gitignore,
    /// The rules `policy` was compiled from, recorded with each capture.
    rules: Vec<String>,
    _lock: File,
}

impl Workspace {
    async fn open(root: &Path) -> Result<Self> {
        Self::open_with(root, true).await
    }

    /// `exclusions: false` is for operations that never walk the workspace.
    async fn open_with(root: &Path, exclusions: bool) -> Result<Self> {
        let root = root.to_owned();
        let (root, state, objects) = tokio::task::spawn_blocking(move || -> Result<_> {
            let root = root.canonicalize()?;
            let state = state_dir(&root)?;
            let objects = local_dir(state.join("objects"))?;
            Ok((root, state, objects))
        })
        .await??;
        let lock = exclusive_lock(state.join("workspace.lock")).await?;
        // Read under the lock, so a concurrent restore cannot swap it mid-read.
        let (rules, policy) = if exclusions {
            let root = root.clone();
            tokio::task::spawn_blocking(move || exclude::policy(&root)).await??
        } else {
            (Vec::new(), Gitignore::empty())
        };
        Ok(Self {
            root,
            state,
            objects,
            policy,
            rules,
            _lock: lock,
        })
    }

    fn visible(&self) -> Result<BTreeMap<PathBuf, FileType>> {
        let mut paths = BTreeMap::new();
        let walk = WalkBuilder::new(&self.root)
            .hidden(false)
            .require_git(false)
            .parents(false)
            .git_global(false)
            .ignore(false)
            .follow_links(false)
            .filter_entry({
                let (root, policy) = (self.root.clone(), self.policy.clone());
                move |e| {
                    let Ok(relative) = e.path().strip_prefix(&root) else {
                        return false;
                    };
                    let is_dir = e.file_type().is_some_and(|t| t.is_dir());
                    e.depth() == 0
                        || !(reserved(e.file_name())
                            || exclude::excluded(&policy, relative, is_dir))
                }
            })
            .build();
        for entry in walk {
            let entry = entry?;
            if let Some(err) = entry.error() {
                return Err(err.clone().into());
            }
            if entry.depth() > 0 {
                let relative = entry
                    .path()
                    .strip_prefix(&self.root)
                    .expect("walk is rooted here");
                paths.insert(
                    relative.to_owned(),
                    fs::symlink_metadata(entry.path())?.file_type(),
                );
            }
        }
        Ok(paths)
    }
}

/// Capture visible regular files, directories (including empty ones), and symbolic links.
/// The recorder serializes its snapshot and restore operations with a project lock.
/// For a point-in-time view, callers must quiesce other workspace writers.
pub async fn snapshot_workspace(root: impl AsRef<Path>) -> Result<SnapshotManifest> {
    Store::open(root).await?.snapshot_workspace().await
}

/// What a garbage collection removed, or would remove in a dry run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    pub captures_removed: u64,
    pub snapshots_removed: u64,
    pub objects_removed: u64,
    pub bytes_freed: u64,
}

impl Store {
    /// Delete stored blobs that no recorded snapshot uses, plus partial blobs left by
    /// interrupted captures. With `captures_before_ms`, first forget captures (including
    /// pre_rewind_safety snapshots) recorded before that time which no timeline event
    /// references. Snapshots used by events are always kept. Holds the project lock, so
    /// no capture or restore runs concurrently.
    pub async fn collect_garbage(
        &self,
        captures_before_ms: Option<i64>,
        dry_run: bool,
    ) -> Result<GcReport> {
        let ws = Workspace::open_with(self.project_root(), false).await?;
        let (captures_removed, snapshots_removed, reachable) =
            self.prune_snapshots(captures_before_ms, dry_run).await?;
        let (objects_removed, bytes_freed) =
            tokio::task::spawn_blocking(move || sweep(&ws, &reachable, dry_run)).await??;
        Ok(GcReport {
            captures_removed,
            snapshots_removed,
            objects_removed,
            bytes_freed,
        })
    }
}

fn sweep(
    ws: &Workspace,
    reachable: &std::collections::HashSet<String>,
    dry_run: bool,
) -> Result<(u64, u64)> {
    let (mut count, mut bytes) = (0, 0);
    for entry in fs::read_dir(&ws.objects)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let blob = name.len() == 64 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        // Leave unrecognized files alone. Temporary blobs are only written under the lock.
        let garbage = if blob {
            !reachable.contains(&name)
        } else {
            name.starts_with(".tmp")
        };
        let meta = entry.metadata()?;
        if garbage && meta.is_file() {
            count += 1;
            bytes += meta.len();
            if !dry_run {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok((count, bytes))
}

impl Store {
    /// What a full restore of `id` would change in the workspace now, without
    /// writing anything. Paths the current exclusions protect are listed apart:
    /// a restore leaves them as they are.
    pub async fn restore_preview(&self, id: &str) -> Result<RestorePreview> {
        let mut target = self.load_snapshot(id).await?;
        let ws = Workspace::open(self.project_root()).await?;
        let mut protected = Vec::new();
        target.entries.retain(|key, entry| {
            let is_dir = matches!(entry, SnapshotEntry::Directory);
            let keep = !exclude::excluded(&ws.policy, Path::new(key), is_dir);
            if !keep {
                protected.push(key.clone());
            }
            keep
        });
        let captured = captured_policy(&ws, &target)?;
        let current = tokio::task::spawn_blocking(move || walk_manifest(&ws, None)).await??;
        let mut preview = RestorePreview {
            snapshot_id: id.to_owned(),
            workspace: fingerprint(&current)?,
            protected,
            ..RestorePreview::default()
        };
        let keys: std::collections::BTreeSet<&String> = target
            .entries
            .keys()
            .chain(current.entries.keys())
            .collect();
        for path in keys {
            let change = match (current.entries.get(path), target.entries.get(path)) {
                (None, Some(_)) => ChangeKind::Added,
                (Some(entry), None) => {
                    let is_dir = matches!(entry, SnapshotEntry::Directory);
                    if captured
                        .as_ref()
                        .is_some_and(|rules| exclude::excluded(rules, Path::new(path), is_dir))
                    {
                        preview.protected.push(path.clone());
                        continue;
                    }
                    ChangeKind::Deleted
                }
                (Some(now), Some(then)) if now != then => ChangeKind::Modified,
                _ => {
                    preview.unchanged += 1;
                    continue;
                }
            };
            preview.changes.push(RestoreChange {
                path: path.clone(),
                change,
            });
        }
        preview.protected.sort();
        Ok(preview)
    }

    /// Restore every unprotected path to a recorded snapshot, after saving the
    /// current workspace as a `pre_rewind_safety` capture.
    pub async fn restore_snapshot(&self, id: &str) -> Result<SnapshotRecord> {
        let manifest = self.load_snapshot(id).await?;
        self.restore_workspace(&manifest, None).await
    }

    /// Restore a snapshot only if the workspace still matches `workspace`,
    /// the fingerprint a [`RestorePreview`] reported. The check runs under the
    /// workspace lock, so nothing can change between it and the restore.
    pub async fn restore_snapshot_previewed(
        &self,
        id: &str,
        workspace: &str,
    ) -> Result<SnapshotRecord> {
        let manifest = self.load_snapshot(id).await?;
        self.restore_checked(&manifest, None, Some(workspace)).await
    }

    /// Sizes and counts of the project's stored history.
    pub async fn storage_stats(&self) -> Result<StorageStats> {
        let mut stats = self.capture_counts().await?;
        let state = self.project_root().join(".blackbox");
        let (database_bytes, objects, object_bytes) =
            tokio::task::spawn_blocking(move || -> Result<(u64, u64, u64)> {
                let mut database = 0;
                for name in [
                    "history.sqlite3",
                    "history.sqlite3-wal",
                    "history.sqlite3-shm",
                ] {
                    match fs::metadata(state.join(name)) {
                        Ok(meta) => database += meta.len(),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                let (mut count, mut bytes) = (0, 0);
                match fs::read_dir(state.join("objects")) {
                    Ok(entries) => {
                        for entry in entries {
                            let entry = entry?;
                            let blob = entry.file_name().to_str().is_some_and(|n| {
                                n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit())
                            });
                            let meta = entry.metadata()?;
                            if blob && meta.is_file() {
                                count += 1;
                                bytes += meta.len();
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
                Ok((database, count, bytes))
            })
            .await??;
        stats.database_bytes = database_bytes;
        stats.objects = objects;
        stats.object_bytes = object_bytes;
        Ok(stats)
    }

    pub async fn snapshot_workspace(&self) -> Result<SnapshotManifest> {
        let (_lock, manifest) = capture_locked(self.project_root()).await?;
        self.record_capture(&manifest, "checkpoint").await?;
        Ok(manifest)
    }

    /// Commit a labelled capture and its timeline event together under the project lock.
    pub async fn checkpoint(
        &self,
        session_id: i64,
        branch_id: i64,
        label: &str,
    ) -> Result<(SnapshotRecord, Event)> {
        let (_lock, manifest) = capture_locked(self.project_root()).await?;
        self.record_checkpoint(&manifest, session_id, branch_id, label)
            .await
    }

    pub async fn restore_workspace(
        &self,
        target: &SnapshotManifest,
        only_files: Option<&[PathBuf]>,
    ) -> Result<SnapshotRecord> {
        self.restore_checked(target, only_files, None).await
    }

    async fn restore_checked(
        &self,
        target: &SnapshotManifest,
        only_files: Option<&[PathBuf]>,
        expected: Option<&str>,
    ) -> Result<SnapshotRecord> {
        validate(target)?;
        for path in only_files.into_iter().flatten() {
            let key = utf8(path)?.replace(std::path::MAIN_SEPARATOR, "/");
            validate_path(&key)?;
        }
        let (ws, safety) = capture_locked(self.project_root()).await?;
        if let Some(expected) = expected
            && fingerprint(&safety)? != expected
        {
            return Err(Error::WorkspaceChanged);
        }
        // This transaction must commit before any workspace edit. Keep the same
        // filesystem lock alive across the commit, staging, apply, and rollback.
        let receipt = self.record_capture(&safety, PRE_REWIND_SAFETY).await?;
        let target = target.clone();
        let scope = only_files.map(<[_]>::to_vec);
        tokio::task::spawn_blocking(move || restore_locked(&ws, target, &safety, scope.as_deref()))
            .await??;
        Ok(receipt)
    }

    pub async fn diff_snapshots(
        &self,
        from: &SnapshotManifest,
        to: &SnapshotManifest,
    ) -> Result<Vec<FileDiff>> {
        let (root, from, to) = (self.project_root().to_owned(), from.clone(), to.clone());
        tokio::task::spawn_blocking(move || diff_manifests(&root, &from, &to)).await?
    }
}

/// A hash of what a restore compares against: every entry and the rules.
fn fingerprint(manifest: &SnapshotManifest) -> Result<String> {
    let bytes = serde_json::to_vec(&(&manifest.entries, &manifest.exclusions))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

async fn capture_locked(root: &Path) -> Result<(Workspace, SnapshotManifest)> {
    let ws = Workspace::open(root).await?;
    tokio::task::spawn_blocking(move || {
        let manifest = capture(&ws)?;
        #[cfg(unix)]
        File::open(&ws.objects)?.sync_all()?;
        Ok((ws, manifest))
    })
    .await?
}

fn capture(ws: &Workspace) -> Result<SnapshotManifest> {
    walk_manifest(ws, Some(&ws.objects))
}

/// Describe the workspace as `capture` would, hashing file contents without
/// storing them. With `objects`, new contents are written as blobs.
fn walk_manifest(ws: &Workspace, objects: Option<&Path>) -> Result<SnapshotManifest> {
    let mut manifest = SnapshotManifest {
        exclusions: Some(ws.rules.clone()),
        ..SnapshotManifest::default()
    };
    for (relative, kind) in ws.visible()? {
        let path = ws.root.join(&relative);
        let entry = if kind.is_dir() {
            SnapshotEntry::Directory
        } else if kind.is_file() {
            match objects {
                Some(objects) => capture_file(&path, objects)?,
                None => hash_file(&path)?,
            }
        } else if kind.is_symlink() {
            SnapshotEntry::Symlink {
                target: utf8(&fs::read_link(&path)?)?.to_owned(),
            }
        } else {
            return Err(Error::Invalid(format!(
                "unsupported file type: {}",
                path.display()
            )));
        };
        let key = utf8(&relative)?.replace(std::path::MAIN_SEPARATOR, "/");
        manifest.entries.insert(key, entry);
    }
    Ok(manifest)
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::Invalid(format!("non-UTF-8 path: {path:?}")))
}

fn hash_file(path: &Path) -> Result<SnapshotEntry> {
    let mut input = File::open(path)?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(input.metadata()?.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let mode = None;
    let size = input.metadata()?.len();
    let hash = blake3::Hasher::new()
        .update_reader(&mut input)?
        .finalize()
        .to_hex()
        .to_string();
    Ok(SnapshotEntry::File { hash, size, mode })
}

fn capture_file(path: &Path, objects: &Path) -> Result<SnapshotEntry> {
    let mut input = File::open(path)?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(input.metadata()?.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let mode = None;
    let size = input.metadata()?.len();
    let hash = blake3::Hasher::new()
        .update_reader(&mut input)?
        .finalize()
        .to_hex()
        .to_string();
    let object = objects.join(&hash);
    match fs::symlink_metadata(&object) {
        Ok(_) => {
            // A safety snapshot may only reference recoverable, verified bytes.
            read_blob(objects, &hash, size, io::sink())?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            input.rewind()?;
            let mut temp = NamedTempFile::new_in(objects)?;
            let mut encoder = zstd::Encoder::new(temp.as_file_mut(), 3)?;
            let (actual, written) = copy_hashed(input, &mut encoder, size)?;
            encoder.finish()?;
            if actual != hash || size != written {
                return Err(Error::Invalid(format!(
                    "file changed during capture: {}",
                    path.display()
                )));
            }
            temp.as_file().sync_all()?;
            temp.persist_noclobber(object).map_err(|e| e.error)?;
        }
        Err(e) => return Err(e.into()),
    }
    Ok(SnapshotEntry::File { hash, size, mode })
}

fn copy_hashed(mut input: impl Read, mut output: impl Write, limit: u64) -> Result<(String, u64)> {
    let mut buffer = [0; 32 * 1024];
    let mut hasher = blake3::Hasher::new();
    let mut total = 0;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > limit {
            return Err(Error::Invalid("blob exceeds its manifest size".into()));
        }
        hasher.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    Ok((hasher.finalize().to_hex().to_string(), total))
}

fn reserved(name: &std::ffi::OsStr) -> bool {
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".blackbox")
}

fn validate_path(key: &str) -> Result<()> {
    if key.split('/').all(|part| {
        let mut components = Path::new(part).components();
        matches!(components.next(), Some(Component::Normal(name)) if name == part)
            && components.next().is_none()
            && !reserved(part.as_ref())
    }) {
        Ok(())
    } else {
        Err(Error::Invalid(format!("invalid relative path: {key:?}")))
    }
}

fn validate(manifest: &SnapshotManifest) -> Result<()> {
    for (key, entry) in &manifest.entries {
        validate_path(key)?;
        if let Some((parent, _)) = key.rsplit_once('/')
            && !matches!(manifest.entries.get(parent), Some(SnapshotEntry::Directory))
        {
            return Err(Error::Invalid(format!("missing directory entry: {parent}")));
        }
        if let SnapshotEntry::File { hash, mode, .. } = entry
            && (hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || mode.is_some_and(|m| m > 0o777))
        {
            return Err(Error::Invalid(format!("invalid file entry: {key}")));
        }
    }
    Ok(())
}

// Callers validate manifest paths and hashes before opening any objects.
fn read_blob(objects: &Path, hash: &str, size: u64, output: impl Write) -> Result<()> {
    let object = objects.join(hash);
    if !fs::symlink_metadata(&object)?.is_file() {
        return Err(Error::Invalid(format!("expected regular blob: {hash}")));
    }
    let decoder = zstd::Decoder::new(File::open(object)?)?;
    let (actual, bytes) = copy_hashed(decoder, output, size)?;
    if actual != hash || bytes != size {
        return Err(Error::Invalid(format!("blob verification failed: {hash}")));
    }
    Ok(())
}

fn stage(ws: &Workspace, manifest: &SnapshotManifest, staged: &Path) -> Result<()> {
    for (key, entry) in &manifest.entries {
        let path = staged.join(key);
        match entry {
            SnapshotEntry::Directory => fs::create_dir(path)?,
            SnapshotEntry::Symlink { target } => {
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, path)?;
                #[cfg(not(unix))]
                return Err(Error::Invalid(format!(
                    "cannot restore symbolic link to {target} on this platform"
                )));
            }
            SnapshotEntry::File { hash, size, mode } => {
                let output = File::create_new(&path)?;
                read_blob(&ws.objects, hash, *size, &output)?;
                #[cfg(unix)]
                if let Some(mode) = mode {
                    use std::os::unix::fs::PermissionsExt;
                    output.set_permissions(fs::Permissions::from_mode(*mode))?;
                }
                #[cfg(not(unix))]
                let _ = mode;
            }
        }
    }
    Ok(())
}

enum Undo {
    Restore { backup: PathBuf, original: PathBuf },
    Unlink(PathBuf),
    Rmdir(PathBuf),
}

struct Changes {
    backups: TempDir,
    undo: Vec<Undo>,
}

impl Changes {
    fn take(&mut self, original: PathBuf, key: &Path, safety: &SnapshotManifest) -> Result<()> {
        let backup = self.backups.path().join(self.undo.len().to_string());
        fs::rename(&original, &backup)?;
        self.undo.push(Undo::Restore {
            backup: backup.clone(),
            original,
        });
        // Verify the actual displaced entry, after the rename. If a writer
        // changed it since capture, the caller rolls it back instead of
        // discarding bytes that were never saved in the safety snapshot.
        verify_displaced(&backup, key, safety)
    }

    fn rollback(self) -> Result<()> {
        for action in self.undo.into_iter().rev() {
            let result = match action {
                Undo::Restore { backup, original } => fs::rename(backup, original),
                Undo::Unlink(path) => fs::remove_file(path),
                Undo::Rmdir(path) => fs::remove_dir(path),
            };
            if let Err(err) = result {
                let backups = self.backups.keep();
                return Err(Error::Invalid(format!(
                    "rollback failed ({err}), backups retained in {}",
                    backups.display()
                )));
            }
        }
        Ok(())
    }
}

fn verify_displaced(backup: &Path, key: &Path, safety: &SnapshotManifest) -> Result<()> {
    let name = utf8(key)?.replace(std::path::MAIN_SEPARATOR, "/");
    let meta = fs::symlink_metadata(backup)?;
    let matches = match safety.entries.get(&name) {
        Some(SnapshotEntry::Directory) if meta.is_dir() => {
            for child in fs::read_dir(backup)? {
                let child = child?;
                verify_displaced(&child.path(), &key.join(child.file_name()), safety)?;
            }
            true
        }
        Some(SnapshotEntry::File { hash, size, mode }) if meta.is_file() => {
            #[cfg(unix)]
            let mode_matches = {
                use std::os::unix::fs::PermissionsExt;
                *mode == Some(meta.permissions().mode() & 0o777)
            };
            #[cfg(not(unix))]
            let mode_matches = mode.is_none();
            mode_matches
                && meta.len() == *size
                && blake3::Hasher::new()
                    .update_reader(File::open(backup)?)?
                    .finalize()
                    .to_hex()
                    .as_str()
                    == hash
        }
        Some(SnapshotEntry::Symlink { target }) if meta.is_symlink() => {
            fs::read_link(backup)?.as_os_str() == target.as_str()
        }
        _ => false,
    };
    if !matches {
        return Err(Error::Invalid(format!(
            "path is protected or changed after safety capture: {name}"
        )));
    }
    Ok(())
}

fn apply(
    ws: &Workspace,
    manifest: &SnapshotManifest,
    staged: &Path,
    safety: &SnapshotManifest,
    kept: Kept<'_>,
    changes: &mut Changes,
) -> Result<()> {
    let scope = kept.scope;
    // Every parent directory sorts before its children. Replace a symlink
    // parent with a real directory before accessing any path beneath it.
    for (key, entry) in &manifest.entries {
        let path = ws.root.join(key);
        let directory = matches!(entry, SnapshotEntry::Directory);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !safety.entries.contains_key(key) {
                    return Err(Error::Invalid(format!(
                        "uncaptured path blocks rewind: {key}"
                    )));
                }
                if meta.is_dir() && directory {
                    continue;
                }
                if !selected(Path::new(key), scope) {
                    return Err(Error::Invalid(format!(
                        "unselected ancestor blocks rewind: {key}"
                    )));
                }
                changes.take(path.clone(), Path::new(key), safety)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        if directory {
            fs::create_dir(&path)?;
            changes.undo.push(Undo::Rmdir(path));
        } else {
            fs::rename(staged.join(key), &path)?;
            changes.undo.push(Undo::Unlink(path));
        }
    }

    // Walk again with the restored .gitignore files in effect. Prune leaves
    // first so directories containing ignored descendants survive intact.
    for (relative, kind) in ws.visible()?.into_iter().rev() {
        let key = utf8(&relative)?.replace(std::path::MAIN_SEPARATOR, "/");
        if !selected(&relative, scope)
            || manifest.entries.contains_key(&key)
            || !safety.entries.contains_key(&key)
            || kept
                .captured
                .is_some_and(|rules| exclude::excluded(rules, &relative, kind.is_dir()))
        {
            continue;
        }
        let path = ws.root.join(&relative);
        if !kind.is_dir() || fs::read_dir(&path)?.next().transpose()?.is_none() {
            changes.take(path, &relative, safety)?;
        }
    }
    Ok(())
}

/// What a restore's deletion pass must leave alone.
#[derive(Clone, Copy)]
struct Kept<'a> {
    /// Only these paths, when a restore is selective.
    scope: Option<&'a [PathBuf]>,
    /// Paths the target snapshot's own exclusion rules kept out of it.
    captured: Option<&'a Gitignore>,
}

/// The exclusion policy the snapshot was taken under, when it recorded one.
fn captured_policy(ws: &Workspace, manifest: &SnapshotManifest) -> Result<Option<Gitignore>> {
    manifest
        .exclusions
        .as_deref()
        .map(|rules| exclude::compile(&ws.root, rules))
        .transpose()
}

fn selected(relative: &Path, scope: Option<&[PathBuf]>) -> bool {
    scope.is_none_or(|paths| paths.iter().any(|p| relative.starts_with(p)))
}

/// Restore a checkpoint after committing a full pre_rewind_safety capture.
/// Paths are project-relative; selecting a directory includes its descendants.
/// Returns the durable capture receipt so callers can recover the pre-rewind state.
pub async fn restore_workspace(
    root: impl AsRef<Path>,
    manifest: &SnapshotManifest,
    only_files: Option<&[PathBuf]>,
) -> Result<SnapshotRecord> {
    Store::open(root)
        .await?
        .restore_workspace(manifest, only_files)
        .await
}

fn restore_locked(
    ws: &Workspace,
    mut manifest: SnapshotManifest,
    safety: &SnapshotManifest,
    scope: Option<&[PathBuf]>,
) -> Result<()> {
    // Paths the snapshot's own rules excluded were never captured, so their
    // absence from it says nothing: they are kept, not deleted.
    let captured = captured_policy(ws, &manifest)?;
    // Excluded paths are protected: never written, replaced or deleted, even
    // when an older snapshot captured them before they were excluded.
    manifest.entries.retain(|key, entry| {
        let is_dir = matches!(entry, SnapshotEntry::Directory);
        !exclude::excluded(&ws.policy, Path::new(key), is_dir)
    });
    if let Some(paths) = scope {
        manifest.entries.retain(|key, entry| {
            let path = Path::new(key);
            selected(path, scope)
                || (matches!(entry, SnapshotEntry::Directory)
                    && paths.iter().any(|p| p.starts_with(path)))
        });
    }
    let staged = TempDir::new_in(&ws.state)?;
    stage(ws, &manifest, staged.path())?;
    let mut changes = Changes {
        backups: TempDir::new_in(&ws.state)?,
        undo: Vec::new(),
    };
    let kept = Kept {
        scope,
        captured: captured.as_ref(),
    };
    if let Err(error) = apply(ws, &manifest, staged.path(), safety, kept, &mut changes) {
        changes.rollback()?;
        return Err(error);
    }
    Ok(())
}

/// Compare immutable manifests and blobs. No live workspace files are read.
pub fn diff_manifests(
    root: &Path,
    before: &SnapshotManifest,
    after: &SnapshotManifest,
) -> Result<Vec<FileDiff>> {
    use std::collections::BTreeSet;
    validate(before)?;
    validate(after)?;
    // Objects are published atomically under their hashes. A historical read
    // can run alongside a checkpoint or rewind without taking the writer lock.
    let state = checked_dir(root.join(".blackbox"))?;
    let objects = state.join("objects");
    let paths: BTreeSet<_> = before.entries.keys().chain(after.entries.keys()).collect();
    let mut changes = Vec::new();
    for path in paths {
        let old = before.entries.get(path);
        let new = after.entries.get(path);
        if old == new {
            continue;
        }
        let change = match (old, new) {
            (None, _) => ChangeKind::Added,
            (_, None) => ChangeKind::Deleted,
            _ => ChangeKind::Modified,
        };
        changes.push(FileDiff {
            path: path.clone(),
            change,
            before: old.cloned(),
            after: new.cloned(),
            patch: text_patch(&objects, path, old, new)?,
        });
    }
    Ok(changes)
}

fn text_patch(
    objects: &Path,
    path: &str,
    before: Option<&SnapshotEntry>,
    after: Option<&SnapshotEntry>,
) -> Result<Option<String>> {
    const MAX_TEXT_BYTES: u64 = 1024 * 1024;
    if let (Some(SnapshotEntry::File { hash: a, .. }), Some(SnapshotEntry::File { hash: b, .. })) =
        (before, after)
        && a == b
    {
        return Ok(None);
    }

    let read_text = |entry: Option<&SnapshotEntry>| -> Result<Option<String>> {
        match entry {
            None => Ok(Some(String::new())),
            Some(SnapshotEntry::File { hash, size, .. }) if *size <= MAX_TEXT_BYTES => {
                let mut bytes = Vec::new();
                read_blob(&checked_dir(objects.into())?, hash, *size, &mut bytes)?;
                Ok(if bytes.contains(&0) {
                    None
                } else {
                    String::from_utf8(bytes).ok()
                })
            }
            _ => Ok(None),
        }
    };
    let Some(old) = read_text(before)? else {
        return Ok(None);
    };
    let Some(new) = read_text(after)? else {
        return Ok(None);
    };
    if old == new {
        return Ok(None);
    }
    let old_name = before.map_or_else(|| "/dev/null".into(), |_| format!("a/{path}"));
    let new_name = after.map_or_else(|| "/dev/null".into(), |_| format!("b/{path}"));
    let diff = similar::TextDiff::configure()
        .timeout(std::time::Duration::from_millis(250))
        .diff_lines(&old, &new);
    Ok(Some(
        diff.unified_diff().header(&old_name, &new_name).to_string(),
    ))
}
