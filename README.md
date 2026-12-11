# Blackbox

Blackbox records coding-agent traffic and workspace checkpoints in one executable. Its Leptos dashboard, HTTP proxy, and stdio MCP server share the project history.

## Build the dashboard and executable

From the workspace root, with Rust and Trunk installed:

```sh
rustup target add wasm32-unknown-unknown
(cd crates/blackbox-ui && trunk build --release --locked)
cargo build --release --locked
./target/release/blackbox start --project . --port 8787
```

Open the `Dashboard:` link that `blackbox start` prints. It signs the browser in to that project's recorder (see [Access control](#access-control)); afterwards [the dashboard](http://127.0.0.1:8787/) opens directly. Trunk generates the assets in `crates/blackbox-ui/dist/`; rebuilding the CLI embeds them with `rust-embed`. You can copy the binary to another directory and run it by itself.

### Blackbox Studio

The dashboard, Blackbox Studio, has a sidebar, a toolbar with session and branch pickers, the live connection state and a quick Checkpoint button, and a status bar. **Overview** shows the session's totals, charts of activity, reported tokens, estimated cost, providers and models, and recent activity; **Customize** hides cards and charts. **Sessions** lists every session with sortable totals and creates new ones. **Timeline** has a zoomable branch graph or a list, filters by kind, text, provider, status, snapshot and time, and steps with the arrow keys; its inspector shows the request, response, whole record as a JSON tree, usage and metadata, and the file panel compares any two checkpoints in unified or side-by-side form. **Tokens & cost** totals requests, failures, interrupted and omitted captures, reported input, output and prompt-cache tokens, and estimated cost for the open session or every session, over time and by provider and model. **Recorder health** polls the running proxy every 5 seconds while the tab is visible, backing off when it does not answer: the session it records into, uptime, secret masking, the memory budget with its peak, and any dropped captures with what to do about them. **Checkpoints** lists the session's checkpoints with their time, branch, reason and snapshot hash, marks checkpoints whose files match an earlier one, compares any two, and restores one: it first previews which paths the restore would add back, change or delete and which your exclusions protect, then asks for confirmation, and afterwards shows the safety snapshot it saved. Undo previews and restores that safety snapshot the same way; restoring any listed safety snapshot undoes its restore. **Privacy** shows the real state of token sign-in, the listening address, secret masking and snapshot exclusions, with the limits of each. **Storage** shows the database and stored-content sizes, snapshot and capture counts and the oldest capture, and runs garbage collection after a preview and a confirmation. Studio opens the session the proxy is recording into. Totals built from partial data are marked `≥`, and unknown values show `—`, never zero. **Integrations** gives copyable setup for Claude Code (sending its API traffic through the recorder, and registering the MCP server for the project), OpenAI-compatible clients and llama.cpp, built from the recorder's real address, project and executable; commands are for a POSIX shell. **Settings** sets the theme, accent colour, density, text size and motion; the page Studio opens on, how the timeline opens, whether it follows the newest event, and whether times show in UTC or this computer's time zone; and the recorder's `.blackbox/config.toml` (see [Configuration file](#configuration-file)). Ctrl+K (⌘K on macOS) or the toolbar's Search opens a command palette over pages, sessions, recent checkpoints and events, actions and display settings; `?` lists the keyboard shortcuts, and `g` then a key opens a page. Shortcuts are off while you type in a field, and no command or shortcut restores or deletes anything. Pages have their own addresses (`#/overview`, `#/sessions`, `#/timeline`, `#/usage`, `#/recorder`, `#/checkpoints`, `#/privacy`, `#/storage`, `#/integrations`, `#/settings`), so reloads and the back button keep your place. Dark, light, OLED black and follow-the-system themes are available. The sidebar collapses, and on narrow screens it becomes a drawer. Display preferences, the sidebar state, the last page and whether you dismissed the welcome panel are saved in the browser's local storage; nothing recorded and no token is stored there. "Signed out" in the toolbar means this browser has no valid sign-in for the recorder; open the printed `Dashboard:` link again. The roadmap is in [docs/studio-milestones.md](docs/studio-milestones.md).

If `dist/` is missing, the CLI build script runs `trunk build --release --locked` itself, so a fresh checkout also builds with plain Cargo. Trunk and the `wasm32-unknown-unknown` target must be installed. Set `BLACKBOX_TRUNK` to use a Trunk binary that is not on `PATH`. To install from the repository:

```sh
cargo install --git https://github.com/razorwill-cmd/blackbox --locked blackbox-cli
```

### Releases

Pushing a tag such as `v0.1.0` runs the release workflow, which publishes a GitHub release with archives and SHA-256 checksums for Linux (x86_64, arm64), macOS (Apple Silicon, Intel), and Windows (x86_64). Running the workflow manually builds the same archives as workflow artifacts without publishing. The CI workflow runs formatting, Clippy (native and WASM), and the test suite on every push to `main` and every pull request.

The four cards summarize the selected session. Use the event-type buttons or click a branch name to filter the timeline. Click a node or move the scrubber to inspect a historical event. **Follow latest** tracks incoming events. The inspector shows event metadata, JSON, and file changes. **Rewind workspace** asks you to confirm the selected event and displays the recovery snapshot ID once the restore completes.

## Run the recording proxy

```sh
cargo run -p blackbox-cli -- start --project . --port 8787
```

Each start creates a recording session and main branch. Point your agent at the matching local API base and keep using its usual provider credentials.

| Client | Local API base | Upstream override |
| --- | --- | --- |
| OpenAI SDK | `http://127.0.0.1:8787/openai/v1` | `--openai-upstream` |
| Anthropic SDK | `http://127.0.0.1:8787/anthropic` | `--anthropic-upstream` |
| llama.cpp with an OpenAI-compatible client | `http://127.0.0.1:8787/llama/v1` | `--llama-upstream` |

Upstream flags take an HTTP(S) root. The defaults are `https://api.openai.com`, `https://api.anthropic.com`, and `http://127.0.0.1:8080`. The last route also forwards native llama.cpp paths such as `/llama/completion`.

### Configuration file

Instead of repeating flags, put the project's `blackbox start` settings in `.blackbox/config.toml`. Every key is optional:

```toml
port = 8787
memory_budget_mib = 512
redact = true
# storage_quota_mib = 4096   # optional; no quota by default

[upstreams]
openai = "https://api.openai.com"
anthropic = "https://api.anthropic.com"
llama = "http://127.0.0.1:8080"
```

Flags override the file, and the file overrides the built-in defaults. `--redact` turns masking back on when the file sets `redact = false`. Studio's **Settings** page reads and writes the same file while `start` runs, through `GET` and `PUT /api/config`. It checks a change the way `start` would (port 1 to 65535, budget from 128 MiB, quota from 64 MiB, HTTP(S) upstreams without a query or fragment) and writes it atomically, which drops any comments. Saves are taken one at a time, and each must send back the `revision` its `GET` returned as `If-Match`: if the file changed in between, from another tab or a hand edit, the save is refused with `412` and the page offers to reload, so it never overwrites changes it has not seen. Saved changes apply at the next `start`; the page marks settings a flag overrides and those that differ from what is running, and asks for confirmation before turning masking off. Run `blackbox config --project .` to print the settings `start` would use, in the same format. An unknown key, a wrong type, a budget below 128 MiB or a file that is not a regular file stops `start` with an error naming the file. The file is read once at start, and because it is inside `.blackbox`, snapshots never capture it and rewinds never change it.

For generation requests, Blackbox inspects the submitted body before contacting the provider. It commits one `pre_tool_call` checkpoint per tool-enabled turn, even when the model ultimately replies with text. Calls in the same turn share that checkpoint. The checkpoint, request, and response events reference the same manifest. Blackbox also takes a checkpoint when an inference payload cannot be inspected. A checkpoint failure stops dispatch. Checkpoint time is part of request startup.

Once the upstream responds, each body chunk goes straight to the HTTP client. A background task records a copy and spills captures over 1 MiB to an anonymous temporary file. Each stream may queue at most 16 MiB for the recorder; if recording falls that far behind, Blackbox stops copying that stream, keeps forwarding it, and records the body as `{"omitted": "recorder fell behind ...", "bytes": n}`. At most two captures are parsed and saved at a time, and a compressed body that decodes to more than 64 MiB is recorded only by its size. Inference requests are read whole before dispatch so their tools can be checked; requests over 64 MiB are refused with `413 Payload Too Large`. Bodies over 32 MiB, the largest request the Anthropic API accepts, are forwarded in full but recorded as `{"omitted": ..., "bytes": n}`. Blackbox only skips the pre-tool checkpoint when it has decoded an inference request and parsed it as JSON without tools. Anything it cannot check, such as an oversized, malformed, empty, unknown-encoding or over-limit compressed request, gets a checkpoint before it is sent. Interrupted streams carry `http.complete: false`. Token counts come from reported usage, so they may be absent. `input_tokens` includes prompt-cache reads and writes; `cache_read_tokens` and `cache_write_tokens` are stored separately when the provider reports them (Anthropic and llama.cpp cache fields, and OpenAI's `cached_tokens`), and are absent otherwise. Set `stream_options.include_usage` on compatible OpenAI requests when you need streaming totals.

### Secret masking

Before a request or response is stored, Blackbox replaces credentials it recognizes with `[REDACTED]`. Traffic itself is never changed: the provider and your client see the exact bytes. Masking covers:

- Known key and token formats: `sk-` keys (Anthropic, OpenAI and others), Stripe, GitHub, GitLab, AWS access key IDs, Google API keys, Slack, Hugging Face, JSON Web Tokens and PEM private keys.
- `Bearer`, `Basic` and `token` credentials in text, and assignments such as `API_KEY=...` or `"password": "..."`.
- String values of JSON fields named like credentials (`api_key`, `authorization`, `password`, `secret`, `access_token` and similar), and URL query parameters such as `key`, `api_key` and `token`.
- Blackbox's own sign-in link and cookie.

This is a safety net, not a secret detector. A credential in a format it does not know is stored as is. So is a secret a model streams in pieces across several server-sent events, binary bodies, and anything recorded before this release. Workspace snapshots are not masked; keep secret files out of them with `.blackboxignore`. To record bodies exactly as sent, start with `blackbox start --no-redact`.

### Memory budget

One budget, 512 MiB by default, covers everything the recorder holds in memory for bodies across all exchanges: buffered inference uploads, queued stream chunks, captures not yet spilled to disk, and the memory to decode and parse a body for storage. Set it with `blackbox start --memory-budget <MiB>`; the minimum is 128 MiB, room for two maximum-size inference requests. When the budget is full:

- Streams keep flowing at full speed. A stream that cannot reserve room for its next chunk stops being copied, and its body is recorded as `{"omitted": "recorder memory budget exhausted; body not recorded", "bytes": n}`.
- An inference upload waits up to 10 seconds for room, then gets `503 Service Unavailable` with `Retry-After: 5`. It never reaches the provider.
- A finished capture waits up to 30 seconds for room to be decoded and parsed, then is stored as the same placeholder.

Buffered inference uploads reserve their full allocation, not just the bytes received: a declared size is allocated exactly, and a chunked upload reserves before its buffer grows. Every wait ends, so a full budget cannot hang the proxy. `GET /api/recorder`, behind the API token, reports the budget, current and peak reservations, and how many bodies were omitted or uploads refused. The figures are accounting, not a hard limit on process memory: HTTP buffers, allocator overhead and JSON that expands beyond the estimate add to them.

### Storage quota

By default the stored history in `.blackbox` grows until you collect garbage. Set `storage_quota_mib` in the config file, or `blackbox start --storage-quota <MiB>` (minimum 64), to cap what recording adds. Every 10 seconds Blackbox measures the database and stored file contents; while they are at or over the quota, request and response bodies are stored as `{"omitted": "storage quota reached; body not recorded", "bytes": n}`. Everything else continues: traffic is never blocked, checkpoints are still taken so restores keep working, and token usage is still read from each response. Checkpoints themselves still add to the store, so the quota is a soft limit, and traffic within one 10-second interval can pass it. `GET /api/recorder` reports the quota, the last measured size and how many bodies were left out, and **Recorder health** shows them. Garbage collection on the **Storage** page frees space; recording resumes at the next measurement below the quota.

Providers do not report cost, so the dashboard shows an estimate. For each Anthropic response, Blackbox reads the model and the usage block, then prices uncached input, cache reads, 5-minute and 1-hour cache writes, and output at the Anthropic API list price for that model, including fast mode and Claude Haiku 5.5's long-prompt rate. The table lives in `crates/blackbox-proxy/src/pricing.rs`, so update it when prices change. Bedrock and Vertex bill at their own rates. Models missing from the table and OpenAI-compatible upstreams stay unpriced, and llama.cpp responses count as $0. Recordings made before this release show no cost.

### History API

| Method | Path | Result |
| --- | --- | --- |
| GET / POST | `/api/sessions` | List sessions, or create one with `{"name":"experiment"}` (1 to 200 characters) |
| GET | `/api/stats/usage` | Requests, failures, interrupted and omitted captures, reported tokens including prompt-cache reads and writes, and estimated cost: in total, by provider and model, and in up to 120 time buckets. `?session={id}` limits it to one session. No bodies |
| GET | `/api/recorder` | The project directory and, under `blackbox start`, the executable's path; the session and branch the proxy records into, its start time, whether secrets are masked, and the memory budget figures |
| GET | `/api/stats/sessions` | Per-session totals: events by kind, branches, failed and incomplete responses, and reported tokens and estimated cost with the counts needed to tell partial totals (`usage_expected`, `usage_reported`, `priced`). No bodies |
| GET | `/api/sessions/{id}/branches` | Branches in the session |
| GET / POST | `/api/sessions/{id}/events` | The session's newest events, oldest first: `?limit=` from 1 to 5000, default 2000, and `?before=` an event ID to page back. A full page means older events may remain. Or capture a manual checkpoint with `{"branch_id":1}` |
| GET | `/api/snapshots/{id}/diff` | Historical file diffs. Use `?base={snapshot_id}` for an explicit baseline or `?base=` for an empty tree |
| POST | `/api/sessions/{id}/rewind/{event_id}` | Restore the event's manifest and return the full pre-rewind safety snapshot ID |
| GET | `/api/snapshots` | Recorded captures, newest first, with their labels (`checkpoint`, `pre_rewind_safety`). `?limit=` from 1 to 1000, default 200; `?before=` a capture `id` to page back; `?label=` to list one kind |
| GET | `/api/snapshots/{id}/restore-preview` | What a full restore of the snapshot would change now: `changes` (each path `added`, `modified` or `deleted`), `protected` paths it leaves alone because exclusions cover them now or covered them when the snapshot was taken, the `unchanged` count, and a `workspace` fingerprint of the files it compared against. Reads the workspace without writing anything |
| POST | `/api/snapshots/{id}/restore` | Restore any recorded snapshot, such as a safety snapshot to undo a rewind. Returns the new safety snapshot ID. With `?workspace=` set to a preview's fingerprint, the restore is refused with `409`, changing nothing, if any file, link, folder or exclusion rule changed since that preview. Studio always sends it |
| GET | `/api/runs` | Agents launched with `blackbox run`, newest first, with their capability reports and outcomes. `?limit=` from 1 to 500, default 50; `?before=` a run `id` to page back |
| GET | `/api/runs/{id}` | One run |
| GET | `/api/storage` | Database and stored-content sizes, object, snapshot, capture and safety-capture counts, the snapshots timeline events use, and the oldest capture time |
| GET | `/api/gc` | Preview garbage collection: what would be removed and freed. `?prune_older_than_days=` (1 to 36500) also counts old unreferenced captures |
| POST | `/api/gc` | Run it, with `{"confirm":true}` and optionally `"prune_older_than_days"`. Without `confirm` nothing is deleted |
| GET | `/api/config` | The `.blackbox/config.toml` contents, its `revision`, the settings running now, those the next `start` with the same flags would use, the defaults, and which settings flags set. `409` if the file is invalid. Served by `blackbox start` only |
| PUT | `/api/config` | Replace the file with a JSON object of the same keys (`port`, `memory_budget_mib`, `redact`, `storage_quota_mib`, `upstreams`). Requires `If-Match` with the `revision` from `GET` (`428` without it, `412` if the file changed). Unknown keys are refused with `422`, invalid values with `400`; returns the same report as `GET` |
| GET | `/api/privacy` | Whether the token is required, the listening address and whether it is loopback only, whether secrets are masked, and the built-in and `.blackboxignore` exclusions, with any error that stops checkpoints |
| WebSocket | `/ws` | New sessions, branches, and events in database commit order from the proxy and MCP writers |

Snapshot IDs in `/api/snapshots/{id}/...` paths are full 64-character hashes. Connect the WebSocket before loading history and deduplicate by ID when merging live and historical rows.

### Access control

The history API and `/ws` require the project's access token, so other programs on the machine cannot read recorded traffic or rewind the workspace without it. The provider routes (`/openai`, `/anthropic`, `/llama`) do not: agents authenticate to their provider as usual. Blackbox never forwards its own credentials there: it removes its sign-in cookies and an `Authorization: Bearer` header carrying its token before forwarding, and drops `Set-Cookie` headers from provider responses. Provider keys pass through unchanged.

The token lives in `.blackbox/api-token`. `blackbox start` creates it on first use, with owner-only permissions on Unix, and reuses it afterwards. Simultaneous starts agree on one token. An existing token file must be a regular file; on Unix, broader permissions are tightened to owner-only. A file that does not hold a valid token is refused with a message rather than replaced. Scripts send it as a header:

```bash
curl -H "Authorization: Bearer $(cat .blackbox/api-token)" http://127.0.0.1:8787/api/sessions
```

The printed `Dashboard:` link opens `/auth?token=…`, which sets an `HttpOnly`, `SameSite=Strict` cookie for that port and redirects to the dashboard. Treat the link like a password: if you redirect `blackbox start` output into a file inside the project, checkpoints will record the link. To revoke access, stop the server, delete `.blackbox/api-token`, and start again. The server also binds only to loopback and rejects cross-origin browser requests. The token does not protect against code running as your user, which can read the token file.

## Launch an agent with `blackbox run`

`blackbox run` starts an agent with a recorder in front of it, so you don't have to start the recorder and set up the agent separately:

```sh
blackbox run -- claude
blackbox run --agent generic -- my-agent --custom-flag
blackbox run --attach 8787 -- claude   # use the recorder `blackbox start` is already running
```

Everything after `--` is the program and its arguments, passed exactly as given and never through a shell. The agent runs in the project directory with your terminal, so interactive agents behave as they do without Blackbox. Before launch, Blackbox:

1. Starts a recorder on a free port, in a new session named after the program. With `--attach <port>`, it uses a running recorder instead, but only one that accepts this project's API token and reports this project's directory. It never attaches to a port on trust.
2. Takes a checkpoint, labelled `run_start`. If the checkpoint fails, the agent is not started.
3. Records the run and prints what it will record, to stderr.

While the agent runs, Ctrl+C reaches it from the terminal, and Blackbox ignores it rather than send a second one. `SIGTERM` and `SIGHUP` sent to Blackbox are passed on to the agent. When the agent exits, Blackbox records the outcome, stops the recorder it started, and exits with the agent's code: 128 plus the signal number if a signal ended it, 127 if the program was not found, 126 if it could not be started otherwise. Logs go to `.blackbox/run.log`, so they don't draw over the agent's screen.

What each run records depends on the adapter. The adapter is `claude` for a program named `claude` and `generic` otherwise, or set it with `--agent`:

| Layer | `claude` | `generic` |
| --- | --- | --- |
| Provider traffic | Configured: `ANTHROPIC_BASE_URL` is set for the agent's process only. Not configured if `ANTHROPIC_BASE_URL` already names another endpoint, or if `CLAUDE_CODE_USE_BEDROCK`, `_VERTEX` or `_FOUNDRY` is set; Blackbox never reroutes a provider you chose. | Not configured: the agent's settings are left alone. Point it at the printed recorder address to record it. |
| Tool lifecycle | Inferred from tool calls in the recorded model traffic. Blackbox does not see tools run. | Unavailable |
| Terminal output | Not recorded | Not recorded |
| Workspace changes | No file watcher yet; changes show when checkpoints are compared | Same |
| Recovery checkpoints | Automatic: before launch, and before each model request that offers tools | One before launch; more from Studio or MCP |

The report is stored with the run. `blackbox runs` lists runs (`--json` for the full records), and `GET /api/runs` serves them. A run's arguments are counted but never stored, since they can contain credentials. A run with no recorded end was interrupted before Blackbox saw the agent exit. When attached, the session is shared, so it can mix in traffic from other clients of that recorder.

Not yet supported: recording terminal output, agent hooks, watching files, Windows console handling beyond waiting for the agent, and adapters for agents other than Claude Code.

## Use with Claude Code

After building the dashboard and executable, register the MCP server from the project you want Blackbox to record. For this checkout:

```sh
claude mcp add --scope local --transport stdio blackbox -- "$PWD/target/release/blackbox" mcp --project "$PWD"
claude mcp get blackbox
```

Claude Code launches Blackbox when it connects. The local registration applies to this project and user. To record a different workspace, run the registration from that workspace with the absolute path to the built binary. Other stdio clients can launch `blackbox mcp --project .` directly. Stdout carries newline-delimited JSON-RPC, and diagnostics go to stderr.

| MCP tool | Arguments | Result |
| --- | --- | --- |
| `blackbox_checkpoint` | Optional `label` | Snapshot hash, event ID, session ID, and branch ID |
| `blackbox_diff` | `from_snapshot_id`, `to_snapshot_id` | File changes and unified text patches from the first snapshot to the second |
| `blackbox_branch` | `name`, optional `from_event_id` | Creates and selects a recording branch at the specified event or the active branch tip |
| `blackbox_rewind` | `snapshot_id` (a full hash or unique prefix of at least 4 characters), optional `only_files` array of relative paths | Restores the selection and returns the full pre-rewind `safety_snapshot_id` |
| `blackbox_status` | None | Active recording cursor and the 20 most recent project captures, newest first |

Each connection starts a recording session on its first checkpoint or branch operation. Branching changes where subsequent checkpoints are logged. Use rewind to change the files on disk. Snapshot hashes work across connections. To undo a rewind, pass its `safety_snapshot_id` to `blackbox_rewind` as the `snapshot_id`. Tool execution failures return explanatory text with `isError: true`, so the agent can correct its request on the same connection.

## Rewind from the CLI

Run `blackbox rewind <session_id> <event_id>` from the recorded project, or pass `--project <path>` from another directory. Use the numeric IDs shown in the dashboard. The command opens the existing recording directly and works with the proxy stopped.

On success, it prints the restored snapshot hash and the `pre_rewind_safety` hash for the workspace just before the rewind. To recover those edits, run `blackbox restore <safety_hash>`, or pass the hash as `snapshot_id` to the `blackbox_rewind` MCP tool in the same project.

`blackbox restore <snapshot_id>` restores any recorded snapshot by its full hash or a unique prefix of at least 4 characters, such as the 12 characters the dashboard shows. It accepts the same `--project` option. An ambiguous prefix is rejected. It also saves the current workspace first and prints a new `pre_rewind_safety` hash, so an undo can itself be undone. An unknown hash leaves the files untouched.

## Reclaim disk space

```sh
blackbox gc --dry-run
blackbox gc
blackbox gc --prune-older-than 30
```

Snapshots share file contents, but every recorded version stays in `.blackbox/objects/` until it is collected. Plain `gc` deletes stored objects that no snapshot uses, such as partial blobs left by an interrupted capture. It never makes a recorded snapshot unrestorable.

`--prune-older-than <DAYS>` also forgets captures older than that which no timeline event references, including `pre_rewind_safety` snapshots, then deletes the contents only they used. Checkpoints on the timeline, including pre-tool checkpoints, are always kept. `--dry-run` reports the counts without deleting anything. Collection holds the project lock, so checkpoints and rewinds wait until it finishes.

## Storage and recovery

`Store::open(project)` migrates `.blackbox/history.sqlite3`, enables WAL and foreign keys, and serializes schema initialization across processes. The original two migrations retain their checksums. Migration 0003 adds history indexes and a capture journal.

`snapshot_workspace(root).await` stores a deterministic manifest and compressed, content-addressed objects. The walker includes dotfiles and empty directories, honors project .gitignore rules, and excludes Git and Blackbox metadata. Paths and link targets use UTF-8. Unix snapshots preserve file rwx bits and symbolic links.

### Keep secrets out of snapshots

Snapshots never capture common credential files: `.env` and `.env.*` (except `.env.example`, `.env.sample` and `.env.template`), `.ssh/`, `.aws/`, `.gnupg/`, `.netrc`, `.pypirc`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `id_rsa`, `id_ecdsa`, `id_ed25519`, `credentials.json` and `secrets.json`. The list matches by name anywhere in the project. It is a safety net, not a secret detector, so it will not catch a token pasted into ordinary source.

Add a `.blackboxignore` file at the project root, in `.gitignore` syntax, to exclude more paths or to bring a default back with a negation:

```gitignore
# Exclude local data
build-cache/
*.sqlite
# Capture this public test certificate after all
!tests/fixtures/test.pem
```

Only the root `.blackboxignore` is read. If it contains an invalid pattern, or is not a regular file, checkpoints fail with an error instead of guessing; a pre-tool checkpoint failure blocks the inference request it protects. `.git` and `.blackbox` stay excluded whatever the file says.

Excluded paths are protected, not deleted. A rewind never writes, replaces or deletes them, even when an older snapshot captured them before you excluded them; the rules in effect when the rewind starts apply throughout. If a snapshot needs to put a file where an excluded path's parent directory now is, the rewind fails and rolls back. Blackbox cannot recover excluded files, and snapshots taken before you excluded a file still contain it. Each snapshot also records the exclusion rules in effect when it was taken, and a rewind never deletes a path those rules excluded: the snapshot could not have captured it, so its absence says nothing. Undoing a rewind that replaced `.blackboxignore` therefore keeps files the old rules protected. Snapshots recorded before this release carry no rules, and restoring one still deletes any path it lacks that the current rules do not protect. To remove those, prune them with `blackbox gc --prune-older-than`, which only drops captures that no timeline event references.

`restore_workspace(root, &manifest, only_files).await` returns a `SnapshotRecord` for the complete pre-rewind workspace. The store verifies the recovery blobs and commits the manifest with the label `pre_rewind_safety` before changing project files. Use `Store::snapshot_history` to find the receipt after restart and `load_snapshot(&receipt.snapshot_id)` to retrieve its manifest. Identical snapshots reuse blobs and manifests but retain separate capture receipts. A manifest includes the exclusion rules it was taken under, so the same files under different rules make a new manifest that still shares every blob.

Pass `None` for a full rewind or `Some(&[PathBuf])` for selected relative paths. A directory selects its subtree. Unselected ancestors may be created to reach a selected path. An existing file or symlink blocking an unselected ancestor causes the rewind to fail. Ignored paths that would be overwritten also block the rewind.

`Store::diff_snapshots(&from, &to).await` compares stored manifests and blobs. It returns added, deleted, and modified entries with unified patches for changed UTF-8 text up to 1 MiB per file. Binary and metadata-only changes retain their before/after entries.

Recorder processes coordinate filesystem operations through a shared advisory lock. Pause independent editors and other workspace writers during capture and restore for a consistent point-in-time view.

## Verify

```sh
cargo test --workspace
cargo clippy --workspace -- -D warnings
```

One test opens Studio in headless Chrome or Chromium, signs in and checks that its pages render with live data. It looks for `google-chrome` or `chromium` on `PATH`, or the browser named by `BLACKBOX_BROWSER`, and is skipped without one. CI sets `BLACKBOX_REQUIRE_BROWSER=1`, so there it fails instead of skipping.

## License

Blackbox is licensed under either the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in Blackbox, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.
