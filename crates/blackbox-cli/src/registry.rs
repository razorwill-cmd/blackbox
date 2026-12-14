//! Global multi-project registry stored in `~/.config/blackbox/projects.json`.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use blackbox_core::ProjectEntry;

fn registry_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("blackbox").join("projects.json"));
    }
    let home = std::env::var("HOME").ok()?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("blackbox")
            .join("projects.json"),
    )
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn load_all() -> Vec<ProjectEntry> {
    let Some(path) = registry_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut entries: Vec<ProjectEntry> = serde_json::from_str(&text).unwrap_or_default();
    for entry in &mut entries {
        entry.running = entry.pid.is_some_and(crate::daemon::is_pid_alive);
        if !entry.running {
            entry.pid = None;
        }
    }
    entries.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then_with(|| b.last_seen_ms.cmp(&a.last_seen_ms))
    });
    entries
}

fn save_all(entries: &[ProjectEntry]) -> Result<()> {
    let Some(path) = registry_path() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(entries)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn register_running(project: &Path, port: u16, pid: u32) {
    let canonical = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let path_str = canonical.display().to_string();
    let name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path_str.clone());
    let mut entries = load_all();
    if let Some(existing) = entries.iter_mut().find(|e| e.path == path_str) {
        existing.name = name;
        existing.port = Some(port);
        existing.pid = Some(pid);
        existing.running = true;
        existing.last_seen_ms = now_ms();
    } else {
        entries.push(ProjectEntry {
            name,
            path: path_str,
            port: Some(port),
            pid: Some(pid),
            running: true,
            last_seen_ms: now_ms(),
        });
    }
    let _ = save_all(&entries);
}

pub fn mark_stopped(project: &Path) {
    let canonical = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let path_str = canonical.display().to_string();
    let mut entries = load_all();
    if let Some(existing) = entries.iter_mut().find(|e| e.path == path_str) {
        existing.pid = None;
        existing.running = false;
        existing.last_seen_ms = now_ms();
        let _ = save_all(&entries);
    }
}
