//! `blackbox run`: launch an agent with a recorder in front of it.
//!
//! The agent gets the user's terminal directly, so it behaves exactly as it
//! would without Blackbox; its output is not recorded. Blackbox takes a
//! checkpoint before launch, records the run and its capability report, passes
//! stop requests on to the agent, and exits with the agent's status.
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::ExitStatus,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use blackbox_core::{
    Capability, CapabilityState, RecorderMode, RecorderStatus, RunCapabilities, RunOutcome,
};
use blackbox_proxy::ApiToken;
use blackbox_store::{NewRun, Store};

use crate::{config, recorder};

/// Which agent is being launched, for what Blackbox can set up for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Agent {
    /// Any program. Its process is supervised; its provider is not changed.
    Generic,
    /// Claude Code: its Anthropic traffic is sent through the recorder.
    Claude,
}

impl Agent {
    fn name(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Claude => "claude",
        }
    }
}

pub struct RunArgs {
    pub project: PathBuf,
    pub agent: Option<Agent>,
    pub attach: Option<u16>,
    pub port: Option<u16>,
    pub command: Vec<OsString>,
}

/// Settings that point Claude Code at a provider of its own; with any of
/// them set, Blackbox leaves the provider alone rather than reroute it.
const CLAUDE_PROVIDER_VARIABLES: [&str; 4] = [
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

/// Where the recording goes: a recorder started for this run, or one that
/// was already serving this project.
enum Target {
    Owned(Box<recorder::Serving>),
    Attached { port: u16, status: RecorderStatus },
}

impl Target {
    fn port(&self) -> u16 {
        match self {
            Self::Owned(serving) => serving.address.port(),
            Self::Attached { port, .. } => *port,
        }
    }

    fn session_branch(&self) -> (i64, i64) {
        match self {
            Self::Owned(serving) => (serving.session.id, serving.branch.id),
            Self::Attached { status, .. } => (status.session_id, status.branch_id),
        }
    }
}

/// Launch the command and return the exit code Blackbox should exit with.
pub async fn run(args: RunArgs) -> Result<i32> {
    let Some((program, arguments)) = args.command.split_first() else {
        bail!("name the program to run after --, as in: blackbox run -- claude");
    };
    let project = std::fs::canonicalize(&args.project)
        .with_context(|| format!("project {} not found", args.project.display()))?;
    if !project.is_dir() {
        bail!("project {} is not a directory", project.display());
    }
    let program = resolve_program(program)?;
    let label = Path::new(&program)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.to_string_lossy().into_owned());
    let agent = args.agent.unwrap_or_else(|| detect(&label));
    // Creates .blackbox, and with it the token an attached recorder checks.
    let store = Store::open(&project).await?;

    let target = match args.attach {
        Some(port) => attach(&project, port).await?,
        None => {
            let flags = config::Flags {
                port: args.port,
                ..Default::default()
            };
            let settings = config::resolve(config::load(&project)?, flags.clone())?;
            let serving = recorder::serve(
                &project,
                flags,
                settings,
                args.port.unwrap_or(0),
                &format!("Run · {label}"),
            )
            .await?;
            Target::Owned(Box::new(serving))
        }
    };
    log_to_file(&project);
    let (session_id, branch_id) = target.session_branch();

    let (environment, capabilities) = plan(agent, &target);
    let (_, checkpoint) = match store.checkpoint(session_id, branch_id, "run_start").await {
        Ok(taken) => taken,
        Err(error) => {
            stop(target).await;
            return Err(error).context(
                "could not take the checkpoint before launch, so the agent was not started",
            );
        }
    };
    let uid = new_uid()?;
    let record = store
        .insert_run(NewRun {
            uid: &uid,
            session_id,
            recorder: match target {
                Target::Owned(_) => RecorderMode::Owned,
                Target::Attached { .. } => RecorderMode::Attached,
            },
            adapter: agent.name(),
            program: &label,
            argument_count: u32::try_from(arguments.len()).unwrap_or(u32::MAX),
            capabilities: &capabilities,
            checkpoint_event_id: Some(checkpoint.id),
        })
        .await?;
    report(&target, &uid, agent, &label, checkpoint.id, &capabilities);

    let signals = Signals::install()?;
    let mut command = tokio::process::Command::new(&program);
    command
        .args(arguments)
        .current_dir(&project)
        .envs(environment);
    let code = match command.spawn() {
        Err(error) => {
            let code = match error.kind() {
                std::io::ErrorKind::NotFound => 127,
                _ => 126,
            };
            eprintln!("blackbox: could not start {label}: {error}");
            store
                .finish_run(record.id, RunOutcome::FailedToStart, None, None)
                .await?;
            code
        }
        Ok(mut child) => {
            if let Some(pid) = child.id() {
                store.set_run_pid(record.id, pid).await?;
            }
            let status = signals.wait(&mut child).await?;
            let (outcome, exit_code, signal, code) = describe(status);
            store
                .finish_run(record.id, outcome, exit_code, signal)
                .await?;
            code
        }
    };
    stop(target).await;
    Ok(code)
}

/// A relative path with a directory part is relative to where Blackbox was
/// started, not to the project the agent runs in.
fn resolve_program(program: &OsStr) -> Result<OsString> {
    let path = Path::new(program);
    if path.is_relative() && path.components().count() > 1 {
        return Ok(std::env::current_dir()?.join(path).into_os_string());
    }
    Ok(program.to_owned())
}

fn detect(label: &str) -> Agent {
    let stem = label.strip_suffix(".exe").unwrap_or(label);
    if stem == "claude" {
        Agent::Claude
    } else {
        Agent::Generic
    }
}

/// Use a recorder already serving this project. Its API token proves it
/// records into this project's history; its own report must name the same
/// directory.
async fn attach(project: &Path, port: u16) -> Result<Target> {
    let token = ApiToken::load_or_create(project).context("could not read the API token")?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let response = client
        .get(format!("http://127.0.0.1:{port}/api/recorder"))
        .bearer_auth(token.as_str())
        .send()
        .await
        .with_context(|| format!("no Blackbox recorder answered on 127.0.0.1:{port}"))?;
    match response.status() {
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => bail!(
            "the recorder on port {port} refused this project's API token, so it records another project"
        ),
        status if !status.is_success() => {
            bail!("port {port} did not answer like a Blackbox recorder (HTTP {status})")
        }
        _ => {}
    }
    let status: RecorderStatus = response
        .json()
        .await
        .with_context(|| format!("port {port} did not answer like a Blackbox recorder"))?;
    let theirs = std::fs::canonicalize(&status.project).ok();
    if theirs.as_deref() != Some(project) {
        bail!(
            "the recorder on port {port} records {}, not {}",
            status.project,
            project.display()
        );
    }
    Ok(Target::Attached { port, status })
}

/// The agent's extra environment and what the run will record.
fn plan(agent: Agent, target: &Target) -> (Vec<(String, String)>, RunCapabilities) {
    let port = target.port();
    let shared = match target {
        Target::Owned(_) => "",
        Target::Attached { .. } => {
            "; the session is shared, so traffic from other clients of this recorder is mixed in"
        }
    };
    let upstream = match target {
        Target::Owned(serving) => format!("to {}", serving.settings.upstreams.anthropic),
        Target::Attached { .. } => "to that recorder's Anthropic upstream".to_owned(),
    };
    let terminal_output = Capability {
        state: CapabilityState::Disabled,
        detail: "the agent uses your terminal directly; its output is not recorded".into(),
    };
    let workspace_observation = Capability {
        state: CapabilityState::Unavailable,
        detail: "no file watcher yet; changes appear when checkpoints compare the files".into(),
    };
    // A base URL that names the upstream the recorder forwards to already is
    // not a provider of its own: recording keeps the same destination.
    let same_upstream = |value: &OsStr| match target {
        Target::Owned(serving) => {
            value.to_str().map(|v| v.trim_end_matches('/'))
                == Some(serving.settings.upstreams.anthropic.trim_end_matches('/'))
        }
        Target::Attached { .. } => false,
    };
    let preset = CLAUDE_PROVIDER_VARIABLES.iter().find(|name| {
        std::env::var_os(name).is_some_and(|value| {
            !value.is_empty() && !(**name == "ANTHROPIC_BASE_URL" && same_upstream(&value))
        })
    });
    match (agent, preset) {
        (Agent::Claude, None) => {
            let base = format!("http://127.0.0.1:{port}/anthropic");
            let capabilities = RunCapabilities {
                provider_traffic: Capability {
                    state: CapabilityState::Configured,
                    detail: format!(
                        "ANTHROPIC_BASE_URL={base} for this agent only; requests continue {upstream}{shared}"
                    ),
                },
                tool_lifecycle: Capability {
                    state: CapabilityState::Inferred,
                    detail: "from the tool calls in recorded model traffic; Blackbox does not see tools run".into(),
                },
                terminal_output,
                workspace_observation,
                recovery_checkpoints: Capability {
                    state: CapabilityState::Automatic,
                    detail: "before launch, and before each model request that offers tools".into(),
                },
            };
            (vec![("ANTHROPIC_BASE_URL".into(), base)], capabilities)
        }
        (agent, preset) => {
            let provider_traffic = Capability {
                state: CapabilityState::NotConfigured,
                detail: match (agent, preset) {
                    (Agent::Claude, Some(name)) => format!(
                        "{name} is already set, so Claude Code keeps its own provider and Blackbox does not see its traffic"
                    ),
                    _ => format!(
                        "the generic adapter leaves the agent's settings alone; to record its model traffic, point it at http://127.0.0.1:{port}/openai/v1, /anthropic or /llama/v1"
                    ),
                },
            };
            let capabilities = RunCapabilities {
                provider_traffic,
                tool_lifecycle: Capability {
                    state: CapabilityState::Unavailable,
                    detail: "no supported hooks for this adapter".into(),
                },
                terminal_output,
                workspace_observation,
                recovery_checkpoints: Capability {
                    state: CapabilityState::Manual,
                    detail: "one before launch; more from Studio or the MCP server".into(),
                },
            };
            (Vec::new(), capabilities)
        }
    }
}

/// Printed to stderr so that the agent keeps stdout to itself.
fn report(
    target: &Target,
    uid: &str,
    agent: Agent,
    label: &str,
    checkpoint: i64,
    capabilities: &RunCapabilities,
) {
    let (session, _) = target.session_branch();
    let recorder = match target {
        Target::Owned(serving) => format!("http://{} (started for this run)", serving.address),
        Target::Attached { port, .. } => format!("http://127.0.0.1:{port} (already running)"),
    };
    let mut lines = vec![
        format!(
            "Blackbox run {uid}: {label} with the {} adapter",
            agent.name()
        ),
        format!("  {:<22}{recorder}, session #{session}", "Recorder"),
        format!(
            "  {:<22}event #{checkpoint}, taken before launch",
            "Checkpoint"
        ),
    ];
    for (name, capability) in [
        ("Provider traffic", &capabilities.provider_traffic),
        ("Tool lifecycle", &capabilities.tool_lifecycle),
        ("Terminal output", &capabilities.terminal_output),
        ("Workspace changes", &capabilities.workspace_observation),
        ("Recovery checkpoints", &capabilities.recovery_checkpoints),
    ] {
        let state = serde_json::to_value(capability.state)
            .ok()
            .and_then(|value| value.as_str().map(|s| s.replace('_', " ")))
            .unwrap_or_default();
        lines.push(format!("  {name:<22}{state:<16}{}", capability.detail));
    }
    if let Target::Owned(serving) = target {
        lines.push(format!("  {:<22}{}", "Dashboard", serving.dashboard()));
    }
    eprintln!("{}\n", lines.join("\n"));
}

async fn stop(target: Target) {
    if let Target::Owned(serving) = target
        && let Err(error) = serving.shutdown(Duration::from_secs(5)).await
    {
        tracing::warn!(%error, "the recorder did not stop cleanly");
    }
}

fn new_uid() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("no random source: {error}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Logs would draw over the agent's screen, so they go to `.blackbox/run.log`.
fn log_to_file(project: &Path) {
    let path = project.join(".blackbox").join("run.log");
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = tracing_subscriber::fmt()
            .with_writer(std::sync::Mutex::new(file))
            .with_ansi(false)
            .try_init();
    }
}

/// The run's outcome and the code Blackbox exits with: the agent's own, or
/// 128 plus the signal that ended it, as shells report it.
fn describe(status: ExitStatus) -> (RunOutcome, Option<i32>, Option<i32>, i32) {
    if let Some(code) = status.code() {
        return (RunOutcome::Exited, Some(code), None, code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return (RunOutcome::Signaled, None, Some(signal), 128 + signal);
        }
    }
    (RunOutcome::Exited, None, None, 1)
}

/// While the agent runs, Blackbox outlives it. Ctrl+C reaches the agent
/// straight from the terminal, so Blackbox ignores it rather than pass on a
/// second one; requests to stop Blackbox itself are passed on to the agent.
struct Signals {
    #[cfg(unix)]
    streams: [(tokio::signal::unix::Signal, Option<i32>); 4],
}

impl Signals {
    /// Installed before the agent starts, so that an early Ctrl+C cannot end
    /// Blackbox and leave the agent unsupervised.
    fn install() -> Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                streams: [
                    (signal(SignalKind::interrupt())?, None),
                    (signal(SignalKind::quit())?, None),
                    (signal(SignalKind::terminate())?, Some(libc::SIGTERM)),
                    (signal(SignalKind::hangup())?, Some(libc::SIGHUP)),
                ],
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    async fn wait(mut self, child: &mut tokio::process::Child) -> Result<ExitStatus> {
        #[cfg(unix)]
        {
            let pid = child.id();
            loop {
                let [(int, _), (quit, _), (term, _), (hup, _)] = &mut self.streams;
                let forward = tokio::select! {
                    status = child.wait() => return Ok(status?),
                    _ = int.recv() => None,
                    _ = quit.recv() => None,
                    _ = term.recv() => Some(libc::SIGTERM),
                    _ = hup.recv() => Some(libc::SIGHUP),
                };
                // The child has not been waited for, so its PID cannot have
                // been reused by another process.
                if let (Some(signal), Some(pid)) = (forward, pid)
                    && let Ok(pid) = libc::pid_t::try_from(pid)
                {
                    tracing::info!(signal, pid, "passing a stop request to the agent");
                    // SAFETY: kill has no memory-safety preconditions.
                    unsafe { libc::kill(pid, signal) };
                }
            }
        }
        #[cfg(not(unix))]
        {
            loop {
                tokio::select! {
                    status = child.wait() => return Ok(status?),
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
        }
    }
}
