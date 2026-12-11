mod assets;
mod config;
mod config_api;

use std::path::PathBuf;

use anyhow::{Context, Result};
use blackbox_mcp::{
    Blackbox,
    sdk::{ServiceExt, service::QuitReason, transport::stdio},
};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "blackbox",
    version,
    about = "Time-travel flight recorder for coding agents"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the loopback recording proxy and history API.
    ///
    /// Settings come from these flags, then `.blackbox/config.toml`, then the
    /// built-in defaults. `blackbox config` shows the result.
    Start {
        /// Loopback port [default: 8787]
        #[arg(long)]
        port: Option<u16>,
        #[arg(long, default_value = ".")]
        project: PathBuf,
        /// [default: https://api.openai.com]
        #[arg(long, value_name = "URL")]
        openai_upstream: Option<String>,
        /// [default: https://api.anthropic.com]
        #[arg(long, value_name = "URL")]
        anthropic_upstream: Option<String>,
        /// [default: http://127.0.0.1:8080]
        #[arg(long, value_name = "URL")]
        llama_upstream: Option<String>,
        /// Memory the recorder may hold for bodies across all exchanges, in MiB
        /// (minimum 128). Past it, recordings are replaced by placeholders and
        /// inference uploads get 503; traffic is never slowed [default: 512]
        #[arg(long, value_name = "MIB")]
        memory_budget: Option<u64>,
        /// Stored history (.blackbox's database and files) past which request
        /// and response bodies are stored as size placeholders, in MiB
        /// (minimum 64). Checkpoints and token usage are still recorded
        /// [default: no quota]
        #[arg(long, value_name = "MIB")]
        storage_quota: Option<u64>,
        /// Store request and response bodies exactly as sent. By default,
        /// known credential formats are replaced with [REDACTED] before storage.
        #[arg(long, conflicts_with = "redact")]
        no_redact: bool,
        /// Mask credentials even if the config file turns masking off.
        #[arg(long)]
        redact: bool,
    },
    /// Print the settings `blackbox start` would use, as a config file.
    Config {
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Serve the project's checkpoints over MCP on stdin and stdout.
    Mcp {
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Restore an event's checkpoint after saving the current workspace.
    Rewind {
        session_id: i64,
        event_id: i64,
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Delete stored file contents that no snapshot uses anymore.
    Gc {
        /// Also forget captures older than this many days that no timeline event uses,
        /// including pre-rewind safety snapshots. Timeline checkpoints are always kept.
        #[arg(long, value_name = "DAYS")]
        prune_older_than: Option<u32>,
        /// Report what would be removed without deleting anything.
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Restore a snapshot by hash or unique prefix, such as the safety hash printed by rewind.
    Restore {
        snapshot_id: String,
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    match Cli::parse().command {
        Command::Config { project } => {
            let settings = config::resolve(config::load(&project)?, config::Flags::default())?;
            print!("{}", config::render(&settings)?);
        }
        Command::Start {
            port,
            project,
            openai_upstream,
            anthropic_upstream,
            llama_upstream,
            memory_budget,
            storage_quota,
            no_redact,
            redact,
        } => {
            let flags = config::Flags {
                port,
                memory_budget_mib: memory_budget,
                redact: (redact || no_redact).then_some(redact),
                storage_quota_mib: storage_quota,
                openai: openai_upstream,
                anthropic: anthropic_upstream,
                llama: llama_upstream,
            };
            let settings = config::resolve(config::load(&project)?, flags.clone())?;
            let port = settings.port;
            let proxy = blackbox_proxy::RecordingProxy::new(blackbox_proxy::Upstreams {
                openai: &settings.upstreams.openai,
                anthropic: &settings.upstreams.anthropic,
                llama: &settings.upstreams.llama,
            })?
            .with_memory_budget(settings.memory_budget_mib << 20);
            let proxy = match settings.storage_quota_mib {
                Some(mib) => proxy.with_storage_quota(mib << 20),
                None => proxy,
            };
            let listener =
                tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            let proxy = proxy.with_listen_address(listener.local_addr()?);
            let proxy = match std::env::current_exe() {
                Ok(path) => proxy.with_executable(path.display().to_string()),
                Err(_) => proxy,
            };
            let proxy = if settings.redact {
                proxy
            } else {
                tracing::warn!("credential masking is off; bodies are stored exactly as sent");
                proxy.without_redaction()
            };
            let store = blackbox_store::Store::open(&project).await?;
            let token = blackbox_proxy::ApiToken::load_or_create(&project)
                .context("could not read or create the API token")?;
            let (session, branch) = store.create_session("Proxy").await?;
            let app = proxy
                .router(store, &branch, token.clone())
                .merge(config_api::routes(
                    config_api::ConfigState {
                        project: project.clone(),
                        flags,
                        running: settings.clone(),
                        lock: Default::default(),
                    },
                    token.clone(),
                ))
                .fallback(axum::routing::get(assets::serve));
            let address = listener.local_addr()?;
            tracing::info!(%address, session_id = session.id, "Blackbox proxy listening");
            // The link signs the browser in; keep it out of shared logs.
            println!("Dashboard: http://{address}/auth?token={}", token.as_str());
            let result = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await;
            proxy.finish().await;
            result?;
        }
        Command::Rewind {
            session_id,
            event_id,
            project,
        } => {
            let store = blackbox_store::Store::open_existing(&project)
                .await
                .with_context(|| format!("opening the recording in {}", project.display()))?;
            let (snapshot_id, safety) = store
                .rewind_with_safety(session_id, event_id)
                .await
                .with_context(|| format!("restoring event {event_id} in session {session_id}"))?;
            println!("Restored snapshot {snapshot_id} for session {session_id}, event {event_id}.");
            println!("pre_rewind_safety {}", safety.snapshot_id);
        }
        Command::Gc {
            prune_older_than,
            dry_run,
            project,
        } => {
            let store = blackbox_store::Store::open_existing(&project)
                .await
                .with_context(|| format!("opening the recording in {}", project.display()))?;
            let cutoff = match prune_older_than {
                Some(days) => {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
                    Some(now.as_millis() as i64 - i64::from(days) * 86_400_000)
                }
                None => None,
            };
            let report = store
                .collect_garbage(cutoff, dry_run)
                .await
                .context("collecting unused snapshot data")?;
            let verb = if dry_run { "Would remove" } else { "Removed" };
            println!(
                "{verb} {} captures, {} snapshots, and {} stored objects ({} bytes).",
                report.captures_removed,
                report.snapshots_removed,
                report.objects_removed,
                report.bytes_freed
            );
        }
        Command::Restore {
            snapshot_id,
            project,
        } => {
            let store = blackbox_store::Store::open_existing(&project)
                .await
                .with_context(|| format!("opening the recording in {}", project.display()))?;
            let snapshot_id = match store.resolve_snapshot(&snapshot_id).await {
                Err(blackbox_store::Error::UnknownSnapshot(_)) => {
                    anyhow::bail!(
                        "no snapshot {snapshot_id} is recorded in {}",
                        project.display()
                    )
                }
                result => result?,
            };
            let manifest = store
                .load_snapshot(&snapshot_id)
                .await
                .with_context(|| format!("loading snapshot {snapshot_id}"))?;
            let safety = store
                .restore_workspace(&manifest, None)
                .await
                .with_context(|| format!("restoring snapshot {snapshot_id}"))?;
            println!("Restored snapshot {snapshot_id}.");
            println!("pre_rewind_safety {}", safety.snapshot_id);
        }
        Command::Mcp { project } => {
            let server = Blackbox::open(&project)
                .await
                .with_context(|| format!("opening Blackbox project {}", project.display()))?;
            tracing::info!(project = %project.display(), "starting Blackbox MCP server");
            let service = server
                .serve(stdio())
                .await
                .context("initializing MCP over stdio")?;
            if let QuitReason::JoinError(error) = service.waiting().await? {
                return Err(error).context("MCP service task failed");
            }
        }
    }
    Ok(())
}
