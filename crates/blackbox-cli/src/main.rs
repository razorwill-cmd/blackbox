mod agent_hooks;
mod antigravity;
mod assets;
mod config;
mod config_api;
mod daemon;
mod recorder;
mod registry;
mod run;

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
    /// Receive an Antigravity lifecycle hook. Intended for Antigravity itself.
    #[command(hide = true)]
    AntigravityHook,
    /// Receive lifecycle metadata from an installed coding-agent hook.
    #[command(hide = true)]
    AgentHook {
        #[arg(value_enum)]
        agent: agent_hooks::Agent,
    },
    /// Install automatic activity hooks for Codex, Claude Code, Gemini CLI, and Antigravity.
    ConnectAgents,
    /// Connect Antigravity lifecycle hooks to running project dashboards.
    ConnectAntigravity,
    /// Show whether a Blackbox recorder is running for this project.
    Status {
        #[arg(long, default_value = ".")]
        project: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Stop the running Blackbox recorder for this project.
    Stop {
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Manage a systemd `--user` background service for this project.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// List all Blackbox projects registered on this machine.
    Projects {
        #[arg(long)]
        json: bool,
    },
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
    /// Launch a coding agent with a recorder in front of it.
    ///
    /// Takes a checkpoint, starts a recorder on a free port (or uses one
    /// already serving this project with --attach), then runs the program in
    /// the project directory with your terminal. Prints what this run records
    /// to stderr, and exits with the program's exit code. The program and its
    /// arguments are passed as given, never through a shell; arguments are not
    /// stored. Logs go to .blackbox/run.log.
    #[command(arg_required_else_help = true)]
    Run {
        #[arg(long, default_value = ".")]
        project: PathBuf,
        /// What to set up for the agent [default: claude for a program named
        /// claude, otherwise generic]
        #[arg(long, value_enum)]
        agent: Option<run::Agent>,
        /// Record through the recorder already listening on this port. It
        /// must accept this project's API token and record this project.
        #[arg(long, value_name = "PORT", conflicts_with = "port")]
        attach: Option<u16>,
        /// Port for the run's own recorder [default: any free port]
        #[arg(long)]
        port: Option<u16>,
        /// The program and its arguments, after --
        #[arg(last = true, required = true, value_name = "PROGRAM")]
        command: Vec<std::ffi::OsString>,
    },
    /// List agents launched with `blackbox run`, newest first.
    Runs {
        #[arg(long, default_value = ".")]
        project: PathBuf,
        /// How many to list
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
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

#[derive(clap::Subcommand)]
enum ServiceAction {
    /// Install and start a systemd `--user` service for this project.
    Install {
        #[arg(long, default_value = ".")]
        project: PathBuf,
        #[arg(long, default_value_t = config::DEFAULT_PORT)]
        port: u16,
    },
    /// Stop and remove the systemd `--user` service for this project.
    Uninstall {
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let command = Cli::parse().command;
    if let Command::Run {
        project,
        agent,
        attach,
        port,
        command,
    } = command
    {
        let code = run::run(run::RunArgs {
            project,
            agent,
            attach,
            port,
            command,
        })
        .await?;
        std::process::exit(code);
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    match command {
        Command::AntigravityHook => {
            antigravity::hook().await;
        }
        Command::AgentHook { agent } => agent_hooks::hook(agent).await,
        Command::ConnectAgents => {
            let mut failures = 0;
            for (name, result) in agent_hooks::install_all() {
                match result {
                    Ok(path) => println!("{name}: connected in {}", path.display()),
                    Err(error) => {
                        failures += 1;
                        eprintln!("{name}: could not install hooks: {error:#}");
                    }
                }
            }
            println!(
                "Codex requires hook review and trust in /hooks. Restart running agents to load new hooks."
            );
            if failures != 0 {
                anyhow::bail!("{failures} agent integrations could not be installed");
            }
        }
        Command::ConnectAntigravity => {
            let path = antigravity::install()?;
            println!("Antigravity hooks connected in {}", path.display());
            println!("Restart Antigravity to load the hooks.");
        }
        Command::Run { .. } => unreachable!("handled above"),
        Command::Runs {
            project,
            limit,
            json,
        } => {
            let store = blackbox_store::Store::open_existing(&project)
                .await
                .with_context(|| format!("opening the recording in {}", project.display()))?;
            let runs = store.runs_page(None, limit.clamp(1, 500)).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&runs)?);
            } else if runs.is_empty() {
                println!("No runs yet. Start one with: blackbox run -- <program>");
            } else {
                for run in runs {
                    let ended = match (run.outcome, run.exit_code, run.signal) {
                        (Some(blackbox_core::RunOutcome::Exited), Some(code), _) => {
                            format!("exited {code}")
                        }
                        (Some(blackbox_core::RunOutcome::Signaled), _, Some(signal)) => {
                            format!("signal {signal}")
                        }
                        (Some(blackbox_core::RunOutcome::FailedToStart), _, _) => {
                            "failed to start".into()
                        }
                        _ => "running or interrupted".into(),
                    };
                    let took = run
                        .ended_at_ms
                        .map(|end| format!("{:.1}s", (end - run.started_at_ms) as f64 / 1000.0))
                        .unwrap_or_else(|| "—".into());
                    let session = run.session_id.map_or("—".into(), |id| format!("#{id}"));
                    println!(
                        "#{:<5} {:<10} {:<16} {:<24} {:>8}  session {session}  {}",
                        run.id, run.adapter, run.program, ended, took, run.uid
                    );
                }
            }
        }
        Command::Config { project } => {
            let settings = config::resolve(config::load(&project)?, config::Flags::default())?;
            print!("{}", config::render(&settings)?);
        }
        Command::Status { project, json } => {
            let st = daemon::status(&project).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&st)?);
            } else if st.running {
                println!(
                    "Blackbox is running for {} (PID {}, port {}, healthy: {})",
                    st.project,
                    st.pid.map_or("unknown".into(), |p| p.to_string()),
                    st.port.map_or("unknown".into(), |p| p.to_string()),
                    if st.healthy { "yes" } else { "no" }
                );
            } else {
                println!("Blackbox is not running for {}.", st.project);
            }
        }
        Command::Stop { project } => {
            if daemon::stop(&project)? {
                println!("Stopped Blackbox recorder for {}.", project.display());
            } else {
                println!(
                    "No running Blackbox recorder found for {}.",
                    project.display()
                );
            }
        }
        Command::Service { action } => match action {
            ServiceAction::Install { project, port } => {
                println!("{}", daemon::install_service(&project, port)?);
            }
            ServiceAction::Uninstall { project } => {
                println!("{}", daemon::uninstall_service(&project)?);
            }
        },
        Command::Projects { json } => {
            let entries = registry::load_all();
            if json {
                println!("{}", serde_json::to_string_pretty(&entries)?);
            } else if entries.is_empty() {
                println!("No Blackbox projects registered yet.");
            } else {
                for entry in entries {
                    let state = if entry.running { "running" } else { "stopped" };
                    let port = entry
                        .port
                        .map_or("—".into(), |p| format!("http://127.0.0.1:{p}"));
                    println!(
                        "{:<22} {:<8} {:<24} {}",
                        entry.name, state, port, entry.path
                    );
                }
            }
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
            let serving = recorder::serve(&project, flags, settings, port, "Proxy").await?;
            let pid = std::process::id();
            if let Err(error) = daemon::write_pid(&project, pid) {
                tracing::warn!(%error, "could not write server.pid");
            }
            registry::register_running(&project, serving.address.port(), pid);
            if let Err(error) = antigravity::publish_dashboard(&project, serving.address.port()) {
                tracing::warn!(%error, "could not publish dashboard port for agent hooks");
            }
            tracing::info!(address = %serving.address, session_id = serving.session.id, "Blackbox proxy listening");
            // The link signs the browser in; keep it out of shared logs.
            println!("Dashboard: {}", serving.dashboard());
            let run_result = serving.until_interrupted().await;
            daemon::clear_pid(&project);
            registry::mark_stopped(&project);
            run_result?;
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
