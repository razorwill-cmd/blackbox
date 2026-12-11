//! Project-local SQLite history and compressed, content-addressed workspace snapshots.
mod db;
mod exclude;
mod snapshot;

use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub use db::{NewRun, Store, StoreChange};
pub use exclude::{DEFAULT_EXCLUSIONS, IGNORE_FILE};
pub use snapshot::{GcReport, diff_manifests, restore_workspace, snapshot_workspace};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Migration(#[from] sqlx::migrate::MigrateError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Walk(#[from] ignore::Error),
    #[error("event {event_id} in session {session_id} has no snapshot")]
    NoSnapshot { session_id: i64, event_id: i64 },
    #[error("no recorded snapshot matches {0:?}")]
    UnknownSnapshot(String),
    #[error("snapshot prefix {0:?} matches more than one snapshot; add more characters")]
    AmbiguousSnapshot(String),
    #[error("invalid snapshot or workspace: {0}")]
    Invalid(String),
    #[error(transparent)]
    Worker(#[from] tokio::task::JoinError),
    #[error("the workspace changed since the restore was previewed")]
    WorkspaceChanged,
}

impl Error {
    pub fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::Database(sqlx::Error::RowNotFound) | Self::UnknownSnapshot(_)
        )
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Refuse symlinks at recorder-owned directory boundaries.
fn local_dir(path: PathBuf) -> Result<PathBuf> {
    match fs::create_dir(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    checked_dir(path)
}

fn checked_dir(path: PathBuf) -> Result<PathBuf> {
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err(Error::Invalid(format!(
            "expected directory: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn state_dir(root: &Path) -> Result<PathBuf> {
    local_dir(root.canonicalize()?.join(".blackbox"))
}

/// Advisory locks coordinate independent recorder processes. Contended locks
/// wait asynchronously, leaving blocking workers available to the lock holder.
async fn exclusive_lock(path: PathBuf) -> Result<fs::File> {
    let file = tokio::task::spawn_blocking(move || {
        fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
    })
    .await??;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await
            }
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests;
