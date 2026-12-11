<div align="center">

# ◈ BLACKBOX

### The local-first flight recorder for AI coding agents.

**Record the conversation. Inspect the changes. Recover your workspace.**

Blackbox sits between your coding agent and its model provider, records API activity, and captures recoverable workspace checkpoints. Explore the session in **Blackbox Studio**, compare historical changes, and rewind your files without losing the state you started from.

[![CI](https://github.com/razorwill-cmd/blackbox/actions/workflows/ci.yml/badge.svg)](https://github.com/razorwill-cmd/blackbox/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-native-CE422B?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Leptos](https://img.shields.io/badge/Studio-Leptos%20%2B%20WASM-22d3ee?style=flat-square)](https://leptos.dev/)
[![MCP](https://img.shields.io/badge/Agent%20tools-MCP-22d3ee?style=flat-square)](#model-context-protocol-mcp)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-34d399?style=flat-square)](#license)
[![Local first](https://img.shields.io/badge/Local--first-SQLite-34d399?style=flat-square&logo=sqlite&logoColor=white)](#privacy--security)

[Quick start](#quick-start) · [Blackbox Studio](#blackbox-studio) · [Agent runtime](#launch-your-agent) · [Recovery](#workspace-recovery) · [Architecture](#system-architecture) · [Development](#development)

</div>

---

## Your AI agent moves fast. Keep the history.

An AI coding session can involve dozens of requests, tool calls, file changes, and experiments. When something breaks, it is not always obvious which change caused the problem or how to return to the earlier state.

Blackbox brings **AI API observability and workspace recovery** together in a single local application. It does not replace your coding agent, require a separate AI model, or require a cloud account of its own.

<table>
<tr>
<td width="50%" valign="top">

### Record

Capture supported provider requests and streamed responses, reported usage, errors, incomplete recordings, and workspace checkpoints. Launch an agent with the built-in runtime or configure its existing API client to use the local proxy.

</td>
<td width="50%" valign="top">

### Inspect

Explore branches, events, JSON payloads, file diffs, token usage, estimated costs, and recorder health in a responsive, customizable browser dashboard.

</td>
</tr>
<tr>
<td valign="top">

### Recover

Compare checkpoints, preview restoration, protect excluded files, restore a historical workspace, and retain a safety snapshot so the restoration itself can be undone.

</td>
<td valign="top">

### Stay in control

Keep project history in local storage. Use your own provider credentials, configurable recording budgets, best-effort credential masking, and explicit restoration controls.

</td>
</tr>
</table>

> **Development status:** Blackbox is under active development. The current repository includes the recording proxy, Studio, checkpoint recovery, MCP server, and the first agent launcher. Source builds are available now; the tag-triggered binary release workflow is configured, but no release archive had been published at the time of this documentation revision. Terminal capture, native execution hooks, filesystem watching, and automated regression detection are not yet implemented.

---

## What's inside

| Capability | Available today |
|---|---|
| **AI passthrough proxy** | OpenAI-compatible, Anthropic, and llama.cpp routes; streaming response forwarding and recording |
| **Agent launcher** | `blackbox run`, Claude adapter, generic process launcher, authenticated attachment to an existing recorder, run records |
| **Workspace history** | Automatic pre-tool checkpoints, manual checkpoints, content-addressed snapshots, branches and historical file comparisons |
| **Safe recovery** | Preview, explicit confirmation in Studio, stale-preview checks, safety snapshots, CLI and MCP restoration |
| **Blackbox Studio** | Overview, sessions, timeline, JSON inspector, diffs, analytics, checkpoints, privacy, storage, integrations and settings |
| **Observability** | Reported input/output/cache tokens, known-model cost estimates, provider/model breakdowns, errors and omitted captures |
| **Resource controls** | Shared recorder memory accounting, bounded capture queues, recording-size limits, optional soft storage quota |
| **Privacy** | Loopback binding, authenticated history, credential isolation, best-effort redaction, snapshot exclusions |
| **Extensibility** | Authenticated REST API, WebSocket event feed and stdio MCP tools |
| **Distribution** | Native Rust executable with embedded Leptos/WASM interface; no separate production Node.js, Docker or database server required |

## Quick start

### 1. Install from source

Requirements: Git, a current stable Rust toolchain with Cargo, the WebAssembly target, and Trunk. Install Rust using [rustup](https://rustup.rs/) if necessary.

```sh
rustup target add wasm32-unknown-unknown
cargo install trunk --version 0.22.2 --locked
cargo install --git https://github.com/razorwill-cmd/blackbox --locked blackbox-cli
```

Ensure Cargo's binary directory is on your `PATH`. Check installation:

```sh
blackbox --help
```

The CLI build script builds Studio with Trunk when its generated assets are missing. The resulting executable embeds the dashboard; Rust and Trunk are build-time requirements, not separate services needed to run that executable.

### 2. Launch Claude Code through Blackbox

From the project you want to record, with Claude Code installed and configured:

```sh
cd /path/to/your/project
blackbox run -- claude
```

Blackbox takes an initial checkpoint, starts a local recorder, prints a capability report and a dashboard sign-in link, then launches Claude Code using your terminal. When supported by the adapter and your provider configuration, the agent's Anthropic traffic goes through Blackbox.

### 3. Open Studio

Open the printed **Dashboard:** link while the recorder is running. The link signs your browser into the local project. Keep it private; it contains an access token.

Select the live session, inspect requests and responses, compare checkpoints, and explore the workspace history.

### Prefer to start the recorder separately?

```sh
blackbox start --project . --port 8787
```

Open the printed dashboard link and configure your client's API base URL using the [provider setup](#provider-setup) below. You can also attach a launched agent to this recorder:

```sh
blackbox run --attach 8787 -- claude
```

> [!TIP]
> The recorder uses `.blackbox/` inside your project. Add `.blackbox/` to your project's `.gitignore` and never publish the history, token file, or recorder logs. Blackbox's own snapshot walker excludes this directory independently of Git.

---

## Blackbox Studio

A developer-oriented workspace for exploring and managing recorded sessions. The UI is compiled to WebAssembly and served by the same executable as the recorder.

```mermaid
flowchart LR
    S["Blackbox Studio"] --> W["Workspace"]
    S --> O["Observe"]
    S --> P["Protect"]
    S --> C["Setup"]
    W --> W1["Overview · Sessions · Timeline"]
    O --> O1["Tokens & cost · Recorder health"]
    P --> P1["Checkpoints · Privacy · Storage"]
    C --> C1["Integrations · Settings"]
```

### Workspace

- **Overview** — session metrics, recent activity, request and response trends, token and cost charts, provider/model breakdowns, customizable cards.
- **Sessions** — searchable and sortable session history, aggregate statistics and session creation.
- **Timeline** — zoomable branch graph or chronological list, event scrubbing, follow latest, fullscreen, collapsed lanes and filters by text, kind, provider, status, snapshot and time. Older event pages can be loaded on demand.
- **Inspector** — request and response details, expandable JSON, reported usage, HTTP metadata, search, copying, omission and masking indicators.
- **File changes** — historical snapshot comparison, directory tree, file filters, unified and side-by-side diffs, copyable patches.

### Observe

- **Tokens & cost** — reported input, output and cache tokens, provider/model breakdowns, estimated cost trends, incomplete recordings and usage/pricing coverage.
- **Recorder health** — running session and uptime, current and peak reserved memory, rejected uploads, omitted captures and configured storage quota statistics. Polling pauses when hidden and backs off on errors.

### Protect

- **Checkpoints** — searchable history, repeated snapshot identification, historical comparison, restore preview, confirmation, safety snapshot receipts and undo.
- **Privacy** — actual authentication, listening address, redaction and exclusion-policy status, including documented limitations.
- **Storage** — database and object sizes, capture counts, garbage-collection preview and confirmed cleanup.

### Setup & personalization

- **Integrations** — copyable local proxy and MCP instructions for Claude Code, OpenAI-compatible clients and llama.cpp.
- **Settings** — dark, light, OLED black and system themes; cyan, blue, violet, green and amber accents; density, text size, reduced motion, local or UTC timestamps, landing page and follow-latest defaults.
- **Command palette** — `Ctrl+K` / `Cmd+K` to find pages, sessions, recent events, checkpoints and supported actions. Press `?` for keyboard shortcuts. Destructive operations are not executed by shortcuts.
- **Recorder configuration** — authenticated, revision-checked configuration editing when served by `blackbox start`. Running values, pending values and command-line overrides are distinguished; changes take effect on restart.

Studio uses responsive navigation, hash-based page routes, and browser-local display preferences. Neither recorded history nor the API token is stored in local storage. Unknown metrics are shown as `—`; partial totals are marked `≥` rather than silently treated as complete.

See [the Studio milestone document](docs/studio-milestones.md) for design details and remaining work.

---

## Launch your agent

The `run` command is the first step toward an execution-aware flight recorder. It starts the agent as a child process, passes arguments without shell interpretation, and leaves the interactive terminal in the agent's hands.

```sh
# Automatic Claude Code adapter
blackbox run -- claude

# Generic process launcher — configure provider routing yourself
blackbox run --agent generic -- my-agent --custom-flag

# Attach to an existing recorder for this project
blackbox run --attach 8787 -- claude

# Inspect recorded run outcomes and capabilities
blackbox runs
blackbox runs --json
```

Each run takes a `run_start` checkpoint before launch. A failed checkpoint prevents launch. The owned recorder normally stops when the agent exits; an attached recorder remains independent. Attachment verifies both the project's access token and the recorder's reported project directory.

The Claude adapter sets `ANTHROPIC_BASE_URL` for the child process when appropriate. It respects a different endpoint or supported alternative provider configuration already chosen by the user. The generic adapter does not automatically change provider settings.

| Recording capability | Claude adapter | Generic launcher |
|---|---|---|
| Process launch and run outcome | Yes | Yes |
| Initial workspace checkpoint | Yes | Yes |
| Automatic provider routing | When eligible | No; configure manually |
| API traffic | When routed through Blackbox | When routed through Blackbox |
| Tool lifecycle | Inferred from recorded API traffic | No native hooks |
| Terminal output capture | Not implemented | Not implemented |
| Continuous file watching | Not implemented | Not implemented |

Run arguments are counted, not persisted. Diagnostics are written to `.blackbox/run.log`. On Unix, the terminal delivers Ctrl+C directly; Blackbox forwards SIGTERM and SIGHUP. The launcher propagates the agent's exit code, with conventional codes for signals and startup failures. Windows console handling is currently limited to waiting for the child.

An attached session may include traffic from other clients; it is not an isolated, per-process traffic trace. The capability report records what each run is configured to observe.

---

## Provider setup

Blackbox is a reverse proxy, not an AI inference engine. Configure the agent or SDK to use the appropriate local base URL, and continue using your normal provider credentials.

| Provider protocol | Local API base (default port) | Upstream option |
|---|---|---|
| OpenAI-compatible | `http://127.0.0.1:8787/openai/v1` | `--openai-upstream` |
| Anthropic | `http://127.0.0.1:8787/anthropic` | `--anthropic-upstream` |
| llama.cpp (OpenAI-compatible) | `http://127.0.0.1:8787/llama/v1` | `--llama-upstream` |

Default upstream roots are `https://api.openai.com`, `https://api.anthropic.com`, and `http://127.0.0.1:8080`. Native llama.cpp paths such as `/llama/completion` are forwarded as well. Upstream overrides take HTTP(S) roots; check the client's path conventions to avoid duplicated `/v1` segments.

### Claude Code — manual setup

With `blackbox start` running on port 8787, in a POSIX shell:

```sh
ANTHROPIC_BASE_URL=http://127.0.0.1:8787/anthropic claude
```

The agent must already have valid provider authentication. The launcher is more convenient for ordinary Claude Code setups. Consult the Integration page for commands using your actual address and project.

### OpenAI-compatible clients

For clients honoring `OPENAI_BASE_URL`, configure:

```sh
export OPENAI_BASE_URL=http://127.0.0.1:8787/openai/v1
```

Client-specific settings may differ. This does not establish a native Codex or OpenCode adapter, and those agents' authentication modes or provider protocols may not support this configuration. Traffic that bypasses the proxy is not captured.

### Local model server

Start your llama.cpp server separately, then:

```sh
blackbox start --project . --llama-upstream http://127.0.0.1:8080
```

Point the compatible client at `http://127.0.0.1:8787/llama/v1`. Blackbox does not download or run the model itself.

---

## Workspace recovery

### Checkpoint before the risky work

Before forwarding a generation request that declares tools, Blackbox captures the workspace. It also checkpoints inference requests it cannot inspect safely. A successful, inspectable JSON request without tools can skip this checkpoint. This is a **per-generation-turn** checkpoint, not a checkpoint before each individual tool execution. If the required capture fails, the protected inference request is not dispatched.

Create additional checkpoints in Studio or through MCP. Compare historical snapshots without modifying the live project.

### Restore with a way back

```mermaid
flowchart TD
    A["Choose a recorded checkpoint"] --> B["Preview changes and protected paths"]
    B --> C["Confirm restore in Studio"]
    C --> D{"Workspace still matches preview?"}
    D -->|No| E["Reject stale preview · refresh"]
    D -->|Yes| F["Verify and commit pre-rewind safety snapshot"]
    F --> G["Stage and apply historical files"]
    G --> H["Return recovery snapshot ID"]
    H --> I["Optional undo via safety snapshot"]
```

Studio sends the workspace fingerprint returned by the restore preview. If the relevant workspace state has changed, the API rejects the restore with HTTP `409` instead of applying a stale plan. The restore engine verifies and commits a complete pre-rewind safety capture of included files before mutating the workspace; changes are staged and failures use rollback handling. An external editor or process is not bound by Blackbox's advisory lock, so stop other workspace writers first.

### Recover from the CLI

```sh
# Run from the recorded project (example numeric IDs)
blackbox rewind 1 42

# Restore a known full snapshot hash or a unique prefix (example only)
blackbox restore abcdef123456

# Undo by using the actual pre_rewind_safety hash from the prior command
blackbox restore <safety_snapshot_hash>
```

Replace the example IDs with values from Studio or MCP. Add `--project /path/to/project` when operating from another directory. CLI recovery works without a running proxy. Unique hash prefixes must contain at least four characters; ambiguous or unknown hashes are rejected. Every successful restore provides another safety snapshot.

> [!IMPORTANT]
> A recording branch is a history cursor, not a Git branch or isolated worktree. Restore changes actual project files. Workspace snapshots do not undo database migrations, messages sent to external services, deployed infrastructure, or arbitrary side effects outside the captured tree. Excluded files are not backed up by Blackbox. Do not treat Blackbox as a substitute for Git, independent backups, or operating-system isolation.

---

## Model Context Protocol (MCP)

Blackbox includes a stdio MCP server so a compatible coding agent can deliberately checkpoint, compare, branch and rewind a workspace.

For an installed `blackbox` executable, register it from the target project in a POSIX shell:

```sh
claude mcp add --scope local --transport stdio blackbox -- "$(command -v blackbox)" mcp --project "$PWD"
claude mcp get blackbox
```

For a source checkout, use the absolute path to `target/release/blackbox`. Other compatible stdio MCP clients can launch `blackbox mcp --project .` directly.

| Tool | Arguments | Result |
|---|---|---|
| `blackbox_checkpoint` | Optional `label` | Capture hash and event/session/branch IDs |
| `blackbox_diff` | `from_snapshot_id`, `to_snapshot_id` | Historical file differences and supported text patches |
| `blackbox_branch` | `name`, optional `from_event_id` | Create and select a recording branch |
| `blackbox_rewind` | `snapshot_id`, optional `only_files` | Restore all or selected relative paths; return safety snapshot ID |
| `blackbox_status` | None | Active cursor and 20 recent project captures |

MCP connections create their own session on the first checkpoint or branch action. Snapshot hashes are shared across project sessions. The MCP server uses stdout for JSON-RPC and stderr for diagnostics. Agent-driven rewind is a filesystem mutation: configure the MCP client's approval policy appropriately.

---

## Privacy & security

Blackbox is designed for local, developer-controlled recording. It records potentially sensitive source code and model interactions; treat the history as private.

| Protection | Behavior |
|---|---|
| Local access | Recorder binds to loopback; browser origin checks and project-token authentication protect the history API and WebSocket |
| Credential isolation | Blackbox strips its own sign-in cookies and matching Bearer credential before provider forwarding; provider Set-Cookie headers are dropped |
| Secret masking | Known credentials in supported text, JSON values and URL parameters are masked in stored request/response copies by default |
| Workspace exclusions | `.git`, `.blackbox`, Git ignore rules and built-in sensitive-file exclusions reduce capture scope; `.blackboxignore` customizes protection |
| Recovery safeguards | Verified pre-rewind safety snapshot, path validation, staged restore, advisory project lock, stale-preview detection |
| Configuration integrity | `.blackbox/config.toml` is outside snapshots; Studio saves use revisions and serialized atomic replacement |

### Exclude sensitive files

Create a project-root `.blackboxignore` using gitignore syntax:

```gitignore
# Local and sensitive data
private-data/
*.sqlite
local-backups/
config/production-secrets.json
```

Built-in exclusions cover `.env` and `.env.*` (except common example/sample/template names), `.ssh/`, `.aws/`, `.gnupg/`, `.netrc`, `.pypirc`, common private-key files, `credentials.json` and `secrets.json`. A negation can override a default exclusion when appropriate. Invalid or non-regular ignore files stop capture rather than silently weakening the policy.

Current exclusions protect files during restoration. Newer manifests also store their original exclusion rules so a restore does not delete a path solely because it was absent under the historical policy. Older manifests without recorded rules cannot supply that protection. Previously captured secrets are not removed by changing exclusions.

### Know the limits

- Redaction is best effort, not a complete secret scanner. Unknown formats, binary payloads and secrets split across SSE events can escape masking. Ordinary source files are not content-redacted.
- The original provider traffic remains unredacted. Cloud providers receive the request data required by the client; local storage does not make cloud inference offline or private from the provider.
- Recordings are not encrypted at rest by Blackbox. Protect your files and use OS-level disk encryption where appropriate. Raw temporary capture data can exist before redaction.
- The project token does not protect against code running as the same operating-system user. Keep the printed dashboard link private; avoid saving it inside a captured project. Stop the recorder before rotating its token by removing `.blackbox/api-token` and restarting.
- No hidden model reasoning or unrelated machine activity is captured. Only data actually visible to supported recording mechanisms can be stored.

---

## Configuration

Create `.blackbox/config.toml` in the project (all keys optional):

```toml
port = 8787
memory_budget_mib = 512
redact = true
# storage_quota_mib = 4096

[upstreams]
openai = "https://api.openai.com"
anthropic = "https://api.anthropic.com"
llama = "http://127.0.0.1:8080"
```

Command-line flags override the project file, which overrides built-in defaults. Inspect the resolved `start` configuration:

```sh
blackbox config --project .
blackbox start --project . --memory-budget 512 --storage-quota 4096
```

The `start` configuration editor in Studio shows running and next-start settings and prevents stale saves with `If-Match`. Unknown keys, invalid types and unsupported values are rejected by validation. Changes apply at the next start; a launcher-owned recorder normally uses a free port.

### Recording resource limits

| Control | Current behavior |
|---|---|
| Memory budget | 512 MiB default; minimum 128 MiB; shared recorder accounting, not a hard process RSS ceiling |
| Buffered inference request | 64 MiB maximum; larger requests return HTTP 413 before dispatch |
| Recorded body | 32 MiB wire-size limit; larger eligible bodies are represented by omission metadata |
| Decoded body | 64 MiB limit; at most three stacked content encodings |
| Capture queue | 16 MiB per stream; recording can be dropped without stopping forwarded response data |
| Temporary capture | Bodies spill beyond 1 MiB into anonymous temporary files |
| Finalization | At most two captures parsed and stored concurrently |
| Budget pressure | Inference admission waits up to 10 seconds; returns 503 with `Retry-After: 5` when reservation fails. Finalization waits up to 30 seconds before omitting a body |
| Storage quota | Optional, minimum 64 MiB; measured every 10 seconds; bodies are omitted while at/above quota, with checkpoints and usage still recorded |

The storage quota is **soft**: checkpoints, metadata, temporary files, and traffic between measurements can exceed it. It does not enforce a hard disk cap. The memory budget is estimated accounting for recorder allocations and excludes some allocator, HTTP and parsing overhead. Missing bodies are explicitly marked, and interrupted streams carry `http.complete: false`.

### Token and cost reporting

Usage comes from provider-reported values; OpenAI-compatible clients may need `stream_options.include_usage` for streaming totals. Cache reads and writes are tracked separately when reported. Known Anthropic models are estimated using the pricing table in [`pricing.rs`](crates/blackbox-proxy/src/pricing.rs), including supported cache and fast-mode rates. Other compatible upstreams are unpriced; llama.cpp has zero API charge in the recorder (not zero hardware or electricity cost). Estimates are not invoices. Unknown usage, historical data and incomplete pricing coverage remain explicitly unknown or partial.

---

## System architecture

Blackbox is a **native Rust workspace with an embedded web application**. It requires no Docker Compose deployment, external SQL server, or separate production frontend runtime.

```mermaid
flowchart TB
    U["Developer / Browser"]
    AG["AI coding agent"]
    PROVIDER["Anthropic / OpenAI-compatible / llama.cpp"]
    FS[("Authorized project files")]

    subgraph BB["Blackbox executable · local machine"]
        CLI["CLI + Agent launcher"]
        PROXY["Axum + Reqwest streaming proxy"]
        AUTH["Authenticated REST + WebSocket"]
        MCP["stdio MCP server"]
        UI["Blackbox Studio · Leptos / WASM"]
        STORE["Snapshot & history engine"]
        CLI --> PROXY
        CLI --> STORE
        UI --> AUTH
        AUTH --> STORE
        PROXY --> STORE
        MCP --> STORE
    end

    U --> UI
    U --> CLI
    CLI -. "launch / supervise" .-> AG
    AG -->|"configured API traffic"| PROXY
    PROXY <-->|"provider traffic"| PROVIDER
    AG -. "optional MCP connection" .-> MCP
    AG --> FS
    STORE <-->|"capture / restore"| FS

    subgraph DATA["Per-project .blackbox storage"]
        DB[("SQLite · WAL")]
        OBJ[("BLAKE3 / zstd objects")]
        CFG["Configuration + API token"]
    end
    STORE --> DB
    STORE --> OBJ
    CLI --> CFG
```

The CLI modes share project history; they need not all run inside a single process. The MCP client can spawn a separate invocation of the same executable. The proxy forwards supported HTTP traffic, records bounded copies, and coordinates checkpoints with the store. Studio uses authenticated APIs and commit-ordered live events.

### Technology stack

| Layer | Technology |
|---|---|
| Native application | Rust, Cargo workspace, Tokio, Clap |
| Network proxy | Axum, Reqwest, HTTP streaming |
| Web dashboard | Leptos, WebAssembly, Trunk, CSS, SVG, rust-embed |
| History & metadata | SQLite WAL, SQLx, schema migrations |
| Snapshot storage | BLAKE3 content addressing, zstd compression |
| Agent tools | stdio Model Context Protocol, JSON-RPC |
| Live updates | WebSockets, authenticated REST APIs |
| Configuration | TOML, typed Serde structures |
| Verification | Rust tests, rustfmt, native/WASM Clippy, headless Chrome |
| Distribution | Embedded dashboard, native executable, GitHub Actions release workflow |

### Workspace layout

```text
blackbox/
├── crates/
│   ├── blackbox-cli/     # CLI, runtime launcher, configuration, embedded assets
│   ├── blackbox-core/    # Shared domain types and wire contracts
│   ├── blackbox-store/   # SQLite history, snapshots, diffs and recovery
│   ├── blackbox-proxy/   # Provider proxy, capture, authentication and API
│   ├── blackbox-mcp/     # Agent-facing MCP server
│   └── blackbox-ui/      # Blackbox Studio (Leptos / WASM)
├── migrations/          # Versioned SQLite schema
├── docs/                # Studio development milestones
├── .github/workflows/   # CI and release packaging
├── Cargo.toml
└── README.md
```

### Data & storage

Each project stores history in `.blackbox/history.sqlite3` and compressed snapshot data in `.blackbox/objects/`. SQLite uses WAL and foreign keys; schema initialization is coordinated between processes. Deterministic manifests and content-addressed objects reuse identical file contents, while independent capture receipts preserve the timing and purpose of checkpoints. Unix permission bits and symbolic links are supported on Unix; non-Unix restoration has limitations.

File comparisons produce unified text patches for changed UTF-8 files up to 1 MiB per file. Binary and metadata-only changes remain represented without a misleading textual patch. The workspace lock coordinates Blackbox operations, not arbitrary external writers.

### Reclaim storage

Preview first, then collect unreferenced objects:

```sh
blackbox gc --dry-run
blackbox gc
```

Optionally preview or prune older captures that no timeline event references:

```sh
blackbox gc --prune-older-than 30 --dry-run
blackbox gc --prune-older-than 30
```

This can remove old unreferenced safety snapshots, so inspect the preview and keep independent backups of important recovery points. Timeline-referenced checkpoints remain protected by ordinary GC. Studio also provides a preview and confirmation flow. Garbage collection is not a secure erase or historical secret-sanitization utility.

---

## HTTP API & live feed

History endpoints require the project token or a valid browser sign-in. Provider proxy paths use the client's own provider credentials. The token is stored in `.blackbox/api-token`; it is reused across starts and kept owner-only on Unix. For a local script in the project:

```sh
curl -H "Authorization: Bearer $(cat .blackbox/api-token)" \
  http://127.0.0.1:8787/api/sessions
```

| Method | Path | Purpose |
|---|---|---|
| GET / POST | `/api/sessions` | List or create sessions (`name`, 1–200 characters) |
| GET | `/api/sessions/{id}/branches` | Session branches |
| GET / POST | `/api/sessions/{id}/events` | Event pages or manual checkpoint (`branch_id`) |
| GET | `/api/stats/sessions` | Session totals without bodies |
| GET | `/api/stats/usage` | Usage aggregates, optional `?session={id}` |
| GET | `/api/recorder` | Running recorder status and budgets |
| GET | `/api/runs` | Recorded agent runs and capability reports |
| GET | `/api/runs/{id}` | One recorded run |
| GET | `/api/snapshots` | Capture history, optional `?label=` filter |
| GET | `/api/snapshots/{id}/diff` | Historical diff, optional `?base={hash}` (empty value for empty tree) |
| GET | `/api/snapshots/{id}/restore-preview` | Planned changes, protected paths, workspace fingerprint |
| POST | `/api/snapshots/{id}/restore` | Restore snapshot; supply `?workspace={fingerprint}` to reject stale previews |
| POST | `/api/sessions/{id}/rewind/{event_id}` | Restore event checkpoint and return safety snapshot ID |
| GET | `/api/privacy` | Actual privacy and exclusion status |
| GET | `/api/storage` | Storage and capture counts |
| GET / POST | `/api/gc` | Preview / run GC; POST requires `confirm: true` |
| GET / PUT | `/api/config` | Read or replace config; `start` only; PUT requires `If-Match` revision |
| WebSocket | `/ws` | New committed sessions, branches and events |

Event pages default to 2,000 events (limit 1–5,000); captures default to 200 (limit 1–1,000); runs default to 50 (limit 1–500). Use `?before={id}` to page backward. Full 64-character snapshot hashes are required in snapshot API paths. Connect the live feed before fetching history and deduplicate records by ID. Config writes return `412` for stale revisions and `428` for missing revisions. A stale restore fingerprint returns `409` without changing files.

For the exact wire contracts, see [`blackbox-core`](crates/blackbox-core/src/lib.rs), [`api.rs`](crates/blackbox-proxy/src/api.rs), and [`config_api.rs`](crates/blackbox-cli/src/config_api.rs).

---

## Development

### Build from a checkout

```sh
git clone https://github.com/razorwill-cmd/blackbox.git
cd blackbox
rustup target add wasm32-unknown-unknown
rustup component add rustfmt clippy
cargo install trunk --version 0.22.2 --locked
(cd crates/blackbox-ui && trunk build --release --locked)
cargo build --release --locked
```

On Unix, launch the built executable from a target project:

```sh
/path/to/blackbox/target/release/blackbox start --project . --port 8787
```

On Windows the executable is `target/release/blackbox.exe`. Trunk assets live in `crates/blackbox-ui/dist/`; rebuilding the CLI embeds them. If Trunk is not on `PATH`, set `BLACKBOX_TRUNK` to its executable. Use a separate disposable project for restoration tests.

### Verify changes

```sh
(cd crates/blackbox-ui && trunk build --release --locked)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p blackbox-ui --target wasm32-unknown-unknown --locked -- -D warnings
cargo test --workspace --locked
```

The browser integration test uses headless Chrome or Chromium through the actual embedded dashboard. It is optional locally when no browser is installed, but required in CI:

```sh
BLACKBOX_REQUIRE_BROWSER=1 BLACKBOX_BROWSER=google-chrome \
  cargo test --workspace --locked
```

The CI workflow checks formatting, native and WASM Clippy, dashboard compilation, workspace tests and headless Chrome on Ubuntu. Tests cover streaming, recovery, exclusions, authentication, memory controls, configuration, API history, MCP and agent launch behavior. Passing CI is not a substitute for load testing, platform-specific verification or a complete security audit.

### Release packaging

The [release workflow](.github/workflows/release.yml) targets Linux x86_64/ARM64, macOS Intel/Apple Silicon and Windows x86_64, with archives and SHA-256 checksums. A maintainer can trigger artifact builds manually or publish by pushing a version tag. See [GitHub Releases](https://github.com/razorwill-cmd/blackbox/releases) for available binaries; until a release exists, use the source installation above. The packaging matrix is not a claim of full runtime testing on every platform.

## Roadmap

The following are development directions, not commitments or claims of completed functionality.

| Area | Next steps |
|---|---|
| **Core & Shield** | Exact memory reservations, temporary disk limits, stronger privacy handling, historical sanitization, encryption and durable crash-recovery journaling |
| **Agent Runtime** | Native agent lifecycle hooks, scoped terminal capture, workspace monitoring, event correlation and additional validated adapters |
| **Studio** | Run-history views, further accessibility and large-history testing, improved event-body pagination, actual product screenshots |
| **Intelligence** | Explicitly approved validation commands, regression detection, last-known-good checkpoint recommendations and verified recovery |
| **Distribution** | Cross-platform runtime tests, documented compatibility and first tagged public release |

Blackbox does not currently perform automatic regression detection or autonomous recovery, and does not promise complete monitoring of arbitrary agents. The goal is to make supported, observable coding-agent activity easier to understand and recover from.

## Contributing

Bug reports, reproducible cases, documentation improvements and scoped pull requests are welcome. Keep changes compatible with the existing native architecture, local-first data handling and recovery invariants. Include regression tests for changes involving capture, privacy, resource budgets and restoration.

Open an issue at [GitHub Issues](https://github.com/razorwill-cmd/blackbox/issues). Remove credentials, dashboard links, real source payloads and private paths before sharing diagnostic material.

## License

Blackbox is dual-licensed under either the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Blackbox, as defined in the Apache-2.0 license, is dual licensed as above, without additional terms or conditions.

---

<div align="center">

**BLACKBOX** · Record. Inspect. Recover.

*Build boldly. Keep a way back.*

[Repository](https://github.com/razorwill-cmd/blackbox) · [Issues](https://github.com/razorwill-cmd/blackbox/issues) · [Releases](https://github.com/razorwill-cmd/blackbox/releases)

</div>
