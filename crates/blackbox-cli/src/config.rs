//! `blackbox start` settings from `.blackbox/config.toml`.
//!
//! The file lives inside `.blackbox`, which snapshots never capture and
//! rewinds never touch, so restoring old project files cannot change these
//! settings. It is read once at start. Command-line flags override it, and
//! anything it leaves out takes the built-in default.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub const CONFIG_FILE: &str = "config.toml";

pub const DEFAULT_PORT: u16 = 8787;
pub const DEFAULT_OPENAI: &str = "https://api.openai.com";
pub const DEFAULT_ANTHROPIC: &str = "https://api.anthropic.com";
pub const DEFAULT_LLAMA: &str = "http://127.0.0.1:8080";
pub const DEFAULT_MEMORY_BUDGET_MIB: u64 = 512;
pub const MIN_MEMORY_BUDGET_MIB: u64 = 128;
pub const MAX_MEMORY_BUDGET_MIB: u64 = 1 << 20;
pub const MIN_STORAGE_QUOTA_MIB: u64 = blackbox_proxy::MIN_STORAGE_QUOTA >> 20;
pub const MAX_STORAGE_QUOTA_MIB: u64 = 1 << 24;

/// What the file may set. Unknown keys are an error, so a typo is not
/// silently ignored.
pub use blackbox_core::ConfigFile as File;
/// The settings `blackbox start` runs with.
pub use blackbox_core::RecorderSettings as Settings;
use blackbox_core::{GuardrailSettings, UpstreamUrls};

/// Overrides from the command line.
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub port: Option<u16>,
    pub memory_budget_mib: Option<u64>,
    pub redact: Option<bool>,
    pub storage_quota_mib: Option<u64>,
    pub openai: Option<String>,
    pub anthropic: Option<String>,
    pub llama: Option<String>,
}

impl Flags {
    /// The settings these flags set, named as in the file.
    pub fn names(&self) -> Vec<String> {
        [
            ("port", self.port.is_some()),
            ("memory_budget_mib", self.memory_budget_mib.is_some()),
            ("redact", self.redact.is_some()),
            ("storage_quota_mib", self.storage_quota_mib.is_some()),
            ("upstreams.openai", self.openai.is_some()),
            ("upstreams.anthropic", self.anthropic.is_some()),
            ("upstreams.llama", self.llama.is_some()),
        ]
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(name, _)| name.to_owned())
        .collect()
    }
}

pub fn path(project: &Path) -> PathBuf {
    project.join(".blackbox").join(CONFIG_FILE)
}

/// Read the project's config file, or an empty one if there is none.
pub fn load(project: &Path) -> Result<File> {
    load_revision(project).map(|(file, _)| file)
}

/// The revision of a missing file.
pub const ABSENT: &str = "absent";

/// The file and a revision naming its exact text: a BLAKE3 hash, or
/// [`ABSENT`] when there is no file.
pub fn load_revision(project: &Path) -> Result<(File, String)> {
    let path = path(project);
    let text = match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((File::default(), ABSENT.to_owned()));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
        Ok(meta) if !meta.is_file() => bail!("{} is not a regular file", path.display()),
        Ok(_) => std::fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?,
    };
    let revision = blake3::hash(text.as_bytes()).to_hex().to_string();
    let file = toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
    Ok((file, revision))
}

/// Flags win over the file, and the file over the defaults.
pub fn resolve(file: File, flags: Flags) -> Result<Settings> {
    let memory_budget_mib = flags
        .memory_budget_mib
        .or(file.memory_budget_mib)
        .unwrap_or(DEFAULT_MEMORY_BUDGET_MIB);
    if !(MIN_MEMORY_BUDGET_MIB..=MAX_MEMORY_BUDGET_MIB).contains(&memory_budget_mib) {
        bail!(
            "memory_budget_mib must be between {MIN_MEMORY_BUDGET_MIB} and {MAX_MEMORY_BUDGET_MIB}, not {memory_budget_mib}"
        );
    }
    let storage_quota_mib = flags.storage_quota_mib.or(file.storage_quota_mib);
    if let Some(quota) = storage_quota_mib
        && !(MIN_STORAGE_QUOTA_MIB..=MAX_STORAGE_QUOTA_MIB).contains(&quota)
    {
        bail!(
            "storage_quota_mib must be between {MIN_STORAGE_QUOTA_MIB} and {MAX_STORAGE_QUOTA_MIB}, not {quota}"
        );
    }
    let pick = |flag: Option<String>, file: Option<String>, default: &str| {
        flag.or(file).unwrap_or_else(|| default.to_owned())
    };
    Ok(Settings {
        port: flags.port.or(file.port).unwrap_or(DEFAULT_PORT),
        memory_budget_mib,
        redact: flags.redact.or(file.redact).unwrap_or(true),
        storage_quota_mib,
        upstreams: UpstreamUrls {
            openai: pick(flags.openai, file.upstreams.openai, DEFAULT_OPENAI),
            anthropic: pick(flags.anthropic, file.upstreams.anthropic, DEFAULT_ANTHROPIC),
            llama: pick(flags.llama, file.upstreams.llama, DEFAULT_LLAMA),
        },
        guardrails: GuardrailSettings {
            max_session_cents: file.guardrails.max_session_cents,
            max_daily_cents: file.guardrails.max_daily_cents,
            max_consecutive_errors: file.guardrails.max_consecutive_errors.unwrap_or(5),
        },
    })
}

/// Check a file the dashboard wants to save with the same rules as
/// `blackbox start`, plus: a fixed port, and upstreams that are http or
/// https URLs. Returns what is wrong, in words.
pub fn check(file: &File) -> std::result::Result<(), String> {
    if file.port == Some(0) {
        return Err("port must be from 1 to 65535".into());
    }
    let upstreams = [
        ("openai", &file.upstreams.openai),
        ("anthropic", &file.upstreams.anthropic),
        ("llama", &file.upstreams.llama),
    ];
    for (name, url) in upstreams {
        if let Some(url) = url
            && !blackbox_proxy::valid_upstream(url)
        {
            return Err(format!(
                "upstreams.{name} must be an http or https URL with no query or fragment"
            ));
        }
    }
    resolve(file.clone(), Flags::default())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Replace the project's config file. The write is atomic: a crash leaves
/// either the old file or the new one.
pub fn save(project: &Path, file: &File) -> Result<()> {
    let path = path(project);
    let dir = path.parent().expect("the file is inside .blackbox");
    let text = format!(
        "# Blackbox settings for `blackbox start`. Flags override them.\n# Written by Blackbox Studio.\n{}",
        toml::to_string(file)?
    );
    // Unique per write, so overlapping saves never share a temporary file.
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = dir.join(format!("{CONFIG_FILE}.{}.{n}.tmp", std::process::id()));
    std::fs::write(&temp, text).with_context(|| format!("could not write {}", temp.display()))?;
    std::fs::rename(&temp, &path).with_context(|| format!("could not replace {}", path.display()))
}

/// The settings as a complete config file, for `blackbox config`.
pub fn render(settings: &Settings) -> Result<String> {
    Ok(toml::to_string(settings)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_override_the_file_which_overrides_defaults() {
        let file: File = toml::from_str(
            "port = 9000\nmemory_budget_mib = 256\nredact = false\n[upstreams]\nllama = \"http://127.0.0.1:9999\"\n",
        )
        .unwrap();
        let flags = Flags {
            port: Some(9100),
            redact: Some(true),
            ..Default::default()
        };
        let settings = resolve(file, flags).unwrap();
        assert_eq!(settings.port, 9100);
        assert_eq!(settings.memory_budget_mib, 256);
        assert!(settings.redact);
        assert_eq!(settings.upstreams.llama, "http://127.0.0.1:9999");
        assert_eq!(settings.upstreams.anthropic, DEFAULT_ANTHROPIC);
        // The rendered settings read back as a config file with the same values.
        let again = resolve(
            toml::from_str(&render(&settings).unwrap()).unwrap(),
            Flags::default(),
        );
        assert_eq!(again.unwrap(), settings);
    }

    #[test]
    fn mistakes_are_errors_not_defaults() {
        assert!(toml::from_str::<File>("prot = 9000").is_err());
        assert!(toml::from_str::<File>("[upstreams]\nopenia = \"x\"").is_err());
        assert!(toml::from_str::<File>("port = \"9000\"").is_err());
        assert!(toml::from_str::<File>("port = 70000").is_err());
        let small = File {
            memory_budget_mib: Some(64),
            ..Default::default()
        };
        let error = resolve(small, Flags::default()).unwrap_err();
        assert!(error.to_string().contains("between 128"), "{error}");
    }

    #[test]
    fn a_missing_file_means_defaults_and_a_bad_one_names_itself() {
        let project = tempfile::tempdir().unwrap();
        let settings = resolve(load(project.path()).unwrap(), Flags::default()).unwrap();
        assert_eq!(settings.port, DEFAULT_PORT);
        assert!(settings.redact);
        std::fs::create_dir(project.path().join(".blackbox")).unwrap();
        std::fs::write(path(project.path()), "redact = maybe").unwrap();
        let error = format!("{:#}", load(project.path()).unwrap_err());
        assert!(error.contains("config.toml"), "{error}");
        std::fs::remove_file(path(project.path())).unwrap();
        std::fs::create_dir(path(project.path())).unwrap();
        assert!(load(project.path()).is_err());
    }

    #[test]
    fn a_storage_quota_is_optional_and_bounded() {
        let none = resolve(File::default(), Flags::default()).unwrap();
        assert_eq!(none.storage_quota_mib, None);
        let file: File = toml::from_str("storage_quota_mib = 2048\n").unwrap();
        assert_eq!(
            resolve(file.clone(), Flags::default())
                .unwrap()
                .storage_quota_mib,
            Some(2048)
        );
        let flags = Flags {
            storage_quota_mib: Some(100),
            ..Default::default()
        };
        assert_eq!(flags.names(), ["storage_quota_mib"]);
        assert_eq!(resolve(file, flags).unwrap().storage_quota_mib, Some(100));
        let small: File = toml::from_str("storage_quota_mib = 10\n").unwrap();
        assert!(check(&small).is_err());
    }
}
