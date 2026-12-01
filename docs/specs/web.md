# Web GUI Specification (`saniwalens web`)

`saniwalens web` adds an interactive, visual, browser-based explanation and
operation surface on top of the existing SQLite store (`architecture.md`).
Where the CLI/TUI excels at fast terminal triage and scripting, the Web GUI
makes the **catalog x usage** model immediately intelligible to humans through
visual explanations (charts, annotated breakdowns, inline glossary tooltips,
and guided drill-downs) and lets users act on findings directly from the
browser.

This specification defines the design intent and contract for `saniwalens web`.
Code lands in vertical slices (Slices 1-4 are landed; see the roadmap
below); existing specs (`architecture.md`, `cli.md`, `harness.md`) are updated
alongside each slice's implementation PR per `.claude/rules/spec-sync.md`.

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
    db --> core["pure core + typed view payloads<br/>(core::* ・ cli/views/* ・ WindowMeta)"]
    core --> cli["cli / tui<br/>(tables ・ markdown ・ json)"]
    core --> web["web core<br/>(src/web/{mod,api,auth,http,jobs,query,assets}.rs)"]
    web <--> http["thin HTTP adapter<br/>(src/web/server.rs / tiny_http)"]
    http <--> browser["local browser<br/>(src/web/assets/* ES modules + SVG)"]
```

### Single Source of Truth for View Data
CLI `--format json` and Web `/api/views/*` MUST derive from the same **typed
`Serialize` payload structs** (following the pattern in
`src/cli/views/trend.rs`), not ad-hoc `serde_json::Value` mutation. Pure joins
stay in `core` per `.claude/rules/pure-join-placement.md`; typed view payload
structs and builders (`DoctorPayload`, `OverheadPayload`, `WastePayload`,
`InventoryPayload`, `FailuresPayload`, `StuckPayload`, `TrendPayload`,
`UsageSkillsPayload` / `UsageByTimePayload`, `ModelsPayload`,
`SessionsPayload`, `PromptsPayload`, plus `WindowMeta` in `src/cli/window.rs`)
live in their owning view modules (`src/cli/views/doctor.rs`,
`src/cli/views/overhead.rs`, `src/cli/views/waste.rs`,
`src/cli/views/inventory.rs`, `src/cli/views/failures.rs`,
`src/cli/views/stuck.rs`, `src/cli/views/trend.rs`, `src/cli/views/usage.rs`,
`src/cli/views/models.rs`, `src/cli/views/sessions.rs`,
`src/cli/views/prompts.rs`) and are shared by both CLI JSON output and
`src/web/api.rs`. (`WastePayload::cli_json` omits `unresolved_rules` to
preserve the CLI JSON contract where those ride stderr, while
`/api/views/waste` includes them.) The Web layer must never shell out to the
CLI binary or parse terminal tables.

### Module & HTTP-Library Isolation
- `src/cli/mod.rs` carries only `Command::Web(crate::web::WebArgs)` and a
  single dispatch call to `crate::web::run_web`, respecting the line-budget
  tripwire (`tests/cli_mod_line_budget.rs`).
- Server routing (`src/web/mod.rs`), HTTP value types and security headers
  (`src/web/http.rs`), auth and `Host`/`Origin` enforcement (`src/web/auth.rs`),
  query parsing including percent-decoding (`src/web/query.rs`), typed API
  handlers (`src/web/api.rs`), and embedded asset serving (`src/web/assets.rs`)
  operate over internal value types (`RawRequest` / `RawResponse`, `Method`,
  `WebError`) with **zero dependency on `tiny_http`**. This keeps all security
  and API contracts unit-testable without sockets and confines `tiny_http`
  exclusively to `src/web/server.rs` (mirroring
  `.claude/rules/format-isolation.md`).

### Store Ownership & Concurrency Model
`Store` wraps `rusqlite::Connection` (`Send`, `!Sync`), and each harness owns a
separate SQLite file (`harness.md`). Holding one `Mutex<Session>` across the
server would serialize concurrent reads and block during `analyze`.

- **Stateless per-request read opens**: `Arc<WebState>` (`src/web/mod.rs`) holds
  owned startup configuration (`EnvRoots`, `home`, `default_harness`,
  `config_db`, optional `explicit_db`, `frozen`, `initial_language`,
  `language_source`, `bound_port`, `SessionToken`, `ExchangeStore`, optional
  `dev_assets_dir`, clock `now`) and **never holds an open `Store`**. Startup
  (`run_web` in `src/web/server.rs`) opens and drops `Session::open_read` up
  front to refresh/validate the store; each read API request borrows a fresh
  `SessionEnv` from `WebState::session_env()` and opens the target harness's
  store with `OpenMode::ReadOnly` (validated by `guard_harness`) for the
  duration of that request.
- **Unanalyzed harnesses in switchable mode**: When `--db` is not locked and a
  secondary harness's SQLite file does not yet exist on disk, API handlers
  return `200 OK` with `store_exists: false, empty: true` instead of failing or
  creating an empty database.
- **Configured `db` gates to the default harness**: A `db` written in
  `config.toml` (`WebState::config_db`) names ONE harness's store file, so every
  store-resolving route (read opens, `POST /api/analyze`,
  `POST /api/optimize/plan`) applies it only when the target harness equals the
  default (`web::config_db_for_harness`); a switched harness resolves to its own
  per-harness file. With a configured `db`, a switched harness without its own
  store is answered `404 store_not_found` — analyze and plan never open (and
  analyze's `ReadWrite` never materializes) the configured path for another
  harness. The default harness's behavior, including bootstrapping its
  configured store, is unchanged.
- **Explicit `--db` lock**: When `--db <path>` is passed explicitly, the server
  binds to that single store and disables harness switching
  (`harness_switchable: false` in `GET /api/meta`; requests naming another
  harness return `409 Conflict` with error code `harness_locked`).
- **Write serialization**: Mutating store jobs (`POST /api/analyze`, Slice 3
  Task 1 ― Landed) acquire a per-harness in-flight guard
  (`Mutex<HashSet<Harness>>`) so only one writer runs per store at a time,
  using `OpenMode::ReadWrite` on a worker thread while readers continue
  against SQLite's `busy_timeout`. Jobs live in a shared registry
  (`web/jobs.rs`: at most 32 retained, per-harness exclusion, token-authenticated
  SSE subscription replaying history then live events) and never hold an open
  `Store`: the worker snapshots the store path and `projects_dir` (via a
  short-lived `OpenMode::ReadOnly` open) and runs `Harness::analyze` on its own
  thread.
- **Progress digest (every long-running job)**: A running job never stays
  silent for more than 2 s, because silence is what makes a user reload or
  reach for the terminal to check whether anything is happening. The
  pipelines report stages and counts through the `ProgressSink` trait (the
  pure core stays I/O-free; the CLI passes `NoProgress`): analyze reports
  `prepare` (guard, input listing) → `read` with `done/total` over the
  candidate list (each source's read, event generation, and ingest happen
  per source inside this stage — splitting them would flip the stage once
  per source and defeat the throttle) → `surfaces` (config catalog) →
  `store` (catalog and meta writes); a plan job reports `prepare` →
  `advisor` with a running tool-event tally and the tool marker as `detail`.
  The pure `Digest` (`src/core/progress.rs`, clock injected) sends a stage
  change at once, folds same-stage updates to at most one frame per 250 ms
  window (the rate cap that keeps a burst of hundreds of updates a second
  readable) while batching every `detail` reported in that window into the
  frame's `details` (at most 64, newest kept), so the cap thins counts but
  never drops a tool marker in normal runs, and after 1.5 s without a frame
  emits a heartbeat restating the stage with its elapsed time. The
  heartbeat fires at 1.5 s rather than at the 2 s promise itself because the
  ticker wakes late by scheduling jitter and the frame still has to cross the
  stream; firing exactly at 2 s made every quiet gap land just over it. The web shell (`ProgressPump`,
  `src/web/progress.rs`) owns the clock and a ticker thread that sleeps to the
  digest's next due time; the worker drops the pump before recording the
  terminal, which stops and joins the ticker and then flushes the frame the
  folding window still holds (so the last 250 ms of tool markers reach the
  stream before the terminal), and the registry also drops any frame pushed
  after the terminal, so no heartbeat trails the end of a stream.
  Frames carry only the stage, counts, elapsed time, and the fixed-vocabulary
  tool marker — never a path or a prompt body. The replay history is shaped
  for late subscribers rather than as a log: heartbeats are live-only, and
  each stage keeps its entry frame plus its latest count-only update, so an
  analyze (which reports no tool markers) stays far below the 32-event cap
  and replays from `started` without a flood of beats. A frame carrying tool
  markers is always kept, because those markers are the plan tail a
  reconnecting reader rebuilds; a plan run with more than about 30 such
  frames therefore drops its oldest history, `started` included, and a late
  subscriber replays only the newest 32 events. Apply and rollback are synchronous requests answered in one
  response, not jobs, so they have no stream to digest.
- **Job terminal guarantee**: A started job always reaches a true terminal
  event (`done` or `error`) no matter how it fails, because a stuck spinner
  forces the user to guess whether the job is alive. The registry, not the
  worker's discipline, owns the invariant: workers run inside
  `JobManager::run_terminal_guarded`, whose `catch_unwind` turns a panic into
  the generic safe `error` terminal (panic details ride stderr only) with the
  in-flight guard released; history eviction never picks a non-terminal job,
  so a running record survives until its terminal event (the cap holds by
  evicting the oldest *terminal* job — per-harness exclusion guarantees one
  exists once the registry is over cap); and degraded id generation folds a
  process-local counter into the clock nanos, so even a failed CSPRNG and a
  frozen clock cannot collide two jobs onto one record. Terminal events carry
  `kind: "analyze" | "plan"`: a plan `done` is not an analyze result, so its
  zeroed stats are never rendered as session statistics. SSE stream slots are
  claimed and the subscription registered atomically under one manager-lock
  hold (`JobManager::subscribe_sse`), so a full pool answers `429` without
  registering a subscriber nobody owns, and a concurrent job-start's eviction
  can never land between the claim and the registration to turn a subscribable
  terminal job into a spurious `404`.
- **Structured failure report (no trip to the terminal)**: A failure the
  browser only learns as "failed" sends the user to the server's stderr to
  find out why, so every failure that reaches stderr also reaches the page as
  a `failure` object — `category` (what went wrong), `action` (what to do
  next), `retryable`, and a redacted one-line `cause`
  (`src/web/failure.rs`). Classification is typed, never prose: the error
  chain's `rusqlite` codes (`DatabaseBusy` / `DatabaseLocked` → `store_busy`,
  `CannotOpen` → `store_unavailable`, `ReadOnly` / `PermissionDenied` →
  `permission_denied`), `std::io::ErrorKind` (`PermissionDenied`,
  `NotFound` → `input_unreadable`), and the plan's structured error codes
  (`plan_timeout` → `timeout`, `plan_interrupted` → `interrupted`,
  `plan_over_budget` → `over_budget`, `plan_format` / `plan_truncated_log` /
  `empty_plan` → `plan_unusable`, `advisor_failed` → `advisor_failed`);
  anything else is `internal`. One pure table (`recommended_action`) maps a
  category to its action and retryability, and the browser renders both in
  the active language. The `error` terminal carries `failure` for analyze
  and plan jobs alike; the cause is redacted **before** the event enters the
  registry, because the replay history would otherwise hold the raw text for
  every late subscriber: the store path and home directory are replaced
  verbatim (`[store]`, `[home]`) and remaining path shapes masked (`[path]`)
  by `redact_paths` — the same rule the SQL error scrub uses — then the
  cause is capped at 300 characters. An analyze cause is the redacted error
  chain (I/O and SQLite errors carry paths at most); a plan cause is the
  typed safe message only, because advisor output can carry prompt bodies
  that no path rule recognizes; a `config_error` cause keeps only the first
  line of each error in the chain, because a TOML parse error quotes the
  offending source line and a relative value on it (`db = "clients/…"`) is
  not path-shaped enough to mask. Failures outside a job reach the page too:
  `GET /api/meta` carries `config_error` when `config.toml` could not be
  read (the best-effort degrade above), and `health` — the most recent
  server-internal faults (accept errors and listener rebuilds, thread spawn
  failures, apply temp-file cleanup failures; bounded to 8, redacted on
  record) — so a degraded server shows a banner rather than only a stderr
  line. Each `health` record also carries `recorded_at_ms` (epoch
  milliseconds, stamped only at the record moment in `record_server_fault`):
  the banner states how long ago the latest fault happened, so a fault that
  has already recovered reads as old instead of asking for a restart. Only
  the health log records, so only its entries carry the field; failures
  outside it (job failures, config errors, HTTP error envelopes) keep the
  wire shape they always had, and the page falls back to the count-and-cause
  banner when the field is absent. An `Internal` HTTP error keeps its generic
  message and adds a `failure` with the typed category only (Error Handling
  below).

### Error Handling & Response Hygiene
`src/web/http.rs` defines a dedicated `WebError` enum (implementing `Display` +
`Error` + `status_code()` + `error_code()`) rather than string-matching
`anyhow::Error`:
- `BadRequest` (`400`), `Unauthorized` (`401`), `Forbidden` (`403`),
  `NotFound` / `ResourceNotFound` (`404`), `MethodNotAllowed` (`405`),
  `RequestTimeout` (`408`), `Conflict` (`409`), `PayloadTooLarge` (`413`),
  `TooManyRequests` (`429`, SSE subscriber pool full), `Internal(anyhow::Error)`
  (`500`).
- `Internal` logs details to stderr (`saniwalens web: internal error: ...`) and
  returns a generic safe message (`"internal server error"`) to the client so
  internal OS paths or SQLite diagnostics never leak into HTTP responses. The
  envelope adds `failure` (structured failure report above) whose category is
  classified from the typed chain and whose cause stays the generic message:
  the page learns what kind of failure it was and what to do, never the
  internals.

## Command Contract

```text
saniwalens web [--port <PORT>] [--no-open] [--frozen] [--db <path>]
```

Global flags (`--harness`, `--profile`, `--language`) resolve through the exact
same precedence chain as every other command (`cli.md`).

- **`--port <PORT>`**: Optional loopback port (default `0`, meaning OS-assigned
  ephemeral port). Always binds to `127.0.0.1:<port>` ― never `0.0.0.0`.
- **`--no-open`**: Start the server and print the launch URL on stderr without
  launching the system browser (essential for SSH/headless/CI/tests).
- **`--frozen`**: Skip startup auto-refresh and open the store read-only;
  mutating endpoints (`POST /api/analyze`, `POST /api/config`,
  `POST /api/cleanup`, `POST /api/optimize/*`, Slices 3-4)
  return `409 Conflict` explaining that the server is running in frozen mode.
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
  - `src/web/server.rs` dispatches normal HTTP requests to a bounded worker
    pool (`4` worker threads, queue bound `16`, `200 ms` accept poll interval)
    so one slow query cannot stall others, with `SIGINT`/`SIGTERM` handlers
    installed before printing the launch URL on stderr. Every remaining
    blocking wait is bounded by an injected `WebTimeouts` budget (`body_read`
    default `10 s`, `sse_write` default `5 s`; tests inject millisecond
    budgets), because `tiny_http 0.12` exposes no socket timeouts and an
    unbounded wait lets one client pin a thread forever.
  - Request bodies are read on a helper thread under a `body_read` deadline
    (`read_body_with_deadline`): a client that sends headers and stalls frees
    its worker at the deadline, and a body that arrives late is answered with
    `408 Request Timeout` (`code: body_read_timeout`) and a closed socket. A
    declared body above `MAX_BODY_BYTES` takes the fast path (the router
    answers `413`); bodies `tiny_http` already buffered are unaffected. The
    reader thread itself is detached and lives until the body completes or
    the socket closes: the deadline frees the request worker, not the
    reader, so a client that never stops sending pins only its own reader
    thread and socket — bounded by the peer, acceptable for a loopback-only
    server behind the token gate.
  - Long-lived SSE streams (`GET /api/jobs/:id/events`, Slice 3 Task 1 ―
    Landed) run on a separate bounded pool (max 4 concurrent streams, enforced
    by the registry; excess streams get `429 Too Many Requests`) and pull one
    frame at a time from their event channel with a short `recv_timeout`
    (250 ms) that checks `ServerHandle::shutdown_flag()` (`Arc<AtomicBool>`)
    and ends the stream on shutdown. This prevents SSE connections from
    starving regular API requests or hanging process exit. Because
    `tiny_http`'s `respond` buffers the whole chunked body before flushing,
    the SSE thread instead takes `into_writer` and frames chunks itself,
    flushing headers and every event (`text/event-stream`, `no-store`,
    `X-Accel-Buffering: no`) as they arrive. The connection write itself runs
    on a dedicated writer thread per stream; the producer hands pre-encoded
    units to it through a bounded channel and abandons the stream when one
    hand-off exceeds the `sse_write` deadline, freeing the stream slot. The
    deadline is per write unit, never per frame interval, so a quiet stream
    waiting for its next job event is never misread as a stall.
  - The accept loop records accept errors and rebuilds the listener on the
    same loopback address (explicit `TcpListener::bind` + `Server::from_listener`,
    so the socket is OS-assigned once and re-bound after failures) instead of
    ending acceptance: `tiny_http 0.12`'s internal accept thread stops on the
    first accept error, so swallowing `Err` would leave the port closed with
    the process still running. Only a failed rebuild stops the server
    explicitly. Shutdown joins all threads and completes within bounded time
    even with stalled SSE readers and a running job (the shutdown flag plus
    the per-write deadline end every stream).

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
     code for the real session token, and keeps the session token in JS
     memory plus that tab's `sessionStorage` (key `saniwalens:session`), sent
     as `X-Saniwalens-Token: <hex>` on every `/api/*` request — never as a
     cookie, never in a URL.
   - `--no-open` prints a single-use exchange URL on stderr; tests and manual
     re-opens can also request/pass the token via the same exchange contract.
   - **Reconnect without the terminal.** A reload drops JS memory, and the
     launch code expires after 30 s and is single-use, so a memory-only token
     sent every reloading user back to the terminal for a new URL. Two
     designs were weighed. A server-side re-issue endpoint would have to hand
     a fresh credential to a caller that presents none; `Host` / `Origin`
     checks stop pages of other origins (CSRF, DNS rebinding) but not another
     local process or user, which forges both headers freely — so any
     credential-free re-issue collapses the token into "whoever can reach
     loopback", the very argv-snooping threat the exchange code exists to
     block. Re-issue is therefore not offered. Tab-scoped `sessionStorage`
     keeps every boundary: only scripts of the exact origin
     `http://127.0.0.1:<port>` can read it (a rebinding page runs under the
     attacker's hostname origin and is still refused by the `Host` check);
     it is never attached to a request automatically, so the header-token
     CSRF defense is unchanged; and the token is valid exactly as long as
     the server process runs, so a stored token is worthless to a restarted
     server or any later listener on the same port. Its storage is scoped to
     the tab but not bounded by it: duplicating a tab copies the tab's
     `sessionStorage` into the new one, and browser session restore can
     write it to the user's profile on disk and bring it back after the
     browser restarts — both stay inside the user's own account, the trust
     boundary the loopback server already assumes. There is no logout: the
     page drops the stored token only when the server answers `401`, and
     stopping the server is what ends a session. The residual risk is
     script running on the dashboard origin, which could read JS memory
     just the same and which the strict CSP and DOM-text-only rendering
     (items 6 and 7) close.
   - **Boot order** (`boot` in `src/web/assets/app.js`): a launch code is
     exchanged first; when it is rejected (expired or spent) and the tab
     holds a stored token, the tab resumes with that token. Without a code,
     a stored token resumes the session through a visible `reconnect` boot
     phase. Only when the stored token itself is refused (`401`: the server
     restarted and minted a new token) or the server cannot be reached does
     the page show the **reconnect screen**, which says which of the two
     happened. A failed fetch or a job stream (analyze or plan) that ends
     without its terminal frame only *suggests* the server is gone; one short
     `/api/meta` probe (`probeServer` in `src/web/assets/api.js`) decides, so
     a single dropped request on a live server keeps the dashboard (an
     analyze rejoins its stream, a plan offers to fetch its result) while a
     stopped server lands here instead of on a generic failure. The screen
     drops the dead token, offers a retry, and keeps the launch-URL paste
     field — a restarted server holds a secret the browser
     has never seen, so its new launch URL is the one unavoidable trip to the
     terminal.
   - Token verification compares fixed-length decoded bytes in **constant time**
     (non-short-circuiting XOR accumulation with `std::hint::black_box`, or
     `subtle`). Missing or invalid tokens return `401 Unauthorized`.
3. **Host header verification (DNS rebinding defense)**:
   - `validate_host` (`src/web/auth.rs`) rejects any request whose `Host` header
     is missing, duplicated (`single_header` in `src/web/server.rs`), or not
     exactly `127.0.0.1:<port>` or `localhost:<port>` (case-insensitive
     hostname, exact port match, no leading zeros) with `403 Forbidden`.
4. **Origin verification on mutations**:
   - Every non-`GET`/`HEAD` request must carry a single `Origin` header matching
     `http://127.0.0.1:<port>` or `http://localhost:<port>`; missing,
     duplicated, or mismatched `Origin` fails with `403 Forbidden`.
5. **Request body size limit**:
   - Every request body read is bounded via `Read::take(MAX_BODY_BYTES + 1)`
     (`MAX_BODY_BYTES = 64 KiB` in `src/web/http.rs`, plus `body_length()`
     pre-check in `src/web/server.rs`); exceeding the cap fails immediately
     with `413 Payload Too Large`.
6. **Strict offline CSP & headers**:
   - Responses carry (`apply_security_headers` in `src/web/http.rs`):
     - `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'`
     - `X-Content-Type-Options: nosniff`
     - `Cache-Control: no-store` on all `/api/*` responses
   - **CSP & asset consistency**: `script-src 'self'` (no nonce, hash, or
     `'unsafe-inline'`) disables every inline script body in all browsers, so
     `index.html` must carry no src-less `<script>` element: all page scripts
     load as external `/assets/*` files served from the `ASSETS` table. The
     boot progress logic (phase display, elapsed seconds, the 15 s
     "reload this tab" recovery hint) lives in `/assets/boot.js` — a plain,
     dependency-free, non-module script placed at the body end before the app
     module, so it runs under the strict CSP and cleans up its intervals once
     the boot screen goes away. Invariant tests in `src/web/assets.rs` pin
     this pairing: no inline script in `index.html`, `boot.js` served as
     `application/javascript; charset=utf-8` with its `data-boot-phase` /
     15 s hint / `clearInterval` markers, and `script-src` staying exactly
     `'self'`. Adding a new page script means adding it to `ASSETS` and the
     enumeration tests together; loosening the CSP to "fix" a dead inline
     script is never an option — externalize the script instead.
7. **Privacy, path-traversal, & output hygiene**:
   - Raw transcript secrets are never added to the store
     (`.claude/rules/session-data-privacy.md`).
   - `sanitize_static_path` (`src/web/assets.rs`) rejects `..`, `.`,
     backslashes, and NUL bytes after percent-decoding, and dev-mode file reads
     canonicalize and enforce `starts_with(&base)` to block symlink escapes.
   - All dynamic text rendered in HTML/SVG uses DOM text APIs
     (`textContent` / `createElementNS` / `setAttribute`), never raw
     `innerHTML` / `outerHTML` / `document.write` / `insertAdjacentHTML`
     interpolation (enforced by unit tests in `src/web/assets.rs`).

## Frontend Architecture & Packaging

- **Zero-build vanilla ES Modules**: Flat modular files under
  `src/web/assets/` (`index.html`, `styles.css`, `app.js`, `api.js`, `i18n.js`,
  `charts.js`, `charts_extra.js`, `views.js`, `views_extra.js`, `export.js`)
  embedded in the binary via `include_str!` in `src/web/assets.rs` and served
  under `/` (`/index.html`) and `/assets/*`.
- **Nix / crate packaging contract**: Because `craneLib.filterCargoSources`
  only keeps Cargo/Rust files, `flake.nix`'s `proseSources` filter includes
  `src/web/assets` and `src/web/assets/` so `nix build` matches `cargo build`.
  `Cargo.toml` does not exclude `src/web/assets/`.
- **Developer workflow**: An opt-in dev override (`SANIWALENS_WEB_DEV_DIR`)
  allows serving assets directly from disk for instant browser-reload iteration
  without recompiling Rust. In normal runs, only embedded assets are served.
- **Navigation & Visualization**: Six-tab dashboard (`Overview`, `Trend`,
  `Friction & Stuck`, `Usage / Models / Sessions`, `Prompts`, `SQL Explorer`).
  Custom inline SVG components in `src/web/assets/charts.js` (overhead stacked
  bar + per-project floors, Config x Usage 2x2 scatter map with Prune zone,
  hover/click inspection) and `src/web/assets/charts_extra.js` (trend delta
  diverging bars, failure category breakdown, usage time-series bars, model
  main-vs-subagent cost bars, prompt behavior mix stacked bar) pair with
  story/explorer cards in `src/web/assets/views.js` and deep-dive/SQL views in
  `src/web/assets/views_extra.js` (including curated SQL presets and a schema
  drawer), interactive glossary `?` popovers, and keyboard accessibility
  (`Escape` / click-outside dismissal). Zero external libraries or CDNs.
- **Visual design system (`styles.css` tokens)**: The dashboard is a dense
  local tool, so the visual system is built from a handful of tokens instead of
  ad-hoc values, and every styling change should reach for them first.
  - **Type scale**: exactly three body sizes as custom properties —
    `--text-xs` (13px: labels, pills, table headers, captions, chart legends),
    `--text-sm` (14px: body, tables, controls), `--text-md` (16px: section,
    card, and sub-heading titles) — differentiated further by weight and color
    only. No rendered text sits below 13px; the sole larger steps are display
    numerals (`.kpi-value`, `.workflow-num`) and the navbar wordmark. UI labels
    and table headers are sentence case (beat tags ride the dictionary's own
    sentence case; no `text-transform` re-casing).
  - **Numerals**: tabular figures via `font-variant-numeric: tabular-nums` on
    KPI values, metric cells, numeric table cells, and progress lines.
    `--font-mono` is reserved for code-shaped content (CLI commands, file
    paths, session ids, SQL, diffs, boot logs), not for counts.
  - **Color & contrast**: the palette tokens meet WCAG AA against the surfaces
    they sit on in both schemes (`--ink-subtle` and `--warn` were darkened for
    this; re-check with a contrast calculator when touching them). Semantic
    tones (`--good/--warn/--danger`) carry state, never decoration.
  - **Surfaces**: panels are the only boxed layer; inner measures (KPI strip)
    are flat cells separated by 1px dividers rather than cards inside cards.
    Bordered pills are reserved for genuine semantic status (`Live`/`Frozen`,
    severity, window clamp notices).
  - **Motion & focus**: interactive surfaces transition a fixed set of
    properties (`background-color`, `border-color`, `color`, `opacity`,
    `box-shadow`) over `--speed` (160 ms) with `--ease-out`
    (`cubic-bezier(0.22, 1, 0.36, 1)`); `@media (prefers-reduced-motion:
    reduce)` collapses animations and transitions. Keyboard focus is a visible
    2px `--accent` outline (`:focus-visible`) on every control.
  - **SVG chart text scale**: the Slice-2 charts use a 1080-unit viewBox
    (`VIEW_W` in `charts_extra.js`) so one viewBox unit is ≈1 CSS pixel at
    desktop panel width; in-SVG font sizes (11–12.5) render near their literal
    size instead of being stretched by the old 720-unit viewBox, and chart
    bars lengthen with the wider plot while labels keep a fixed column.
  - **Topbar discipline**: the control bar stays a single compact line on
    desktop — the sessions/projects counts share one pill, and the scope
    select is width-capped (`#control-scope`) so long transcript-derived
    project paths clip inside the control instead of stretching the bar.
  - **Copy separators**: UI copy carries no em-dashes; a label joins its
    explanation with `:` (en) / `：` (ja), peer items separate with `·`, and
    independent clauses split with a period or semicolon. Pills are reserved
    for genuine status; scope and metadata ride as plain muted text.
- **Async response discipline (`src/web/assets/app.js`)**: The screen must
  only ever be a response to the *current* conditions, because a late reply
  for an older harness/condition that repaints a newer screen destroys trust
  in every number shown. Every async route (view loads, SQL runs, plan
  streams, briefing fetches) therefore verifies, before writing state or
  repainting, that it still belongs to the newest request generation —
  through one pure helper pair (`isStaleGeneration`, `isCurrentPlanJob`) so
  the rule has exactly one home and no route can quietly skip it. A response
  under a superseded generation, or a plan result whose jobId is no longer
  the current plan, is dropped, never rendered (fetches are not aborted; the
  guard sits before the write). Re-issuing a briefing while one is in flight
  queues the re-request and supersedes the in-flight response instead of
  discarding it, and changing the optimize target (harness, scope, language,
  directives) invalidates the previous plan's result/selection/preview so old
  diffs can never be applied against new conditions. Within that discipline,
  typing an order into the directives editor is the one draft change that
  never repaints: the field must survive its own keystrokes (a repaint would
  destroy it mid-keystroke, drop focus out of the editor, and leave every
  character after the first nowhere to land), so the typed text rides in
  state alone while the add button follows the field in place, and the
  briefing settle that an add queued hands focus back to the emptied editor
  for the next order. Enter on the editor belongs to the composition first:
  an IME confirm Enter — keyed while the event still reports the
  composition (`isComposing`), carrying the `229` processing code, or
  landing after the browser already reported the composition ended (the
  tracked flag clears one frame late to cover that order) — adds nothing,
  and only a composition-free Enter adds the order. Pinned by
  `tests/web_asset_contracts.rs`.
- **Workflow band & in-page analyze (`src/web/assets/workflow.js`)**: The
  Overview opens with a four-step band (prepare → read → dig → optimize) that
  gives a session a working order, not another metric. Only step 1 carries a
  machine completion condition — `/api/meta`'s `session_count`, the
  filter-independent store count (the doctor's numbers are post-filter and
  would make the step lie) — while steps 2-4 are position with jump links, and
  a one-line locator under the nav takes over on every other tab; the two
  never coexist. The in-page analyze keeps its job in one module-level slot:
  `POST /api/analyze` → 202 with a job id → the shared job SSE, whose
  `progress` digest frames (above) paint a `.workflow-progress` line — the
  stage copy (`progress.stage_*`, the read stage naming the harness's unit
  noun via `progress.unit_*`), its counts, and the seconds spent in the stage
  — beside the overall elapsed-seconds copy. Both run on a 500 ms client
  timer whose interval paints only while its node stays mounted — an
  unmounted band (another tab) stops the timer instead of ticking into a
  detached node, and the next band render restarts it from `startedAt`. The
  stage and counts change only on server frames; the stage seconds run on
  locally from the last frame's `elapsed_ms`, so the line moves between
  frames without inventing progress. The terminal `done` frame's stats stay
  in the module slot and render under "Analyzed" as the run's
  sessions / events / surfaces summary (`workflow.summary`) until the next
  run starts. A page never loses a run it did not start: at boot
  `/api/meta`'s `running_jobs` names the analyze or plan holding the
  harness, and the page rejoins its stream at once — no click — so a reload
  mid-run shows the digest again within the 2-second promise (the replayed
  history restates the current stage, and the next heartbeat follows within
  1.5 s). The 2-second promise is a silence bound, not a paint deadline: it
  is measured from the running display's first paint (a reload or a click
  may take longer than 2 s to mount it on a loaded machine), and it caps the
  longest gap between successive digest updates after that first paint —
  which the 1.5 s heartbeat and the locally ticking elapsed seconds keep
  under the bound. The reload-family e2e records how long that first paint
  actually takes: the elapsed page time from the post-reload document's
  navigation start — 0 in the page's own `performance.now()` clock, so no
  Node-side time is ever mixed in — to the digest's first painted content
  (an empty mount is not a paint), attached to the junit result as a
  `first-paint-ms` annotation. The duration is a record only, never a pass
  condition: the pass window stays a generous 15-second expect, and when
  the sampler installs after the digest already painted, the record is
  marked an upper bound instead of claiming the paint time. An
  `already_running` 409 names the same job (`job_id`,
  `job_kind`, `job_started_at_ms`) for a run another client started after
  this page booted, and an analyze one is joined the same way. Either path
  counts the band's elapsed seconds from the server's `started_at_ms`, not
  from the join, so a rejoin never restarts the clock at 0. The remaining
  409 answers (`already_running` for a plan,
  `frozen_mode`, `harness_locked`) render as guidance — they name a state, not a failure —
  404 as a lost-job alert, and an `error` terminal as a `.workflow-failure`
  block: the category's cause, the recommended action, the redacted detail
  (`failureCopy` in `src/web/assets/i18n.js`), and a retry — the page
  explains the failure instead of sending the user to stderr. The terminal
  route (`workflow.cli_alt`) is a side note, never the main path: a
  collapsed `<details>` under the empty state, opened only when the in-page
  analyze is unavailable (`--frozen`). Completion reloads through the existing
  `onReload` route so the screen keeps one data path under the
  async-generation discipline above. The job registry is memory-only on the
  server and the page keeps no job across a reload; the boot rejoin above
  restores the running display, and otherwise step 1 falls back to what
  `/api/meta` says.
  On every other tab the locator's `wait_analyze` / `wait_plan` step carries
  the same digest (`.workflow-next-digest`, `formatProgressDigest`) on its
  own 500 ms timer, so the 2-second promise holds wherever the user is. Phase changes repaint by swapping the band/locator
  nodes in place, so the global render loop stays decoupled from the job.
  Dictionary coverage (`workflow.*` in en/ja) and the module's DOM-security
  invariants are pinned in `src/web/assets.rs`; the live run, frozen guard,
  and cross-tab locator by `e2e/tests/08-workflow-guide.spec.ts`; the
  locked-store failure and retry, the reload after the launch code expired,
  the reconnect screen, and the collapsed terminal note by
  `e2e/tests/12-terminal-free.spec.ts`.
- **Guided navigation: one next step (`src/web/assets/guide.js`)**: A
  first-run user stalls when several buttons compete, so every app state
  resolves to exactly one emphasized next-step CTA (`.workflow-cta`, the only
  `btn-primary` it adds); every other action on the band, locator, and empty
  states is quiet. `guide.js` is import-free and DOM-free: `deriveAppStatus`
  folds the page's data into one state — `no_store`, `empty`, `running`,
  `failed`, `done` (fresh results nobody opened), `findings` / `healthy` (the
  health check was opened, with or without flagged waste), `planning`,
  `planned`, or `unknown`. A finished analyze whose health check is still
  unread outranks any plan, because that plan was built on the data the
  analyze just replaced; starting a plan run clears that mark
  (`clearFreshResults`), because the new plan is built on the replaced data
  and is the latest work again. `nextStep` maps the state, the tab, the
  analyze blocker (`--frozen`, or a `--db` harness lock), whether
  `/api/meta` reported a `config_error`, and the number of checked plan
  changes (`selectedCount`) to `{ id, step, kind }`. `step` is the band step that
  hosts the CTA, so on Overview the band's `aria-current` follows it (fresh
  results move it to "read the health check"; opening the health check moves
  it on). `kind` is `action` (the guide renders the button), `inline` (the
  tab already shows the control, such as Generate plan or Apply selected on
  Optimize, so the guide marks that control and the locator names it with
  the same words), or `wait` (a
  running job, so there is nothing to click). A
  refused analyze never becomes the CTA: `--frozen` offers to copy the
  terminal command, and a `--db` lock offers to switch back to the pinned
  harness. A failed analyze retries, because every category an analyze is
  classified into is retryable. Before an analyze or its retry, an
  unreadable `config.toml` (`config_error`, `fix_config`) makes Open Settings
  the step, because Settings repairs it and the terminal route would fail on
  the same file; `--frozen` still offers the terminal command first, since
  its Settings cannot save. Once the store holds data the config banner
  carries the problem and the CTA follows the results. An
  unknown state reloads, because a reload re-derives every input. Nothing
  flagged leads to the dig tabs and then to Optimize, and on Optimize the
  plan run is the step, never a jump back. On a displayed plan, unchecking
  every change is a normal operation, not a return to the plan run: an
  explicit zero checked count reroutes the CTA from the silently disabled
  Apply to `select_changes`, an action that lands on the Optimize change
  list, scrolls to it, and marks the change cards (`opt-change-here`, the
  band's current-step emphasis) until the next interaction rerenders the
  section; selecting any change flips the CTA back to Apply selected, and
  off Optimize the review CTA keeps priority. While the dryRun preview
  modal is open the step stays Apply selected, because the checkboxes
  cannot change behind it, and an absent `selectedCount` keeps Apply for
  callers predating the field. The
  "health opened" fact is per page and resets after every finished analyze,
  so new results are read before anything else is suggested. Every empty
  view also gets a direct button for its prerequisite (`emptyStateAction`):
  no store → analyze, an empty window or scope → widen the filters when
  narrowed (scope and window drop together in one reload) and otherwise
  re-analyze, filtered-out explorer rows → clear the
  table filters, and an unselected explain panel → show the top flagged
  item. Labels live under `next.*` in both dictionaries. The tables are
  pinned by page-evaluated table tests in
  `e2e/tests/13-guided-navigation.spec.ts`, because the repo has no JS unit
  runner. The same spec walks the CTA alone from a removed store to a
  displayed plan, and covers a Japanese empty tab that runs the analyze
  directly, the frozen no-store copy CTA, and the deselect-all round trip
  that flips the CTA between selecting changes and Apply selected.
- **CLI command quoting (`src/web/assets/views.js`, `src/web/optimize.rs`)**:
  The clipboard is the one route a rendered command takes into the user's
  shell, so every value interpolated into a copyable command must survive a
  paste. One rule owns the quoting on each side, mirrored: the client's pure
  helper (`shellQuoteArg`) and the server's `shell_quote` agree — a
  non-empty run of ASCII alphanumerics and `_-./:` stays bare; anything else
  goes out in single quotes with inner quotes doubled (`'\''`), so the
  shell peels the quoting back off and one intact argument reaches the
  command. Every project-scoped command builder (health story cards, the
  explain panel) routes its `--scope project:…` value through the client
  helper, and the server's repro command (`cli_command`) routes `--scope`
  through `shell_quote` exactly like `--directive` — a transcript-sourced
  project slug may carry shell metacharacters, and the whole `project:…`
  label is quoted, so both sides emit the same command for the same input.
  Pinned by `tests/web_asset_contracts.rs` (client) and the
  `cli_command` quoting unit/integration tests in `src/web/optimize.rs` /
  `tests/web_optimize_api.rs` (server).
- **Export (`src/web/assets/export.js`)**:
  - **SQL results**: Download query results as RFC 4180 CSV (CRLF rows, with
    spreadsheet formula-injection neutralization prefixing leading `=`, `+`,
    `-`, `@`, `\t`, or `\r` string cells with `'`) or rows-as-objects JSON.
  - **Single-file HTML snapshot**: Download the current loaded dashboard views
    as a self-contained, escaped, script-free HTML file
    (`saniwalens-<harness>-<YYYY-MM-DD>.html`). Every string entering the
    snapshot is redacted to strip session tokens, exchange codes, token header
    names, loopback hosts, and absolute URLs so the file is safe to share.
  - **Shareable project names**: Project strings are transcript-derived —
    absolute/`~`/drive-letter paths (opencode session directories) or
    home-folded dash slugs (`-Users-<user>-…`, claude) — and both carry the
    local user name. One pure rule (`shareableProjectName`) owns the
    share-safe form applied at every project emit point (waste wedges,
    failures, stuck episodes, sessions): concrete paths collapse to their
    final segment (separators are unambiguous), home-folded slugs lose only
    their home prefix (`-Users-alice-p-my-repo` → `p-my-repo`), and anything
    else passes through untouched — the slug remainder is never re-split,
    because dashes double as in-name characters and splitting would invent a
    name that was never the project's. (Limit: a user whose home directory
    name contains dashes can leave a dash-joined residue; the remainder is
    never guessed.)

## Language & Explanation Model (`en` | `ja`)

- **Initial language**: Resolved identically to the CLI (`--language` >
  `config.toml` > OS locale > `en`; `cli.md`). Returned by `GET /api/meta`.
- **Live switching**: Top-bar `EN / JA` toggle switches all headings, prose
  explanations, action suggestions, and glossary tooltips immediately without
  reloading data.
- **Persistence**: An optional "Save as default" action writes `language` to
  `config.toml` via the shared safe TOML upsert seam
  (`src/adapter/config_file.rs`, Slice 3 Task 2 ― Landed).
- **Data vs. prose separation**: API responses carry structured domain facts
  (enums, counts, tokens, file paths, scope labels, evidence keys); the
  frontend `i18n` catalog renders human-readable explanations in the active
  language so English and Japanese stay structurally identical.

## API Surface Overview

All API endpoints live under `/api/` and return `application/json` (except SSE
streams). Errors return `{ "error": { "code": "...", "message": "..." } }`.
Query parameters are percent-decoded before parsing (`src/web/query.rs`). Both
`GET` and `HEAD` are supported on read endpoints (`HEAD` clears the response
body).

### Auth & Meta (Slice 1 ― Landed)
- `POST /api/auth/exchange`: Trades a single-use, unexpired exchange code
  (`{ "code": "..." }`) for `{ "token": "..." }` (`401` on
  invalid/expired/reused code; `Origin` verified; `400` on invalid JSON).
- `GET /api/meta?harness=`: Active `harness`, `available_harnesses`,
  `harness_switchable`, `capabilities` (`supports_prompts`,
  `supports_subagent_split`, `supports_skill_usage`, `supports_denials`,
  `gap_notes`), `profiles`, resolved `language` + `language_source`, `frozen`,
  `store_exists`, `store_path`, `analyzed_at`, `session_count`, `project_count`,
  `projects`, and `running_jobs` (the run holding this harness's in-flight
  guard as `{ job_id, kind, started_at_ms }`, empty when idle, so a reloaded
  page rejoins it at boot). `profiles` and the startup-resolved language are read
  best-effort from the live `config.toml`: a missing file is the normal empty
  case, and a file that cannot be read or parsed degrades to empty profiles
  after being recorded on stderr and in `config_error` (a `failure`, omitted
  when the file is fine) — the dashboard page must load without a config
  file, but never silently. `health` lists recent server-internal faults
  (omitted when there are none), each stamped with `recorded_at_ms` (epoch
  ms at the record moment); the dashboard shows both as banners, the health
  banner naming how long ago the latest fault was recorded (just now, then
  seconds, minutes, and a "10m+ ago" ceiling computed client-side, so a
  long-recovered transient fault reads as old instead of pressing for a
  restart).

### Read Endpoints (Slices 1-2 ― Landed)
- `GET /api/views/doctor?harness=&scope=&last=&since=&until=` (Slice 1):
  `DoctorViewResponse` (`harness`, `store_exists`, `empty`, `session_count`,
  `project_count`, plus flattened `DoctorPayload` with `global`, `projects`, and
  optional `window`).
- `GET /api/views/overhead?harness=&last=&since=&until=` (Slice 1):
  `OverheadViewResponse` (`harness`, `store_exists`, `empty`, `session_count`,
  `project_count`, plus flattened `OverheadPayload` with `floor`,
  `config_tokens`, `residual`, `per_project`, and optional `window`).
- `GET /api/views/waste?harness=&scope=&last=&since=&until=` (Slice 1):
  `WasteViewResponse` (`harness`, `store_exists`, `empty`, plus flattened
  `WastePayload` with `wedges`, `unknown_load_modes`, `unresolved_rules`, and
  optional `window`).
- `GET /api/views/inventory?harness=&scope=&last=&since=&until=` (Slice 1):
  `InventoryViewResponse` (`harness`, `store_exists`, `empty`, plus flattened
  `InventoryPayload` with `surfaces` and optional `window`).
- `GET /api/views/failures?harness=&scope=&last=&since=&until=` (Slice 2):
  `FailuresViewResponse` (`harness`, `store_exists`, `empty`, plus flattened
  `FailuresPayload` with `total`, `failures`, `unknown_labels`, and optional
  `window`).
- `GET /api/views/stuck?harness=&last=&since=&until=` (Slice 2):
  `StuckViewResponse` (`harness`, `store_exists`, `empty`, plus flattened
  `StuckPayload` with `episodes` and optional `window`).
- `GET /api/views/trend?harness=&last=&since=&until=` (Slice 2):
  `TrendViewResponse` (`harness`, `store_exists`, `empty`, plus flattened
  `TrendPayload` with `window`, `kinds`, `skills`, `surfaces`, `sessions`,
  `subagent_runs`, `sub_tokens`). Preserves CLI `trend` pair rules (`--until`
  without `--since` rejected with `400`).
- `GET /api/views/usage?harness=&by=&last=&since=&until=` (Slice 2):
  When `by` is omitted, `UsageSkillsViewResponse` (`mode: "skills"`,
  `tokens`, `agent_split`, `agents`, `skills`, optional `window`); when `by` is
  set (`year|month|week|day|hour`), `UsageByTimeViewResponse`
  (`mode: "by_time"`, `bucket`, `buckets`, optional `window`).
- `GET /api/views/models?harness=&last=&since=&until=` (Slice 2):
  `ModelsViewResponse` (`harness`, `store_exists`, `empty`, plus flattened
  `ModelsPayload` with `main`, `subagents`, and optional `window`).
- `GET /api/views/sessions?harness=&sort=&last=&since=&until=` (Slice 2):
  `SessionsViewResponse` (`harness`, `store_exists`, `empty`, `sort`, plus
  flattened `SessionsPayload` with `sessions` and optional `window`).
- `GET /api/views/prompts?harness=&last=&since=&until=` (Slice 2):
  `PromptsViewResponse` (`harness`, `store_exists`, `empty`, `supported`,
  optional `unsupported_reason`, `session_count`, plus flattened
  `PromptsPayload` with `total`, `behaviors`, `candidates`, `pruned_prompts`,
  and optional `window`). Harnesses without prompt ingestion report
  `supported: false` honestly.
- `GET /api/sql/schema?harness=` (Slice 2, read-only): User tables and views
  (`objects: [{ type, name, sql }]`) from `sqlite_master`.
- `POST /api/sql` (Slice 2, read-only): Execute one bounded read-only SQL
  query (`{ query, harness?, limit? }`, single-statement validation rejecting
  multi-statement input, `limit` in `1..=5000`, default `200`, 5s timeout via
  SQLite `progress_handler` returning `408 Request Timeout`) against
  `OpenMode::ReadOnly` + `PRAGMA query_only = ON` + read-only SQLite
  `authorizer`; requires `Origin` and `X-Saniwalens-Token`, and remains enabled
  under `--frozen`. Failures are classified through the typed
  `SqlQueryError` (`src/store/mod.rs`), not string matching: a timeout is
  `408 Request Timeout` (`query_timeout`), while a read-only violation and an
  invalid or failed query are deliberately one class — `400 BadRequest` with
  `code: sql_error` and a message scrubbed of local paths
  (`sanitize_sql_error`, `src/web/api.rs`) — the resolved store path and the
  home directory are replaced verbatim (`[store]`, `[home]`; a verbatim
  replace survives whitespace inside a path, which the token heuristic
  cannot), then whole path-shaped tokens are masked (`[path]`), an embedded
  path after punctuation is cut from its separator, and the slash-bearing
  continuation of a whitespace-split path is masked (prose with a slash right
  after a path is over-masked — the safe side of the ambiguity) — so the wire
  cannot reveal which SQLite internals rejected the statement or where the
  store lives.

### Action Endpoints (Slice 3 ― Landed)
- `POST /api/analyze` + `GET /api/jobs/:id/events` (Slice 3 Task 1 ― Landed):
  Trigger incremental `analyze` for the selected harness (`202 Accepted` with
  `{ "job_id" }`; `409 Conflict` with `already_running` — plus the running
  job's `job_id`, `job_kind` (`analyze` / `plan`; the per-harness guard is
  shared by both), and `job_started_at_ms` (epoch ms) — / `frozen_mode` / `harness_locked`) and stream `started`, digest `progress` frames
  (`stage`, `done`/`total`, `elapsed_ms`, `heartbeat`, `folded`, `details`
  when the frame batches tool markers, and a plain
  English `text`), then `done` with the stats as `text/event-stream` frames
  (token in `X-Saniwalens-Token` header, never in the query).
- `GET /api/config` & `POST /api/config` (Slice 3 Task 2 ― Landed): Inspect and
  update `config.toml` (`default_harness`, `language`, `profiles`). `GET`
  returns the file's own values plus the resolved effective defaults and is
  allowed under `--frozen`. The `resolved_*` fields answer what the file
  alone resolves to (same precedence, flags and locale aside); the startup
  vote — `--language`, the process locale — lives in `GET /api/meta`.
  Unlike `/api/meta`'s best-effort read, this surface is strict: a file
  that cannot be read or parsed is a `500 internal_error`, because the
  editing surface must not pretend a broken file exists. Both endpoints
  read the file through the one shared loader (`config_file::load`).
  `POST` (`Origin` + token, `64 KiB` cap,
  `409 Conflict` under `--frozen`) validates every value before writing
  (known harness / known language / `profile_name_is_valid` names, `400`
  otherwise) and persists through the shared line-based TOML upsert in
  `src/adapter/config_file.rs` ― the same implementation the guided TUI
  (`src/cli/views/guide.rs`) uses ― so comments and unknown keys survive.
  The header language toggle offers one-click "save this language as
  default" (`src/web/assets/views.js`, `src/web/assets/app.js`).
- `GET /api/cleanup` & `POST /api/cleanup` (Slice 3 Task 3 ― Landed): List
  and prune saved plans and backups through the existing `src/cli/cleanup.rs`
  seam (`collect_entries` for listing, `format_bytes` for sizes,
  `select_victims` for the preview, `sweep_area` with its `is_within`
  boundary check for deletes). `GET` returns per-area generations
  (file name, size, update time) plus totals and is allowed under `--frozen`.
  `POST` (`Origin` + token, `64 KiB` cap, `409 Conflict` under `--frozen`,
  body `{ "keep": N, "dry_run": bool }`) rejects non-integer/negative `keep`
  and non-boolean `dry_run` with `400`; `dry_run: true` previews the victim
  count and freed size without deleting. The management UI
  (`src/web/assets/views.js`, `src/web/assets/app.js`, `src/web/assets/api.js`)
  renders the generations with a keep-N input, a delete preview, and a
  two-step confirmed delete flow. The confirmation is bound to the previewed
  condition, because a destructive banner whose count can outlive the
  condition it counted would void the whole two-step safety: changing the
  keep input retires the shown preview and its armed confirmation (a
  guidance banner points at re-previewing, the input keeps focus through the
  redraw, and a panel without a preview never redraws while typing), and the
  apply verifies the parsed keep against the armed preview's own `keep`
  before deleting — the banner count always equals the deleted count.
- `POST /api/optimize/briefing`, `POST /api/optimize/plan`,
  `POST /api/optimize/apply`, `POST /api/optimize/rollback` (Slice 4):
  Preview briefings, run headless plan generation with SSE streaming, review
  per-file diffs visually, apply selected items with backups, and roll back
  from `$XDG_STATE_HOME/saniwalens/backups/`. The safety decisions those
  endpoints will call already live as pure functions in
  `src/core/optimize_apply.rs` (Task 1): allowlist predicate over resolved
  paths, dependency-free SHA-256, pre-write checksum comparison, frozen-mode
  predicate, manifest round-trip with validation, restore precondition,
  strict plan-text parser (applicable vs proposal-only), and line diff ―
  pinned by `tests/web_optimize_safety.rs` with synthetic fixtures only.
  The backup-backed apply/rollback transaction on top of that core (Task 2)
  lives in `src/web/optimize_transact.rs`: private `0700` generation dirs
  with `0600` backup copies and manifest, atomic same-dir temp-plus-rename
  writes with mode preservation, automatic rollback of the applied prefix on
  a mid-apply failure, deletion support with recreation on rollback, and a
  confirm-flagged restore gate over externally modified files ― all against
  synthetic scratch fixtures, with no HTTP or UI code.
  The transaction layer serializes every mutation (PBI 2026-11-30-15):
  `apply_selected` and `rollback_generation` hold one process-wide mutex for
  their whole body, so two concurrent applies ― or an apply racing a
  rollback ― cannot interleave their validate-write steps and leave a
  generation whose record disagrees with the disk. The web server is a
  single process, so in-process locking is the whole scope; cross-process
  file locking is out of scope (each apply names its own fresh generation
  dir, so two processes never share one to corrupt).
  The pre-write refusals live in one shared ladder, `check_refusals`
  (frozen gate → duplicate target → allowlist → unreadable target → symlink
  target → checksum drift, each check over the whole batch before the next,
  every refusal before any filesystem mutation and before a generation dir
  exists), and `dry_run_apply` is that ladder without the writes: the real
  apply and the dry-run cannot disagree because they run the same function.
  The symlink step (PBI 2026-11-30-16) refuses ― via
  `ApplyError::SymlinkTarget`, HTTP `409` with `symlink_target` and next-step
  guidance ― when a write target is itself a symlink: the atomic write is a
  same-dir rename, which replaces the link path itself with a plain file and
  would silently unwind stow-style dotfiles management. The decision-level
  allowlist is unchanged (a link resolving inside a root still reads as
  allowed, so reading through it works); only the write refuses. A dangling
  link keeps its pre-existing refusal as `target_unreadable`, and a link
  escaping the root keeps `not_allowed`. A symlinked parent directory is
  never refused ― it is not the rename's replacement target, so writing
  through it keeps the link.
  A restore that fails mid-generation unwinds the already-restored entries
  first ― reverse order, each back to the bytes and mode captured before the
  rollback touched it ― so the disk keeps matching the manifest's post-apply
  hashes; a clean unwind is still `RestoreFailed` (`409`-free internal, the
  disk state is consistent), an unwind that itself fails surfaces
  `UnwindFailed` (`500` with the half-restored paths named in the log).
  The HTTP wiring on top of both (Task 3) lives in `src/web/optimize.rs`,
  routed from `src/web/mod.rs` with no changes to Slice 3 or Task 1/2 code:
  `POST /api/optimize/briefing` renders the `core::optimize` briefing plus
  run mode and CLI repro command (read-only, `--frozen`-safe), with an optional
  `directives` array (up to 20 notes, each at most 2000 chars) appended as a
  `## User directives` section ― the same orders `POST /api/optimize/plan`
  carries into the headless run, and the CLI repro command names as
  `--directive` flags;
  `POST /api/optimize/plan` runs headless harnesses as a `JobManager` job
  (`202`, progress on `GET /api/jobs/:id/events`, structured `error` codes on
  timeout/abnormal exit) behind a `BriefingFile` pointer and the `HeadlessRun`
  guard ― the plan worker watches the server shutdown flag through the
  abortable wait in `src/cli/headless.rs`, so `SIGINT` mid-plan kills and reaps
  the advisor child instead of waiting out the deadline (pinned by
  `tests/web_optimize_api.rs` via a pid file plus a `kill -0` reap assertion).
  The wait defaults to `5m` (`DEFAULT_BRIEFING_TIMEOUT`, shared with the CLI).
  Every rendered progress marker (`→ tool`) the terminal shows also reaches
  the plan job's digest as the `advisor` stage's `detail`, and the next frame
  carries every marker since the previous one in `details` (joined in its
  `text`), so the plan tab shows a live tail of what the advisor is doing
  with no marker lost to the rate cap; heartbeats keep a `.plan-digest` line
  naming the stage through quiet stretches and never extend the tail. The browser
  compresses the tail itself: consecutive identical labels collapse
  into run-length summaries (`→ shell ×38`, one pure helper
  `pushProgressLine` in `src/web/assets/optimize.js`), alternating kinds are
  never folded, and the newest few entries stay raw so the current flow
  stays followable;
  saving `plans/plan-<job_id>.md` (`0600`) for
  `GET /api/optimize/plans/:job_id` (strict-parse result with line diffs);
  the advisor is taught the contract itself: headless instructions embed the
  exact block shape (`PLAN_BLOCK_EXAMPLE` in `core/optimize_apply.rs`) and
  demand it as plain text in the final message (a headless run captures text
  parts only, so tool calls alone leave nothing), with further exploration
  capped because the briefing already carries the analysis; a
  prompt-example-to-`parse_plan` contract test pins the two sides together,
  the example's placeholder path names nothing real so a verbatim echo can
  never be applied, near-miss headers (`### Change`, stray spacing)
  quarantine instead of vanishing, and no unconsumed fixed wording travels
  in the prompt;
  a failed plan run is a structured SSE `error` whose kind is mapped from
  typed causes, never from prose: `plan_timeout` (the headless deadline
  type), `plan_interrupted` (the server-shutdown type — an interruption,
  never a deadline), `plan_over_budget` (the run-budget refusal of the
  bounded reader, or the plan text over the parse budget via the exhaustive
  `PlanParseError` mapping — a fold would dress a future parse failure up
  as a byte count), `plan_format` (readable final text but no change
  block), `plan_truncated_log` (no plan text arrived within the read cap —
  the read keeps the raw log's tail, the stream's end where the advisor's
  final message lives, and drops the head; on success the saved plan instead
  carries the same truncation marker the CLI handoff appends), `empty_plan` (no readable
  text at all — the only error kind that also carries the run's per-kind
  event statistics, `stats: {events, by_kind, text_events}`, aggregated by
  a pure function over the classified line stream in `src/web/optimize.rs`,
  so "tools ran, text never did" is distinguishable on screen from "nothing
  streamed"; counts alone cannot carry a path or a body, and every other
  error kind keeps the plain frame), `advisor_failed` (non-zero exit), `plan_failed`
  (briefing/save/spawn); the failure display carries no temp paths or
  bodies (those ride server stderr);
  user directives carry one limit, core's `DIRECTIVE_MAX_CHARS`, binding
  the whitespace-collapsed single-line form: over the limit is a `400`
  naming the true limit, accepted notes travel uncut and the response
  echoes exactly what the briefing will carry;
  interactive harnesses get `409` with the CLI alternative;
  `POST /api/optimize/apply` / `rollback` map the transaction errors to
  `403` (allowlist) / `409` (checksum drift, frozen, external edit) and name
  the backup generation in the response. The apply route's `dry_run` flag
  validates through the same shared refusal ladder the real apply runs and
  maps its errors through the same `map_apply_error`, so a dry-run refusal
  is identical to the production refusal: `duplicate_target` `400`,
  `not_allowed` `403`, `target_unreadable` `409`, `symlink_target` `409`,
  `file_changed_since_preview` `409`, `frozen_mode` `409` ― never a
  `would_apply` for a batch the real apply would refuse. The `Harness → AllowRoots` mapping
  is finalized here: `claude` → `$CLAUDE_CONFIG_DIR` else `~/.claude`,
  `opencode` → `$XDG_CONFIG_HOME/opencode` else `~/.config/opencode`,
  `kilocode` → `$XDG_CONFIG_HOME/kilo` else `~/.config/kilo`, plus the
  store's known project roots. The boundary's authority is the user's
  actual environment, never the database's text: a project root is adopted
  only when it is an absolute path that exists as a directory today
  (`adopt_project_roots`, a store-free filter), so a poisoned transcript
  `cwd` opens nothing and a moved-away or deleted project root drops out
  of the boundary by design; when nothing resolves at all, the pre-existing
  `roots_unresolved` `409` still fails the request explicitly instead of
  an empty boundary denying every path. A root reaches the briefing only
  through the same single-line contract as excerpts (`single_line_capped`:
  whitespace runs collapse to one space, capped at `EXAMPLE_EXCERPT_CHARS`
  with an ellipsis), so a poisoned root can add neither a line nor a
  heading that would read as advisor instruction. Pinned by
  `tests/web_optimize_api.rs`
  (stub-subprocess E2E through the real `HeadlessRun`, synthetic fixtures)
  and by unit/integration tests in `src/web/optimize.rs`.
  The browser surface on top of those endpoints (Task 4) is the Optimize tab
  (`src/web/assets/optimize.js`, rendered through `src/web/assets/views_extra.js`
  with state and SSE streaming in `src/web/assets/app.js`): health cards and
  the waste/inventory explorer hand off via `optimize.open`, the briefing
  renders as a collapsible preview with a one-click CLI copy, plan progress
  streams on the shared `GET /api/jobs/:id/events` route with a header token
  and client-side cancel/wait, diffs render line-by-line through `textContent`
  only, proposal-only items stay checkbox-free, and apply runs behind a
  dry-run preview plus an explicit backup-generation modal with one-click
  rollback ― pinned by `src/web/assets.rs` (dictionary parity, header-token
  SSE, diff-branch and fence-note markers) and `tests/web_dashboard.rs`.

## Vertical Slice Roadmap

| Slice | Status | User-Visible Value | Scope |
| --- | --- | --- | --- |
| **Slice 1 (MVP)** | **Landed** | Launch `saniwalens web`, inspect visual Health Check, Overhead stacked bar, and Config x Usage 2x2 map with `en`/`ja` explanations and interactive harness/scope/window filters. | Server + security foundation (`src/web/mod.rs`, `src/web/http.rs`, `src/web/auth.rs`, `src/web/query.rs`, `src/web/api.rs`, `src/web/assets.rs`, `src/web/server.rs`), `/api/meta`, typed payloads in `src/cli/views/doctor.rs`, `src/cli/views/overhead.rs`, `src/cli/views/waste.rs`, `src/cli/views/inventory.rs` + `WindowMeta` in `src/cli/window.rs`, zero-build UI under `src/web/assets/`, inline glossary tooltips, `en`/`ja` toggle. |
| **Slice 2** | **Landed** | Deep-dive every remaining view (`failures`, `stuck`, `trend`, `usage`, `models`, `sessions`, `prompts`), run read-only SQL queries, and export CSV/JSON or a token-free single-file HTML snapshot. | Typed payloads across `src/cli/views/failures.rs`, `src/cli/views/stuck.rs`, `src/cli/views/trend.rs`, `src/cli/views/usage.rs`, `src/cli/views/models.rs`, `src/cli/views/sessions.rs`, and `src/cli/views/prompts.rs`; remaining 7 `/api/views/*` endpoints; `GET /api/sql/schema` + read-only `POST /api/sql`; `Harness::capabilities()` on `/api/meta`; 6-tab UI, 5 new inline SVG charts, and SQL explorer (`src/web/assets/views_extra.js`, `src/web/assets/charts_extra.js`); RFC 4180 formula-neutralized CSV/JSON and token-free single-file HTML snapshot (`src/web/assets/export.js`). |
| **Slice 3** | **Landed** | Keep data fresh and manage saniwalens settings directly from the browser. | `POST /api/analyze` + bounded SSE progress (Task 1), `config.toml` GUI editor (harness/language/profiles, Task 2), `cleanup` manager (Task 3). |
| **Slice 4** | **Landed** | Act on optimization findings safely from the browser with visual diffs and one-click backup/rollback. | Briefing viewer, `optimize` plan streaming, interactive diff review, selective apply & backup restore, copyable interactive launch command (Optimize tab). |

## Verification Strategy

- **Unit tests (socket-free via `RawRequest` / `RawResponse` in `src/web/http.rs`, `src/web/auth.rs`, `src/web/query.rs`, `src/web/api.rs`, `src/web/assets.rs`, `src/web/server.rs`, `web/jobs.rs`)**:
  `SessionToken` redaction and constant-time verification, one-time exchange
  expiry & replay rejection, `Host`/`Origin` validation, request body cap
  (`413`), percent-decoding & query parameter parsing, `WebError` status
  mapping & internal-error redaction, `--frozen` / `--db` conflict guards,
  typed view-payload parity with CLI JSON across all 11 views, read-only SQL
  enforcement (single-statement validation, `PRAGMA query_only = ON`,
  `authorizer` write/DDL/ATTACH rejection, `1..=5000` row cap, 5s
  `progress_handler` timeout -> `408`, `--frozen` compatibility), `/api/meta`
  `capabilities`, static path traversal & dev-dir symlink escape rejection,
  zero external URLs / zero unsafe DOM injection across all 12 embedded asset
  files, and i18n key + placeholder parity (`en` vs `ja`).
- **Integration & E2E tests (`tests/web_dashboard.rs`)**: Real server bound to
  `127.0.0.1:0` against synthetic SQLite fixtures verifying HTTP status codes,
  JSON parity with CLI `--format json` across all 11 views (Slices 1 and 2),
  `/api/sql/schema` and read-only `POST /api/sql` safety over TCP, CSP/security
  headers, concurrent read requests across threads, and clean shutdown via
  `ServerHandle`; plus E2E runs of `saniwalens web --no-open --port 0`
  verifying stderr launch URL + exchange code, `/api/views/doctor`, `--frozen`
  missing-DB non-zero exit, non-frozen auto-refresh, harness switching, and
  clean `SIGINT` shutdown; plus Slice 3 Task 1 coverage: `POST /api/analyze`
  acceptance (`202` + job id, `409` on double-start / `--frozen` / `--db`
  lock), SSE progress-before-completion with per-event flush, reads served
  during an open stream, and sub-second `ServerHandle::shutdown` with a stream
  open; plus Slice 3 Task 2 coverage: `POST /api/config` validation (`400`
  on unknown harness / language / profile name), a comment- and
  unknown-key-preserving round trip over a synthetic `XDG_CONFIG_HOME`,
  one-click language-default save, and `409 Conflict` under `--frozen`;
  plus Slice 3 Task 3 coverage: `GET /api/cleanup` listing (names, sizes,
  update times, totals) through `src/cli/cleanup.rs`, `POST /api/cleanup`
  keep-boundary validation (`400` on negative / non-integer / missing `keep`
  and non-boolean `dry_run`), a `dry_run` preview that deletes nothing, a real
  sweep that removes only the oldest generations while an escaping symlink's
  target survives, `409 Conflict` under `--frozen`, and a `GET` → `dry_run` →
  real-sweep → `GET` round trip over synthetic state homes; plus an E2E
  `POST /api/analyze` → SSE `done` → `/api/views/doctor`
  reflection loop against synthetic transcripts.
- **Gates**: `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`,
  `cargo test`, `tests/prose_reference_gate.rs`, `tests/cli_help_golden.rs`,
  `tests/cli_mod_line_budget.rs`, and `cargo deny check`.
