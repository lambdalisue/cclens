# Web GUI Specification (`saniwalens web`)

`saniwalens web` adds an interactive, visual, browser-based explanation and
operation surface on top of the existing SQLite store (`architecture.md`).
Where the CLI/TUI excels at fast terminal triage and scripting, the Web GUI
makes the **catalog x usage** model immediately intelligible to humans through
visual explanations (charts, annotated breakdowns, inline glossary tooltips,
and guided drill-downs) and lets users act on findings directly from the
browser.

This specification defines the design intent and contract for `saniwalens web`.
Code lands in vertical slices (Slices 1-4 below); existing specs
(`architecture.md`, `cli.md`) are updated alongside each slice's implementation
PR per `.claude/rules/spec-sync.md`.

## Design Goals & Non-Goals

### Goals
- **Visual explanation first.** Every chart and card explains *what happened*,
  *why it costs*, and *what to do next* in plain language for someone who has
  not memorized saniwalens's vocabulary.
- **Interactive exploration and action.** Switch harness, profile, scope, time
  window, and language live; re-run `analyze`; edit `config.toml`; explore via
  read-only SQL; preview and apply `optimize` plans with backup & rollback.
- **Single-binary, minimal-dependency distribution.** `cargo install`,
  `flake.nix` (`crane`), Homebrew, and GitHub Releases must keep working with
  **no Node.js / npm build step** and minimal Rust dependencies that pass
  `deny.toml` (`multiple-versions = "deny"`, `unmaintained = "all"`, allowed
  SPDX licenses only).
- **Privacy and local-only operation.** Nothing leaves the user's machine. Zero
  external CDN requests (no remote JS, CSS, or fonts); strict localhost-only
  binding and browser-level CSRF / DNS-rebinding defenses.
- **Language parity (`en` | `ja`).** Initial UI language follows the existing
  `language` resolution order (`cli.md`), with live in-page switching and
  optional persistence to `config.toml`.

### Non-Goals
- **Not a hosted or multi-tenant web service.** The server binds to loopback
  only and serves a single local user.
- **Not a live transcript tailer.** Like the CLI, it reads the store at rest
  and refreshes on explicit action (or startup auto-refresh, unless `--frozen`).
- **Not a second analysis engine.** All domain logic stays in `core` and
  `store`; the Web layer never re-implements metrics or reads raw transcripts
  directly.

## Architecture & Layer Placement

The Web GUI is a peer presentation consumer of the store alongside `cli`:

```mermaid
flowchart LR
    raw["transcripts + config"] -->|analyze| db[("SQLite<br/>sessions ・ surfaces ・ events")]
    db --> core["pure core<br/>(findings ・ joins ・ typed view payloads)"]
    core --> cli["cli / tui<br/>(tables ・ markdown ・ json)"]
    core --> web["web core<br/>(router ・ auth ・ WebError)"]
    web <--> http["thin HTTP adapter<br/>(isolated from handlers)"]
    http <--> browser["local browser<br/>(ES modules + inline SVG)"]
```

### Single Source of Truth for View Data
CLI `--format json` and Web `/api/views/*` MUST derive from the same **typed
`Serialize` payload structs** (following the pattern already established in
`src/cli/views/trend.rs`), not ad-hoc `serde_json::Value` mutation. Pure joins
stay in `core` per `.claude/rules/pure-join-placement.md`; view payload
assembly lives in the owning view/report module and is shared by both CLI JSON
output and Web API handlers. The Web layer must never shell out to the CLI
binary or parse terminal tables.

### Module & HTTP-Library Isolation
- `src/cli/mod.rs` carries only the `Command::Web` variant and a single-line
  dispatch call, respecting the line-budget tripwire
  (`tests/cli_mod_line_budget.rs`).
- Server routing, security enforcement, query parsing (including
  percent-decoding), `WebError` mapping, and API handlers operate over internal
  value types (`RawRequest` / `RawResponse`) with **zero dependency on the HTTP
  crate's request/response types**. This keeps all security and API contracts
  unit-testable without sockets and keeps the HTTP library swappable in one
  thin adapter module (mirroring `.claude/rules/format-isolation.md`).

### Store Ownership & Concurrency Model
`Store` wraps `rusqlite::Connection` (`Send`, `!Sync`), and each harness owns a
separate SQLite file (`harness.md`). Holding one `Mutex<Session>` across the
server would serialize concurrent reads and block during `analyze`.

- **Stateless per-request read opens**: `Arc<WebState>` holds owned startup
  configuration (`EnvRoots`, default `Harness`, optional explicit `--db`,
  `frozen`, initial `AdvisorLanguage`, `SessionToken`, bound port, optional dev
  assets dir) and **never holds an open `Store`**. Each read API request
  borrows a fresh `SessionEnv` from `EnvRoots` and opens the target harness's
  store with `OpenMode::ReadOnly` for the duration of that request.
- **Explicit `--db` lock**: When `--db <path>` is passed explicitly, the server
  binds to that single store and disables harness switching
  (`harness_switchable: false` in `GET /api/meta`; requests naming another
  harness return `409 Conflict`).
- **Write serialization**: Mutating store jobs (`POST /api/analyze`, Slice 3)
  acquire a per-harness in-flight guard (`Mutex<HashSet<Harness>>`) so only one
  writer runs per store at a time, using `OpenMode::ReadWrite` on a worker
  thread while readers continue against SQLite's `busy_timeout`.

### Error Handling & Response Hygiene
The Web layer uses a dedicated `WebError` enum (implementing `Display` +
`Error` + `status_code()`) rather than string-matching `anyhow::Error`:
- `BadRequest` (`400`), `Unauthorized` (`401`), `Forbidden` (`403`),
  `NotFound` (`404`), `Conflict` (`409`), `PayloadTooLarge` (`413`),
  `Internal(anyhow::Error)` (`500`).
- `Internal` logs details to stderr and returns a generic safe message to the
  client so internal OS paths or SQLite diagnostics never leak into HTTP
  responses.

## Command Contract

```text
saniwalens web [--port <PORT>] [--no-open] [--frozen] [--db <path>]
```

Global flags (`--harness`, `--profile`, `--language`) resolve through the exact
same precedence chain as every other command (`cli.md`).

- **`--port <PORT>`**: Optional loopback port (default `0`, meaning OS-assigned
  ephemeral port). Always binds to `127.0.0.1:<port>` — never `0.0.0.0`.
- **`--no-open`**: Start the server and print the launch URL on stderr without
  launching the system browser (essential for SSH/headless/CI/tests).
- **`--frozen`**: Skip startup auto-refresh and open the store read-only;
  mutating endpoints (`POST /api/analyze`, `POST /api/optimize/*`) return
  `409 Conflict` explaining that the server is running in frozen mode.
- **Subcommand partition**: `web` carries no `--last` flag (time windows are
  selected interactively per request), so it joins `WHOLE_HISTORY` in
  `tests/cli_help_golden.rs`.
- **Browser launch**: Uses platform-native launcher (`open` on macOS,
  `xdg-open` on Linux, `cmd /c start` on Windows); launch failure is non-fatal
  and prints the URL on stderr.
- **Shutdown**: Exits cleanly on `SIGINT` / `SIGTERM`, signaling both the HTTP
  accept loop and any active SSE streams via a shared `Arc<AtomicBool>`
  shutdown flag.

## Minimal-Crate & Threading Policy

`saniwalens` is synchronous end-to-end (`rusqlite` + std I/O) and serves one
local user, so pulling in an async runtime (`tokio` / `axum` / `hyper`) is an
unjustified dependency cost.

- **Crate gate**: Every added crate (HTTP server, CSPRNG, signal handling) must
  pass `cargo deny check` with **zero new exceptions** in `deny.toml` (no
  unmaintained advisories, no duplicate crate versions, only permitted SPDX
  licenses).
- **Selected crates (verified 2026-11-28 against `deny.toml` via isolated spike)**:
  - `tiny_http = "0.12"` (`v0.12.0`): synchronous HTTP/1.1 server (+3 new lock
    crates: `ascii`, `chunked_transfer`, `httpdate`; reuses `log`).
  - `getrandom = "0.4"` (`v0.4.3`): OS CSPRNG without hand-written `unsafe` FFI
    (0 new lock crates; matches the version already in `Cargo.lock`).
  - `ctrlc = { version = "3", features = ["termination"] }` (`v3.5.3`):
    cross-platform `SIGINT`/`SIGTERM` shutdown (+6 lock crates on macOS/Unix:
    `ctrlc`, `nix`, `dispatch2`, `block2`, `objc2`, `objc2-encode`).
  - Combined result: `cargo deny check` passed (`advisories ok, bans ok,
    licenses ok, sources ok`) with zero new version duplicates and zero
    `deny.toml` changes.
- **Bounded threads & non-blocking SSE**:
  - Normal HTTP requests are dispatched to a bounded worker pool so one slow
    query cannot stall others.
  - Long-lived SSE streams (`GET /api/jobs/:id/events`, Slice 3+) run on a
    separate bounded pool (e.g. max 4 concurrent streams) and read from their
    event channel with a short `recv_timeout` (e.g. 250 ms) that checks the
    shared shutdown `AtomicBool` and yields EOF (`Ok(0)`) on shutdown. This
    prevents SSE connections from starving regular API requests or hanging
    process exit.

## Security Model

Because the server exposes local read access to derived session metrics and
(in later slices) mutating actions (`analyze`, `config.toml`, `optimize`), it
must defend against malicious web pages open in other browser tabs (CSRF and
DNS rebinding) and local argv snooping:

1. **Loopback bind only**: Bind strictly to `127.0.0.1`. No `--host` /
   `0.0.0.0` flag is offered.
2. **Typed session token & one-time launch exchange**:
   - The server generates a 256-bit CSPRNG `SessionToken([u8; 32])` whose
     `Debug` implementation prints `"[REDACTED]"` so it cannot be logged by
     mistake.
   - To avoid exposing the long-lived session token in OS process arguments
     (`ps` on shared Unix hosts when invoking `open` / `xdg-open`), browser
     launch passes a **single-use, short-lived (30 s) exchange code** via URL
     fragment (`http://127.0.0.1:<port>/#exchange=<hex>`).
   - On page load, the frontend immediately clears `location.hash` via
     `history.replaceState`, calls `POST /api/auth/exchange` once to trade the
     code for the real session token, and keeps the session token only in JS
     memory (`X-Saniwalens-Token: <hex>` on every `/api/*` request).
   - `--no-open` prints a single-use exchange URL on stderr; tests and manual
     re-opens can also request/pass the token via the same exchange contract.
   - Token verification compares fixed-length decoded bytes in **constant time**
     (non-short-circuiting XOR accumulation with `std::hint::black_box`, or
     `subtle`). Missing or invalid tokens return `401 Unauthorized`.
3. **Host header verification (DNS rebinding defense)**:
   - Every request whose `Host` header is not exactly `127.0.0.1:<port>` or
     `localhost:<port>` (case-insensitive hostname, exact port match) is
     rejected with `403 Forbidden`.
4. **Origin verification on mutations**:
   - Every non-`GET`/`HEAD` request must carry an `Origin` header matching
     `http://127.0.0.1:<port>` or `http://localhost:<port>`; missing or
     mismatched `Origin` fails with `403 Forbidden`.
5. **Request body size limit**:
   - Every request body read is bounded via `Read::take(MAX_BODY_BYTES + 1)`
     (default `64 KiB` for JSON control endpoints); exceeding the cap fails
     immediately with `413 Payload Too Large`.
6. **Strict offline CSP & headers**:
   - Responses carry:
     - `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'`
     - `X-Content-Type-Options: nosniff`
     - `Cache-Control: no-store` on all `/api/*` responses
7. **Privacy & output hygiene**:
   - Raw transcript secrets are never added to the store
     (`.claude/rules/session-data-privacy.md`).
   - All dynamic text rendered in HTML/SVG uses DOM text APIs
     (`textContent` / `createElementNS` / escaped attributes), never raw
     `innerHTML` interpolation.

## Frontend Architecture & Packaging

- **Zero-build vanilla ES Modules**: Modular files (`index.html`, `styles.css`,
  `app.js`, `api.js`, `i18n.js`, `charts/*.js`, `views/*.js`) embedded in the
  binary via `include_str!` and served under `/` and `/assets/*`.
- **Nix / crate packaging contract**: Because `craneLib.filterCargoSources`
  only keeps Cargo/Rust files, `flake.nix`'s `proseSources` filter MUST
  include the embedded web asset tree so `nix build` matches `cargo build`.
- **Developer workflow**: An opt-in dev override (`SANIWALENS_WEB_DEV_DIR`)
  allows serving assets directly from disk for instant browser-reload iteration
  without recompiling Rust. In normal runs, only embedded assets are served.
- **Visualization**: Custom inline SVG components (stacked bars, 2x2 scatter /
  bubble plots, line/bar trends, heatmaps) with interactive hover tooltips,
  click-to-explain side panels, and keyboard accessibility. Zero external
  libraries or CDNs.
- **Export**: Users can download the current view snapshot as a self-contained
  single HTML file directly from the browser (Slice 2).

## Language & Explanation Model (`en` | `ja`)

- **Initial language**: Resolved identically to the CLI (`--language` >
  `config.toml` > OS locale > `en`; `cli.md`). Returned by `GET /api/meta`.
- **Live switching**: Top-bar `EN / JA` toggle switches all headings, prose
  explanations, action suggestions, and glossary tooltips immediately without
  reloading data.
- **Persistence**: An optional "Save as default" action writes `language` to
  `config.toml` via the existing safe TOML upsert seam (Slice 3).
- **Data vs. prose separation**: API responses carry structured domain facts
  (enums, counts, tokens, file paths, scope labels, evidence keys); the
  frontend `i18n` catalog renders human-readable explanations in the active
  language so English and Japanese stay structurally identical.

## API Surface Overview

All API endpoints live under `/api/` and return `application/json` (except SSE
streams). Errors return `{ "error": { "code": "...", "message": "..." } }`.
Query parameters are percent-decoded before parsing.

### Auth & Meta (Slice 1)
- `POST /api/auth/exchange`: Trades a single-use, unexpired exchange code for
  the active session token (`401` on invalid/expired/reused code; `Origin`
  verified).
- `GET /api/meta`: Active harness, available harnesses, `harness_switchable`,
  profiles, resolved language + source, store path & freshness, frozen flag,
  known projects.

### Read Endpoints (Slices 1-2)
- `GET /api/views/doctor?harness=&scope=&last=&since=&until=`: Structured
  health check findings (global + per-project), session stats, cost summary.
- `GET /api/views/overhead?harness=&last=&since=&until=`: Session-start context
  floor reconciled against readable config surfaces.
- `GET /api/views/waste?harness=&scope=&last=&since=&until=`: Ranked config
  cleanup opportunities with savings and evidence.
- `GET /api/views/inventory?harness=&scope=&last=&since=&until=`: Full catalog
  x usage rows (feeds the 2x2 Config x Usage map and filterable table).
- `GET /api/views/failures`, `/stuck`, `/trend`, `/usage`, `/models`,
  `/sessions`, `/prompts` (Slice 2): Remaining curated views.
- `POST /api/sql` (Slice 2, read-only): Execute arbitrary read-only SQL against
  `OpenMode::ReadOnly` with the same row cap as `saniwalens sql`.

### Action Endpoints (Slices 3-4)
- `POST /api/analyze` + `GET /api/jobs/:id/events` (Slice 3): Trigger
  incremental `analyze` for the selected harness and stream progress/stats.
- `GET /api/config` & `POST /api/config` (Slice 3): Inspect and update
  `config.toml` (`default_harness`, `language`, `profiles`).
- `GET /api/cleanup` & `POST /api/cleanup` (Slice 3): List and prune saved
  plans and backups via the existing `cli::cleanup` seam.
- `POST /api/optimize/briefing`, `POST /api/optimize/plan`,
  `POST /api/optimize/apply`, `POST /api/optimize/rollback` (Slice 4):
  Preview briefings, run headless plan generation with SSE streaming, review
  per-file diffs visually, apply selected items with backups, and roll back
  from `$XDG_STATE_HOME/saniwalens/backups/`.

## Vertical Slice Roadmap

| Slice | User-Visible Value | Scope |
| --- | --- | --- |
| **Slice 1 (MVP)** | Launch `saniwalens web`, inspect visual Health Check, Overhead stacked bar, and Config x Usage 2x2 map with `en`/`ja` explanations and interactive harness/scope/window filters. | Server + security foundation (one-time exchange, `Host`/`Origin`, body limit, CSP, `WebError`), `/api/meta`, typed payloads for `doctor`/`overhead`/`waste`/`inventory`, core SVG charts, inline glossary tooltips, `en`/`ja` toggle. |
| **Slice 2** | Deep-dive every remaining view (`failures`, `stuck`, `trend`, `usage`, `models`, `sessions`, `prompts`), run read-only SQL queries, and export a single-file HTML snapshot. | Remaining read APIs, trend/timeline/friction charts, SQL explorer with presets, HTML snapshot download. |
| **Slice 3** | Keep data fresh and manage saniwalens settings directly from the browser. | `POST /api/analyze` + bounded SSE progress, `config.toml` GUI editor (harness/language/profiles), `cleanup` manager. |
| **Slice 4** | Act on optimization findings safely from the browser with visual diffs and one-click backup/rollback. | Briefing viewer, `optimize` plan streaming, interactive diff review, selective apply & backup restore, copyable interactive launch command. |

## Verification Strategy

- **Unit tests (socket-free via `RawRequest` / `RawResponse`)**:
  `SessionToken` redaction and constant-time verification, one-time exchange
  expiry & replay rejection, `Host`/`Origin` validation, request body cap
  (`413`), percent-decoding & query parameter parsing, `WebError` status
  mapping & internal-error redaction, `--frozen` / `--db` conflict guards,
  typed view-payload parity with CLI JSON, i18n key parity (`en` vs `ja`).
- **Integration tests**: Real server bound to `127.0.0.1:0` against a synthetic
  SQLite fixture verifying HTTP status codes, JSON contracts, CSP/security
  headers, concurrent read requests across harnesses, and clean shutdown via
  `ServerHandle`.
- **E2E tests**: Launch the compiled binary with `web --no-open --port 0`,
  extract the printed URL + exchange code from stderr, exchange for a session
  token, verify `/` and `/api/views/doctor` respond cleanly, and confirm clean
  shutdown.
- **Gates**: `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`,
  `cargo test`, and `cargo deny check`.
