# Blackbox Studio: dashboard milestones

Blackbox Studio is the redesigned dashboard: the same Leptos, WebAssembly and
Trunk front end, embedded in the single `blackbox` executable, with no Node.js
runtime, CDN or cloud dependency. Each milestone is finished, tested in a real
browser through the actual executable, and committed before the next starts.

Ground rules for every milestone:

- Only real data. Unknown is shown as unknown, never as zero; incomplete token
  and cost totals keep their "≥" lower-bound marking.
- No navigation entry, button or setting appears before the feature behind it
  works.
- Authentication, origin checks, workspace locking, `.blackboxignore`
  protection and the pre-rewind safety snapshot are never bypassed.
- Recorded content is untrusted: shown as text, never rendered as HTML or run.
- Browser storage holds preferences only, namespaced and versioned. Never the
  API token or recorded data.
- New backend endpoints get typed requests and responses, the existing token
  and origin checks, input validation, limits, integration tests and README
  documentation.

## 1. Foundation and application shell

The design system and the frame every later screen lives in.

- Design tokens: color, type, spacing, radii and layout sizes, checked for
  WCAG AA contrast. Dark, light, OLED black and follow-system themes.
- Application shell: collapsible sidebar, toolbar, main workspace and status
  bar. The sidebar becomes a drawer on narrow screens.
- Toolbar: brand, session selector, branch selector, connection state
  (connecting, live, reconnecting, signed out) kept separate from recording
  activity, quick checkpoint and theme selector.
- Hash-based routing (`#/overview`, `#/timeline`), so reloads and the back
  button keep your place.
- Versioned local preferences: theme, sidebar state and last page.
- Existing features moved into pages without loss: the metrics become
  Overview, and the timeline, inspector, diff and rewind become Timeline.
- Shared building blocks: buttons, segmented controls, empty, loading and
  error states, alerts and accessible icons.

Done when every existing feature works inside the shell at 1920, 1440, 1280,
768 and 390 pixels wide, all checks pass, and the release binary serves it.

## 2. Core workspace

- Overview: metric cards with explanations, plus SVG charts of events over
  time, requests against responses, tokens over time, providers, models and
  cost over time. Cards can be hidden and the layout reset.
- Sessions: a searchable, sortable table with branch, event, checkpoint,
  token, cost and last-activity columns. Create a session from here.
- Timeline: zoom and zoom-to-fit, previous, next and jump-to-latest, follow
  latest that never yanks you away from history you are reading, search, and
  filters by provider, type, status, time range and snapshot. Collapsible
  branches, tooltips, full screen, and a list view. Windowed rendering for
  long histories.
- Event inspector tabs: Overview, Request, Response, JSON tree with syntax
  highlighting and search, Usage, File changes and Metadata. Raw and formatted
  views, copy, full screen and clear redaction and omission markers.
- File explorer and diff: a file tree from the snapshot diff, change filters,
  search, unified and side-by-side views, word-level highlights, copy patch,
  full screen and a picker to compare any two snapshots.

## 3. Observability

- Tokens and costs: totals including cache reads and writes, broken down by
  provider, model and session and shown over time. Usage and pricing coverage,
  clearly labelled as estimates from list prices, not invoices.
- Providers and models: request volume, failures, interrupted and omitted
  captures.
- Recorder health: live charts of `GET /api/recorder` with a bounded history.
  Polling pauses while hidden and backs off on errors, with troubleshooting
  notes. Reserved memory is labelled as recorder accounting, not process RAM.
- Backend, if needed: aggregate endpoints so analytics do not download every
  event body.

## 4. Recovery, privacy and storage

- Checkpoints: a searchable list of every checkpoint with hash, time, branch,
  event, reason and changes. Compare any two without touching the workspace;
  create one manually. Repeated and deduplicated snapshots are explained.
- Recovery centre: pick a checkpoint, inspect it, preview the restore scope
  including excluded files, warn about other editors, confirm, then show the
  confirmed result and the safety snapshot ID. Undo restores that snapshot.
- Privacy: the real status of authentication, masking, snapshot exclusions and
  loopback binding, with the limits of each explained plainly.
- Storage: database and object sizes, snapshot and object counts, and a
  garbage-collection preview. Deleting asks for confirmation and explains which
  snapshots stay protected.
- Backend: authenticated, validated, read-only endpoints for the restore
  preview, privacy status, storage statistics and the gc preview, plus the gc
  run itself behind confirmation. Each gets integration tests.

## 5. Customization, integrations and polish

- Settings: appearance (theme, accent, density, font size, reduced motion),
  workspace defaults (landing page, timeline view, follow latest, local time
  or UTC) and recorder settings. Recorder settings are read from, and written
  to, `.blackbox/config.toml` through a validated, authenticated endpoint,
  keeping flags over file over defaults, and marked as needing a restart.
- Command palette (Ctrl or Cmd+K) over pages, sessions, checkpoints, events,
  actions and settings, plus keyboard shortcuts with a reference sheet. No
  shortcut triggers a destructive action.
- Integrations: copyable, accurate setup for Claude Code (proxy and MCP),
  OpenAI-compatible clients and llama.cpp, using the real local addresses.
  Other tools are listed only once they are tested.
- First-run welcome, contextual help, toasts and copy confirmations.
- Accessibility pass to WCAG 2.2 AA, browser-level tests, large-history
  performance checks, README and screenshots, and Windows and macOS checks.

Not yet done in milestone 5: a full WCAG 2.2 AA audit with assistive
technology (only automated label, id and contrast checks so far), measured
performance with a very large history (sessions load 2,000 events at a time,
with older ones on request and Overview totals from the server; the palette
searches the newest 200), README screenshots, and checks on Windows and
macOS. A headless-Chrome test of Studio runs in CI; it could not be run on
the development machine, which has no working headless Chromium.
Integrations commands are POSIX shell only, and Claude Code's proxy setup
has not been run end to end against a live model.

## Needs backend work

Shown only once built: actual process memory, CPU, active streams,
temporary-disk and database sizes, historical sanitization,
session rename, notes, archive and deletion, and checkpoint labels and tags.
The project path in the toolbar also needs the server to report it.
