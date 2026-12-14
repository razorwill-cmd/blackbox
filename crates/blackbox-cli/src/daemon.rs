//! Daemon lifecycle helpers: PID file, `status`, `stop`, and systemd `--user` service management.
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::Serialize;

const PID_FILE: &str = "server.pid";
const PORT_FILE: &str = "dashboard-port";

pub fn pid_path(project: &Path) -> PathBuf {
    project.join(".blackbox").join(PID_FILE)
}

pub fn write_pid(project: &Path, pid: u32) -> Result<()> {
    let path = pid_path(project);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, format!("{pid}\n"))
        .with_context(|| format!("could not write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn clear_pid(project: &Path) {
    let _ = std::fs::remove_file(pid_path(project));
}

pub fn read_pid(project: &Path) -> Option<u32> {
    std::fs::read_to_string(pid_path(project))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub fn read_port(project: &Path) -> Option<u16> {
    std::fs::read_to_string(project.join(".blackbox").join(PORT_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub fn is_pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[derive(Serialize)]
pub struct DaemonStatus {
    pub project: String,
    pub running: bool,
    pub healthy: bool,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub url: Option<String>,
}

pub async fn status(project: &Path) -> DaemonStatus {
    let canonical = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let pid = read_pid(&canonical).filter(|&p| is_pid_alive(p));
    let port = read_port(&canonical);
    let healthy = match port {
        Some(p) => {
            reqwest::Client::builder()
                .timeout(Duration::from_millis(800))
                .build()
                .ok()
                .is_some_and(|_| true)
                && probe_health(p).await
        }
        None => false,
    };
    let running = pid.is_some() || healthy;
    DaemonStatus {
        project: canonical.display().to_string(),
        running,
        healthy,
        pid,
        port,
        url: port.map(|p| format!("http://127.0.0.1:{p}")),
    }
}

async fn probe_health(port: u16) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(800))
        .build()
    else {
        return false;
    };
    client
        .get(format!("http://127.0.0.1:{port}/api/health"))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

pub fn stop(project: &Path) -> Result<bool> {
    let canonical = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let Some(pid) = read_pid(&canonical) else {
        return Ok(false);
    };
    if !is_pid_alive(pid) {
        clear_pid(&canonical);
        crate::registry::mark_stopped(&canonical);
        return Ok(false);
    }
    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .context("could not send SIGTERM to blackbox server")?;
        if !status.success() {
            bail!("failed to stop PID {pid}");
        }
        for _ in 0..50 {
            if !is_pid_alive(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        clear_pid(&canonical);
        crate::registry::mark_stopped(&canonical);
        Ok(true)
    }
    #[cfg(not(unix))]
    {
        bail!("stopping by PID is only supported on Unix systems")
    }
}

fn service_slug(project: &Path) -> String {
    let raw = project
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "default".into());
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "default".into()
    } else {
        trimmed.to_owned()
    }
}

fn unit_path(project: &Path) -> Result<(String, PathBuf)> {
    let home = std::env::var("HOME").context("HOME environment variable is not set")?;
    let name = format!("blackbox-{}.service", service_slug(project));
    let dir = PathBuf::from(home).join(".config/systemd/user");
    Ok((name.clone(), dir.join(name)))
}

pub fn install_service(project: &Path, port: u16) -> Result<String> {
    let canonical = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let exe = std::env::current_exe().context("could not determine blackbox binary path")?;
    let (unit_name, path) = unit_path(&canonical)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let unit = format!(
        "[Unit]\nDescription=Blackbox flight recorder ({name})\nAfter=network.target\n\n[Service]\nType=simple\nExecStart={exe} start --project \"{proj}\" --port {port}\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n",
        name = service_slug(&canonical),
        exe = exe.display(),
        proj = canonical.display(),
        port = port,
    );
    std::fs::write(&path, unit).with_context(|| format!("could not write {}", path.display()))?;
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status();
    let _ = Command::new("systemctl")
        .args(["--user", "enable", "--now", &unit_name])
        .status();
    Ok(format!(
        "Installed and started {unit_name} ({})",
        path.display()
    ))
}

pub fn uninstall_service(project: &Path) -> Result<String> {
    let canonical = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let (unit_name, path) = unit_path(&canonical)?;
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "--now", &unit_name])
        .status();
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status();
    Ok(format!("Removed {unit_name}"))
}
