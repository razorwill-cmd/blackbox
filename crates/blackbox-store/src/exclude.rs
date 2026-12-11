//! Paths Blackbox never captures or restores: built-in secret-file defaults
//! plus the project's root `.blackboxignore` (gitignore syntax).
//!
//! An excluded path is protected, not absent: snapshots never read it, and a
//! rewind neither writes, replaces nor deletes it. Blackbox therefore cannot
//! recover excluded files. `.git` and `.blackbox` are reserved separately and
//! no pattern can bring them back into scope.
use std::{fs, io, path::Path};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use blackbox_core::ExclusionStatus;

use crate::{Error, Result};

/// The project-root file that adds or negates exclusions.
pub const IGNORE_FILE: &str = ".blackboxignore";

/// Common credential files, excluded unless `.blackboxignore` negates them
/// (for example `!fixtures/test.pem`). This is not a secret detector.
pub const DEFAULT_EXCLUSIONS: &[&str] = &[
    ".env",
    ".env.*",
    "!.env.example",
    "!.env.sample",
    "!.env.template",
    ".ssh/",
    ".aws/",
    ".gnupg/",
    ".netrc",
    ".pypirc",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "id_rsa",
    "id_ecdsa",
    "id_ed25519",
    "credentials.json",
    "secrets.json",
];

/// Build the active policy. An unreadable or invalid `.blackboxignore` is an
/// error, so a typo never silently captures files the user meant to exclude.
pub(crate) fn policy(root: &Path) -> Result<Gitignore> {
    let mut builder = GitignoreBuilder::new(root);
    for line in DEFAULT_EXCLUSIONS {
        builder
            .add_line(None, line)
            .map_err(|e| Error::Invalid(format!("built-in exclusion {line}: {e}")))?;
    }
    let path = root.join(IGNORE_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {
            if let Some(error) = builder.add(&path) {
                return Err(Error::Invalid(format!("{IGNORE_FILE}: {error}")));
            }
        }
        Ok(_) => {
            return Err(Error::Invalid(format!(
                "{IGNORE_FILE} must be a regular file, not a link or directory"
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    builder
        .build()
        .map_err(|e| Error::Invalid(format!("{IGNORE_FILE}: {e}")))
}

/// Whether a project-relative path, or any of its parent directories, is excluded.
pub(crate) fn excluded(policy: &Gitignore, relative: &Path, is_dir: bool) -> bool {
    !relative.as_os_str().is_empty()
        && policy
            .matched_path_or_any_parents(relative, is_dir)
            .is_ignore()
}

/// The exclusions in effect for `root`, for display. An unusable
/// `.blackboxignore` is reported in `error` rather than failing.
pub fn status(root: &Path) -> ExclusionStatus {
    let mut status = ExclusionStatus {
        defaults: DEFAULT_EXCLUSIONS.iter().map(|s| (*s).to_owned()).collect(),
        ..ExclusionStatus::default()
    };
    let path = root.join(IGNORE_FILE);
    status.ignore_file = fs::symlink_metadata(&path).is_ok();
    if status.ignore_file {
        match fs::read_to_string(&path) {
            Ok(text) => {
                status.rules = text
                    .lines()
                    .map(str::trim_end)
                    .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
                    .take(500)
                    .map(str::to_owned)
                    .collect();
            }
            Err(e) => status.error = Some(e.to_string()),
        }
    }
    if status.error.is_none()
        && let Err(e) = policy(root)
    {
        status.error = Some(e.to_string());
    }
    status
}
