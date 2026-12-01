//! Optimize workflow HTTP wiring for `saniwalens web` (Slice 4, Task 3:
//! step 4a of the PBI's implementation plan — API only, no UI).
//!
//! Four endpoints over the shared `RawRequest` / `RawResponse` value types
//! (no `tiny_http` here — that stays in `server.rs`):
//!
//! - `POST /api/optimize/briefing` — read-only: renders the same briefing
//!   `core::optimize` builds for the CLI, plus the harness run mode and the
//!   CLI command that reproduces it. Allowed under `--frozen`.
//! - `POST /api/optimize/plan` — headless harnesses only: starts a background
//!   job through the shared [`JobManager`] (so progress and completion stream
//!   on the existing `GET /api/jobs/:id/events` SSE route), runs the advisor
//!   behind a `BriefingFile` pointer and the `HeadlessRun` RAII guard, saves
//!   the plan text to `plans/` (`0600`), and leaves the parsed proposals for
//!   `GET /api/optimize/plans/:job_id`. Interactive harnesses get `409` with
//!   the CLI alternative; `--frozen` gets `409`.
//! - `POST /api/optimize/apply` — validates the selected items and runs
//!   `optimize_transact::apply_selected` (backup generation + atomic writes).
//! - `POST /api/optimize/rollback` — restores one backup generation through
//!   `optimize_transact::rollback_generation`.
//!
//! All decisions stay in `core::optimize_apply` and all transactions in
//! `web::optimize_transact`; this layer only resolves per-request inputs
//! (harness, scope, language), maps the typed errors to status codes, and
//! owns the two process-lifetime facts the other layers must not: the
//! `Harness → AllowRoots` mapping (finalized here) and the advisor-run
//! plumbing (`BriefingFile` + `AdvisorLaunch`).
//!
//! The advisor run is swappable two ways. Unit tests pass a stub
//! [`AdvisorLaunch`] straight into [`run_plan_once`]. The HTTP worker always
//! runs the real [`ProcessAdvisor`] through the real `HeadlessRun` guard, and
//! the E2E suite points it at a stub *subprocess* via the test-only
//! `SANIWALENS_WEB_PLAN_STUB` executable path — so the kill/reap/timeout
//! behavior under test is the production one, and dropping the guard still
//! kills and waits exactly as `cli::headless` pins it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::adapter::harness::{Harness, RunLine};
use crate::cli::headless;
use crate::core::optimize::{self as optimize_mod, AdvisorLanguage};
use crate::core::optimize_apply as apply_core;
use crate::core::period::TimeRange;
use crate::core::scope::ScopeFilter;
use crate::store::{OpenMode, Store};

use super::WebState;
use super::http::{Method, RawRequest, RawResponse, WebError};
use super::jobs::{JobEvent, JobKind, new_job_id};

/// Test-only advisor override: when `SANIWALENS_WEB_PLAN_STUB` names an
/// executable, the plan worker runs it through the real `HeadlessRun` guard
/// instead of the harness binary. Production never sets this; the E2E suite
/// does (under a process-wide lock, since env is process-wide).
const STUB_ENV: &str = "SANIWALENS_WEB_PLAN_STUB";

// ---- Harness → roots mapping (finalized here per the Task 1 handoff) ----
//
// Production mapping: `claude` → `$CLAUDE_CONFIG_DIR` (non-empty) else
// `~/.claude`; `opencode` → `$XDG_CONFIG_HOME/opencode` else
// `~/.config/opencode`; `kilocode` → `$XDG_CONFIG_HOME/kilo` else
// `~/.config/kilo`; plus the store's known project roots (session `root`s).
// The predicate itself (`is_allowed_path`) stays in `core::optimize_apply`
// and takes paths, never a harness, so `core` keeps zero `adapter` imports.

/// The global config root for `harness`, resolved from already-owned values
/// (never read from the process here, so tests stay hermetic): the explicit
/// Claude dir for `claude`, the XDG config home plus the home fallback for
/// the other two — each through the same constructor the CLI uses, so the
/// rule exists once.
pub fn global_root_for(
    harness: Harness,
    claude_config_dir: Option<PathBuf>,
    config_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    match harness {
        Harness::Claude => Some(crate::adapter::config::claude_config_dir(
            claude_config_dir.as_deref(),
            home,
        )?),
        Harness::Opencode => Harness::opencode_config_dir(config_home, home),
        Harness::Kilocode => Harness::kilocode_config_dir(config_home, home),
    }
}

/// The project roots the boundary adopts: absolute paths that exist as
/// directories **today**. Store roots are transcript-sourced strings (a
/// `cwd` line, a storage DB's directory column), so any of them may be
/// poisoned, stale (a moved-away or deleted project), or garbage; the
/// boundary's authority is the user's actual environment, not the database's
/// text. Store-free and env-free on purpose: the filter knows nothing about
/// where the strings came from, only that adoption requires existence.
pub(crate) fn adopt_project_roots(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    roots
        .into_iter()
        .filter(|root| root.is_absolute() && root.is_dir())
        .collect()
}

/// The write boundary for one request: the harness's global root plus every
/// project root the store knows. Fails when nothing resolves — editing
/// against an empty boundary would deny every path one by one instead of
/// saying the roots are missing.
fn allow_roots_for(state: &WebState, harness: Harness) -> Result<apply_core::AllowRoots, WebError> {
    let env = state.session_env();
    let home_path = env.home.map(Path::new);
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let global = global_root_for(harness, claude_dir, env.config_home, home_path);
    let (_db_path, store) = open_readonly_store(state, harness)?;
    let store = store.ok_or_else(|| WebError::ResourceNotFound {
        code: "store_not_found",
        message: format!("no analyzed store found for harness '{}'", harness.label()),
    })?;
    let mut projects: Vec<PathBuf> = adopt_project_roots(
        store
            .session_roots()
            .map_err(WebError::Internal)?
            .into_iter()
            .map(|(root, _project)| root)
            .map(PathBuf::from)
            .collect(),
    );
    projects.sort();
    projects.dedup();
    if global.is_none() && projects.is_empty() {
        return Err(WebError::Conflict {
            code: "roots_unresolved",
            message: "no config roots resolve for this harness and store".to_string(),
        });
    }
    Ok(apply_core::AllowRoots {
        global: global.into_iter().collect(),
        projects,
    })
}

// ---- shared request plumbing ----

/// Open the harness store read-only, mirroring `api::open_store_for_harness`
/// (which is private there): an unanalyzed harness in switchable mode is
/// `None`, an explicit `--db` opens whatever it names. Callers turn `None`
/// into their own `404`.
fn open_readonly_store(
    state: &WebState,
    harness: Harness,
) -> Result<(PathBuf, Option<Store>), WebError> {
    let env = state.session_env();
    let config_db = crate::web::config_db_for_harness(
        harness,
        state.default_harness,
        state.config_db.as_deref(),
    );
    let db_path = crate::session::Session::resolve_frozen_path(
        &harness,
        state.explicit_db.clone(),
        config_db,
        &env,
    )
    .map_err(WebError::Internal)?;
    if state.explicit_db.is_none() && !db_path.exists() {
        return Ok((db_path, None));
    }
    let store = Store::open(&db_path, OpenMode::ReadOnly).map_err(WebError::Internal)?;
    crate::session::guard_harness(&store, &harness, &db_path).map_err(WebError::Internal)?;
    Ok((db_path, Some(store)))
}

/// The `--db` lock both read and write endpoints share: an explicit store
/// binds the server to one harness.
fn check_harness_lock(state: &WebState, harness: Harness) -> Result<(), WebError> {
    if state.explicit_db.is_some() && harness != state.default_harness {
        return Err(WebError::Conflict {
            code: "harness_locked",
            message: format!(
                "store is locked to '{}' via --db; cannot switch to '{}'",
                state.default_harness.label(),
                harness.label()
            ),
        });
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OptimizeScopeRequest {
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    language: Option<String>,
    /// User orders appended to the briefing, e.g. "skills look unused but
    /// must stay enabled". Empty strings vanish in `core`; overlong lists
    /// fail here so one request cannot smuggle a second briefing.
    #[serde(default)]
    directives: Option<Vec<String>>,
}

impl OptimizeScopeRequest {
    fn parse(body: &[u8]) -> Result<Self, WebError> {
        if body.is_empty() {
            return Ok(Self {
                harness: None,
                scope: None,
                language: None,
                directives: None,
            });
        }
        serde_json::from_slice(body).map_err(|_| WebError::BadRequest {
            code: "invalid_json",
            message: "expected JSON body like {\"harness\": \"opencode\"}".to_string(),
        })
    }
}

struct ResolvedScope {
    harness: Harness,
    scope: ScopeFilter,
    scope_label: String,
    language: AdvisorLanguage,
    directives: Vec<String>,
}

fn resolve_scope_request(
    state: &WebState,
    req: &OptimizeScopeRequest,
) -> Result<ResolvedScope, WebError> {
    let harness = match req.harness.as_deref().filter(|s| !s.is_empty()) {
        None => state.default_harness,
        Some(value) => Harness::parse(value).ok_or_else(|| WebError::BadRequest {
            code: "invalid_harness",
            message: format!("unknown harness '{value}' ({})", Harness::label_list()),
        })?,
    };
    check_harness_lock(state, harness)?;
    // No `--scope` spelling means the whole history, exactly like the CLI's
    // missing flag; `ScopeFilter::parse` intentionally has no "all" spelling.
    let (scope, scope_label) = match req.scope.as_deref().filter(|s| !s.is_empty()) {
        None => (ScopeFilter::All, "all".to_string()),
        Some(value) => (
            ScopeFilter::parse(value).ok_or_else(|| WebError::BadRequest {
                code: "invalid_scope",
                message: "expected scope 'global', 'project' or 'project:<slug>'".to_string(),
            })?,
            value.to_string(),
        ),
    };
    let language = match req.language.as_deref().filter(|s| !s.is_empty()) {
        None => state.initial_language,
        Some(value) => AdvisorLanguage::parse(value).ok_or_else(|| WebError::BadRequest {
            code: "invalid_language",
            message: format!(
                "unknown language '{value}' ({})",
                AdvisorLanguage::label_list()
            ),
        })?,
    };
    let directives = match req.directives.as_deref() {
        None => Vec::new(),
        Some(list) => {
            if list.len() > optimize_mod::DIRECTIVES_MAX_COUNT {
                return Err(WebError::BadRequest {
                    code: "too_many_directives",
                    message: format!(
                        "at most {} directives are accepted",
                        optimize_mod::DIRECTIVES_MAX_COUNT
                    ),
                });
            }
            // The one limit is core's DIRECTIVE_MAX_CHARS, and it binds the
            // sanitized single-line form — what the user said collapses
            // first, then counts. A note over the limit is refused with the
            // true limit in the message; an accepted note is never cut, so
            // the response echoes exactly what the briefing will carry.
            let mut directives = Vec::new();
            for item in list {
                match optimize_mod::collapse_directive(item) {
                    None => {}
                    Some(clean) if clean.chars().count() > optimize_mod::DIRECTIVE_MAX_CHARS => {
                        return Err(WebError::BadRequest {
                            code: "directive_too_long",
                            message: format!(
                                "each directive must be at most {} characters",
                                optimize_mod::DIRECTIVE_MAX_CHARS
                            ),
                        });
                    }
                    Some(clean) => directives.push(clean),
                }
            }
            directives
        }
    };
    Ok(ResolvedScope {
        harness,
        scope,
        scope_label,
        language,
        directives,
    })
}

/// The CLI command that reproduces this briefing: harness plus the non-default
/// scope/language, user directives, and `--frozen` when the server itself is
/// frozen (a frozen CLI skips the refresh, matching what the server read).
fn cli_command(
    harness: Harness,
    scope_label: &str,
    language: AdvisorLanguage,
    frozen: bool,
    directives: &[String],
) -> String {
    let mut cmd = format!("saniwalens optimize --harness {}", harness.label());
    if scope_label != "all" {
        // The scope label echoes a transcript-sourced slug, so it takes the
        // same quoting route as the directives — the clipboard is the one
        // route a rendered command takes into the user's shell.
        cmd.push_str(&format!(" --scope {}", shell_quote(scope_label)));
    }
    if language != AdvisorLanguage::En {
        cmd.push_str(&format!(" --language {}", language.label()));
    }
    for d in directives {
        cmd.push_str(&format!(" --directive {}", shell_quote(d)));
    }
    if frozen {
        cmd.push_str(" --frozen");
    }
    cmd
}

/// Single-quote one CLI value, so a directive with spaces survives copy-paste.
fn shell_quote(raw: &str) -> String {
    if raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-./:".contains(c))
        && !raw.is_empty()
    {
        return raw.to_string();
    }
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn run_mode_label(harness: Harness) -> &'static str {
    match harness.launch_command().2 {
        optimize_mod::RunMode::Interactive => "interactive",
        optimize_mod::RunMode::Headless => "headless",
    }
}

// ---- POST /api/optimize/briefing ----

/// Render the optimization briefing for the requested harness/scope/language.
/// Read-only (no refresh, no writes), so `--frozen` allows it — like `POST
/// /api/sql`.
pub(crate) fn handle_briefing(
    state: &WebState,
    req: &RawRequest<'_>,
) -> Result<RawResponse, WebError> {
    let parsed = OptimizeScopeRequest::parse(req.body)?;
    let resolved = resolve_scope_request(state, &parsed)?;
    let (_db_path, store) = open_readonly_store(state, resolved.harness)?;
    let Some(store) = store else {
        return Err(WebError::ResourceNotFound {
            code: "store_not_found",
            message: format!(
                "no analyzed store found for harness '{}'",
                resolved.harness.label()
            ),
        });
    };
    let findings =
        crate::cli::collect_findings(&store, TimeRange::ALL).map_err(WebError::Internal)?;
    let mut copy = resolved.harness.copy();
    copy.language = resolved.language;
    let briefing = optimize_mod::render_briefing_with_directives(
        &findings,
        &resolved.scope,
        &copy,
        &resolved.directives,
    );

    #[derive(serde::Serialize)]
    struct GlobalSummary {
        friction: usize,
        unused: usize,
        always_on_heavy: usize,
    }
    #[derive(serde::Serialize)]
    struct BriefingSummary {
        projects: Vec<String>,
        global: GlobalSummary,
    }
    #[derive(serde::Serialize)]
    struct BriefingResponse {
        harness: &'static str,
        mode: &'static str,
        scope: String,
        language: &'static str,
        briefing: String,
        directives: Vec<String>,
        summary: BriefingSummary,
        cli_command: String,
    }
    let projects: Vec<String> = findings
        .projects
        .iter()
        .filter(|project| resolved.scope.includes_project(&project.project))
        .map(|project| project.project.clone())
        .collect();
    RawResponse::json(&BriefingResponse {
        harness: resolved.harness.label(),
        mode: run_mode_label(resolved.harness),
        scope: resolved.scope_label.clone(),
        language: resolved.language.label(),
        briefing,
        directives: resolved.directives.clone(),
        summary: BriefingSummary {
            projects,
            global: GlobalSummary {
                friction: findings.friction_global.len(),
                unused: findings.unused.len(),
                always_on_heavy: findings.always_on_heavy.len(),
            },
        },
        cli_command: cli_command(
            resolved.harness,
            &resolved.scope_label,
            resolved.language,
            state.frozen,
            &resolved.directives,
        ),
    })
}

// ---- POST /api/optimize/plan ----

/// One advisor run's inputs, snapshotted on the request thread so the worker
/// owns everything it needs (`Store` is `!Sync` and never crosses threads).
struct PlanRunParams {
    harness: Harness,
    scope: ScopeFilter,
    language: AdvisorLanguage,
    directives: Vec<String>,
    db_path: PathBuf,
    plans_dir: PathBuf,
    job_id: String,
    timeout: Option<Duration>,
    /// Whether the raw run log survives a successful run. The web flow pins
    /// `true` because the log is the plan text's source: the run keeps it,
    /// `run_plan_once` deletes it the moment the plan file carries the
    /// content. The decision travels with the run — never a process-env
    /// write, which would race every concurrent env reader.
    keep: bool,
}

/// Per-kind event counts of one plan run, taken at the `RunLine`
/// classification the run pipeline already owns. Counts only — no paths, no
/// advisor output — so the aggregate can ride a browser-facing SSE frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct PlanRunStats {
    /// Every streamed line, of every kind.
    pub events: usize,
    /// The breakdown by `RunLine` kind.
    pub by_kind: RunKindCounts,
    /// Lines carrying readable text — the `empty_plan` headline: a run with
    /// events but no text points at the advisor's behavior, a run with no
    /// events at all points at the pipe or the adapter.
    pub text_events: usize,
}

/// The `RunLine` kinds as fixed SSE keys. A struct, not a map: the kinds are
/// exactly the enum's variants, so a new variant must extend this shape (and
/// its tests) instead of silently appearing in the frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct RunKindCounts {
    pub text: usize,
    pub progress: usize,
    pub silent: usize,
}

impl PlanRunStats {
    /// Aggregate one classified line stream. Pure: same lines, same counts —
    /// the plan pipeline re-renders the kept run log through the same
    /// renderer the streaming loop used, so these are the streamed run's own
    /// counts, and the `empty_plan` branch is only reachable un-truncated.
    pub fn of_lines(lines: &[RunLine]) -> Self {
        let mut by_kind = RunKindCounts::default();
        for line in lines {
            match line {
                RunLine::Text(_) => by_kind.text += 1,
                RunLine::Progress(_) => by_kind.progress += 1,
                RunLine::Silent => by_kind.silent += 1,
            }
        }
        Self {
            events: lines.len(),
            by_kind,
            text_events: by_kind.text,
        }
    }
}

/// Why a plan run failed. Paths and statuses only — the briefing and plan
/// bodies never travel in an error.
#[derive(Debug)]
enum PlanError {
    /// The store, findings, or briefing build failed (detail kept for stderr).
    Briefing(String),
    /// The advisor spawn or run failed without a timeout signature.
    RunFailed(String),
    /// The advisor did not finish before the `HeadlessRun` deadline.
    Timeout,
    /// The advisor exited non-zero (status carried, log kept then removed).
    AdvisorFailed(String),
    /// The advisor produced no extractable text. The run's per-kind event
    /// counts ride along: "tools ran, text never did" (advisor behavior) and
    /// "nothing streamed" (pipe or adapter) are different defects, and only
    /// the counts tell them apart.
    EmptyPlan { stats: PlanRunStats },
    /// The advisor's final message carried readable text but no change
    /// block — a format problem, stated as one, never as a byte count.
    NoChangeBlocks,
    /// The raw run log exceeded the plan read cap and no plan text arrived
    /// within the kept tail: the failure says the cut instead of guessing
    /// "no text".
    LogTruncated,
    /// The server shut the plan run down: an interruption, never a deadline.
    Interrupted,
    /// The extracted plan exceeds the parse budget.
    OverBudget { bytes: usize },
    /// The advisor's raw output passed the run budget — the headless
    /// reader's own typed refusal, never a deadline.
    RunOverBudget { bytes: usize },
    /// The plan file could not be saved.
    Save(String),
}

impl PlanError {
    /// The structured SSE `error` code plus a browser-safe message (no bodies,
    /// no temp paths — those ride stderr). Only `EmptyPlan` carries its event
    /// stats: counts alone, which is why they cannot leak a path or a body.
    fn sse_parts(&self) -> (&'static str, String, Option<&PlanRunStats>) {
        match self {
            Self::Briefing(_) => (
                "plan_failed",
                "failed to build the optimization briefing".to_string(),
                None,
            ),
            Self::RunFailed(_) => (
                "plan_failed",
                "failed to launch the advisor".to_string(),
                None,
            ),
            Self::Timeout => (
                "plan_timeout",
                "the advisor did not finish before the timeout".to_string(),
                None,
            ),
            Self::AdvisorFailed(status) => (
                "advisor_failed",
                format!("the advisor exited with {status}"),
                None,
            ),
            Self::EmptyPlan { stats } => (
                "empty_plan",
                "the advisor produced no readable text, so no plan file was written".to_string(),
                Some(stats),
            ),
            Self::NoChangeBlocks => (
                "plan_format",
                "the advisor's final message carries no change blocks".to_string(),
                None,
            ),
            Self::LogTruncated => (
                "plan_truncated_log",
                "the raw run log was cut at the plan read cap; no plan text arrived within it"
                    .to_string(),
                None,
            ),
            Self::Interrupted => (
                "plan_interrupted",
                "the server shut down while the plan was running".to_string(),
                None,
            ),
            Self::OverBudget { bytes } => (
                "plan_over_budget",
                format!("the plan text is {bytes} bytes, over the parse budget"),
                None,
            ),
            Self::RunOverBudget { bytes } => (
                "plan_over_budget",
                format!("the advisor's output is {bytes} bytes, over the run budget"),
                None,
            ),
            Self::Save(_) => (
                "plan_failed",
                "failed to save the plan file".to_string(),
                None,
            ),
        }
    }
}

impl std::fmt::Display for PlanError {
    // The operator-facing rendering: detail included, for server stderr.
    // The browser-facing SSE frame uses `sse_parts` instead, which stays
    // generic so temp paths and store details never reach the page.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Briefing(detail) => write!(f, "plan_failed: {detail}"),
            Self::RunFailed(detail) => write!(f, "plan_failed: {detail}"),
            Self::Timeout => write!(
                f,
                "plan_timeout: the advisor did not finish before the timeout"
            ),
            Self::AdvisorFailed(status) => {
                write!(f, "advisor_failed: the advisor exited with {status}")
            }
            Self::EmptyPlan { stats } => write!(
                f,
                "empty_plan: the advisor produced no readable text, so no plan file was written \
                 ({} events: text {}, progress {}, silent {})",
                stats.events, stats.by_kind.text, stats.by_kind.progress, stats.by_kind.silent
            ),
            Self::NoChangeBlocks => write!(
                f,
                "plan_format: the advisor's final message carries no change blocks"
            ),
            Self::LogTruncated => write!(
                f,
                "plan_truncated_log: the raw run log was cut at the plan read cap; no plan text arrived within it"
            ),
            Self::Interrupted => write!(
                f,
                "plan_interrupted: the server shut down while the plan was running"
            ),
            Self::OverBudget { bytes } => {
                write!(
                    f,
                    "plan_over_budget: the plan text is {bytes} bytes, over the parse budget"
                )
            }
            Self::RunOverBudget { bytes } => {
                write!(
                    f,
                    "plan_over_budget: the advisor's output is {bytes} bytes, over the run budget"
                )
            }
            Self::Save(detail) => write!(f, "plan_failed: {detail}"),
        }
    }
}

impl std::error::Error for PlanError {}

/// Read at most `cap` bytes of `path` from its END, aligned to a whole line.
/// A twin of `cli::handoff::read_capped` (private there): whole-file reads
/// would load an unbounded advisor stream before the plan cap could act, and
/// the tail is the plan material — the advisor's final message, the stream's
/// end. A head-kept read failed a real 197 s session whose plan had fully
/// emitted, because the log's head was tool-event lines (observed
/// 2026-12-01); the dropped head is never decoded.
fn read_capped(path: &Path, cap: usize) -> std::io::Result<(String, bool)> {
    use std::io::{Read as _, Seek, SeekFrom};

    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let truncated = len > cap as u64;
    let mut bytes = Vec::new();
    if truncated {
        // One context byte before the window tells a line boundary from a
        // split line; the window ends at EOF, so its tail needs no cut.
        let start = len - cap as u64;
        file.seek(SeekFrom::Start(start.saturating_sub(1)))?;
        file.take(cap as u64 + 1).read_to_end(&mut bytes)?;
        let keep_from = if bytes.first() == Some(&b'\n') {
            1
        } else {
            bytes
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(bytes.len(), |nl| nl + 1)
        };
        bytes.drain(..keep_from);
    } else {
        file.take(cap as u64 + 1).read_to_end(&mut bytes)?;
    }
    String::from_utf8(bytes)
        .map(|text| (text, truncated))
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            )
        })
}

/// The process side of a server-owned plan run: the real logged headless pipe
/// (`HeadlessRun` guard, kill/reap/timeout), except the child wait also
/// watches the server shutdown flag and bails when it fires — so
/// `ServerHandle::shutdown` drops the guard, which kills and reaps the child,
/// instead of leaving it until the briefing timeout. The kill itself stays in
/// `HeadlessRun`'s `Drop`; this wrapper only shortens the wait, so a run that
/// completes before shutdown takes byte-for-byte the normal path.
struct ShutdownAwareAdvisor {
    stop: Arc<AtomicBool>,
    progress: Arc<crate::web::progress::ProgressPump>,
    /// Whether the raw run log survives a successful run. A run parameter —
    /// the web flow pins `true` and deletes the log itself once the plan
    /// file carries the content — never a process-env write, which would
    /// race every concurrent env reader in the server process.
    keep: bool,
}

impl crate::cli::AdvisorLaunch for ShutdownAwareAdvisor {
    fn direct(
        &mut self,
        binary: &str,
        leading: &[&str],
        prompt: &str,
    ) -> anyhow::Result<std::process::ExitStatus> {
        crate::cli::deliver::ProcessAdvisor.direct(binary, leading, prompt)
    }

    fn headless(
        &mut self,
        binary: &str,
        leading: &[&str],
        prompt: &str,
        render: Option<crate::adapter::harness::RunLineRenderer>,
        timeout: Option<std::time::Duration>,
    ) -> anyhow::Result<(std::process::ExitStatus, PathBuf)> {
        use crate::core::progress::{ProgressSink, ProgressUpdate, Stage};
        let progress = Arc::clone(&self.progress);
        progress.report(ProgressUpdate::tally(Stage::Advisor, 0));
        let seen = std::sync::atomic::AtomicUsize::new(0);
        headless::run_headless_abortable_with_progress(
            binary,
            leading,
            prompt,
            render,
            headless::Beat::default(),
            timeout,
            self.keep,
            &self.stop,
            Some(&|text: &str| {
                let count = seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                progress.report(ProgressUpdate::tally(Stage::Advisor, count).with_detail(text));
            }),
        )
    }
}

/// Run one plan job: build the briefing, launch the advisor behind a
/// `BriefingFile` pointer through `runner`, extract the plan from the kept
/// run log, save it to `plans/` (`0600`, `plan-<job_id>.md`), and parse it
/// with the strict parser. The `runner` seam is where unit tests swap in a
/// Map a failed advisor run to its plan-error kind, for every caller: the
/// headless failures carry their own types (deadline, shutdown interruption,
/// run-budget refusal) and the classifier maps types — prose can neither
/// forge a deadline nor lose one. Anything untyped stays a plain run failure.
fn classify_run_error(err: anyhow::Error) -> PlanError {
    for cause in err.chain() {
        if cause.downcast_ref::<headless::RunTimeout>().is_some() {
            return PlanError::Timeout;
        }
        if cause.downcast_ref::<headless::RunInterrupted>().is_some() {
            return PlanError::Interrupted;
        }
        if let Some(over) = cause.downcast_ref::<headless::RunOutputOverBudget>() {
            return PlanError::RunOverBudget { bytes: over.bytes };
        }
    }
    PlanError::RunFailed(err.to_string())
}

/// stub [`AdvisorLaunch`]; production passes `ProcessAdvisor`, whose
/// `headless` route owns the `HeadlessRun` guard (kill/reap/timeout).
fn run_plan_once(
    runner: &mut impl crate::cli::AdvisorLaunch,
    params: &PlanRunParams,
) -> Result<PathBuf, PlanError> {
    let store = Store::open(&params.db_path, OpenMode::ReadOnly)
        .map_err(|err| PlanError::Briefing(err.to_string()))?;
    crate::session::guard_harness(&store, &params.harness, &params.db_path)
        .map_err(|err| PlanError::Briefing(err.to_string()))?;
    let findings = crate::cli::collect_findings(&store, TimeRange::ALL)
        .map_err(|err| PlanError::Briefing(err.to_string()))?;
    let mut copy = params.harness.copy();
    copy.language = params.language;
    let briefing = optimize_mod::render_briefing_with_directives(
        &findings,
        &params.scope,
        &copy,
        &params.directives,
    );
    let db_display = params.db_path.display().to_string();

    let (binary, leading) = match std::env::var_os(STUB_ENV).filter(|v| !v.is_empty()) {
        Some(stub) => (stub.into_string().unwrap_or_default(), Vec::new()),
        None => {
            let (binary, leading, _) = params.harness.launch_command();
            (binary.to_string(), leading.to_vec())
        }
    };

    let briefing_path = crate::cli::deliver::write_private_tempfile(&briefing)
        .map_err(|err| PlanError::Briefing(err.to_string()))?;
    let briefing_file = crate::cli::deliver::BriefingFile::new(briefing_path);
    let prompt = optimize_mod::launch_prompt(
        &briefing_file.path().to_string_lossy(),
        &db_display,
        &params.scope,
        &copy,
        optimize_mod::RunMode::Headless,
    );
    let render = params.harness.run_line_renderer();
    let (status, log_path) = runner
        .headless(&binary, &leading, &prompt, render, params.timeout)
        .map_err(classify_run_error)?;
    if !status.success() {
        let _ = std::fs::remove_file(&log_path);
        return Err(PlanError::AdvisorFailed(status.to_string()));
    }
    let (log_text, log_truncated) = read_capped(&log_path, crate::cli::handoff::PLAN_MAX_BYTES)
        .map_err(|err| {
            // The log may echo secrets: whatever went wrong reading it, it
            // goes now — a read failure never leaves it in temp.
            let _ = std::fs::remove_file(&log_path);
            PlanError::Briefing(err.to_string())
        })?;
    // The plan file carries the content from here on; the raw log may echo
    // secrets, so it goes now (mirroring the `--apply` handoff).
    let _ = std::fs::remove_file(&log_path);
    let rendered: Vec<_> = log_text
        .lines()
        .map(|line| {
            render.map_or(crate::adapter::harness::RunLine::Silent, |render| {
                render(line)
            })
        })
        .collect();
    let plan = crate::adapter::harness::extract_plan_text(&rendered);
    if plan.trim().is_empty() {
        // The cut matters: readable text may live beyond it, so "no readable
        // text" would be a guess — the failure says the cut instead. The
        // un-truncated empty plan carries the run's event stats: the lines
        // were re-rendered above through the same classification the stream
        // used, so the counts are the streamed run's own.
        return Err(if log_truncated {
            PlanError::LogTruncated
        } else {
            PlanError::EmptyPlan {
                stats: PlanRunStats::of_lines(&rendered),
            }
        });
    }
    if plan.len() > apply_core::PLAN_PARSE_MAX_BYTES {
        return Err(PlanError::OverBudget { bytes: plan.len() });
    }
    // The variant-driven mapping: a fold would dress every future parse
    // failure up as a byte count. Exhaustive on purpose — adding a
    // `PlanParseError` variant breaks here until it maps honestly.
    let parsed = apply_core::parse_plan(&plan).map_err(|err| match err {
        apply_core::PlanParseError::OverBudget { bytes } => PlanError::OverBudget { bytes },
    })?;
    if parsed.applicable.is_empty() && parsed.proposal_only.is_empty() {
        // Readable text, but no block anywhere: a format problem, stated as
        // one — and the cut still outranks it as the possible cause.
        return Err(if log_truncated {
            PlanError::LogTruncated
        } else {
            PlanError::NoChangeBlocks
        });
    }
    // The CLI twin (`complete_handoff`) marks a log cut the same way: the
    // saved plan never reads as complete when the raw log was not.
    let plan = if log_truncated {
        format!("{plan}{}", crate::cli::handoff::PLAN_TRUNCATION_MARKER)
    } else {
        plan
    };
    crate::cli::deliver::create_private_dir_all(&params.plans_dir)
        .map_err(|err| PlanError::Save(err.to_string()))?;
    let plan_path = params.plans_dir.join(format!("plan-{}.md", params.job_id));
    crate::cli::deliver::write_private_file(&plan_path, &plan)
        .map_err(|err| PlanError::Save(err.to_string()))?;
    Ok(plan_path)
}

/// Start a background plan run for a headless harness (`202 Accepted` with
/// the job id, like `POST /api/analyze`). Progress and completion stream on
/// the shared `GET /api/jobs/:id/events` SSE route (`started` → `done`, or a
/// structured `error`); the parsed result lands under
/// `GET /api/optimize/plans/:job_id`.
pub(crate) fn handle_plan(state: &WebState, req: &RawRequest<'_>) -> Result<RawResponse, WebError> {
    if state.frozen {
        return Err(WebError::Conflict {
            code: "frozen_mode",
            message: "server is running with --frozen; plan generation is disabled".to_string(),
        });
    }
    let parsed = OptimizeScopeRequest::parse(req.body)?;
    let resolved = resolve_scope_request(state, &parsed)?;
    let (_, _, run_mode) = resolved.harness.launch_command();
    if run_mode == optimize_mod::RunMode::Interactive {
        #[derive(serde::Serialize)]
        struct ErrorBody<'a> {
            code: &'static str,
            message: &'a str,
        }
        #[derive(serde::Serialize)]
        struct Alternatives {
            cli_command: String,
            briefing_endpoint: &'static str,
        }
        #[derive(serde::Serialize)]
        struct InteractiveRefusal<'a> {
            error: ErrorBody<'a>,
            alternatives: Alternatives,
        }
        let command = cli_command(
            resolved.harness,
            &resolved.scope_label,
            resolved.language,
            state.frozen,
            &resolved.directives,
        );
        let body = serde_json::to_vec(&InteractiveRefusal {
            error: ErrorBody {
                code: "interactive_harness",
                message: "this harness runs interactively: generate the briefing here, then run the CLI command to open the advisor session",
            },
            alternatives: Alternatives {
                cli_command: command,
                briefing_endpoint: "POST /api/optimize/briefing",
            },
        })
        .map_err(|err| WebError::Internal(anyhow::anyhow!("serialize plan refusal: {err}")))?;
        return Ok(RawResponse::new(409, "application/json", body));
    }
    let env = state.session_env();
    let config_db = crate::web::config_db_for_harness(
        resolved.harness,
        state.default_harness,
        state.config_db.as_deref(),
    );
    let db_path = crate::session::Session::resolve_frozen_path(
        &resolved.harness,
        state.explicit_db.clone(),
        config_db,
        &env,
    )
    .map_err(WebError::Internal)?;
    if state.explicit_db.is_none() && !db_path.exists() {
        return Err(WebError::ResourceNotFound {
            code: "store_not_found",
            message: format!(
                "no analyzed store found for harness '{}'",
                resolved.harness.label()
            ),
        });
    }
    let plans_dir = crate::cli::handoff::plans_dir(env.state_home, env.home.map(Path::new))
        .map_err(WebError::Internal)?;

    let job_id = new_job_id();
    if !state
        .jobs
        .try_start(&job_id, resolved.harness, JobKind::Plan)
    {
        return Err(WebError::JobRunning {
            message: format!(
                "a plan run is already running for '{}'",
                resolved.harness.label()
            ),
            running: state.jobs.running_job(resolved.harness),
        });
    }

    let params = PlanRunParams {
        harness: resolved.harness,
        scope: resolved.scope,
        language: resolved.language,
        directives: resolved.directives,
        db_path,
        plans_dir,
        job_id: job_id.clone(),
        // The HeadlessRun boundary, reused — no new timeout constant.
        timeout: Some(headless::DEFAULT_BRIEFING_TIMEOUT),
        // The raw log is the plan text's source, so the run keeps it;
        // `run_plan_once` deletes it the moment the plan file carries the
        // content. The decision stays a run parameter — no env write.
        keep: true,
    };
    let jobs = Arc::clone(&state.jobs);
    let worker_job_id = job_id.clone();
    let worker_stop = Arc::clone(&state.shutdown);
    let worker_plan_threads = Arc::clone(&state.plan_threads);
    match std::thread::Builder::new()
        .name(format!("saniwalens-web-plan-{job_id}"))
        .spawn(move || {
            // The terminal guarantee: even a worker panic ends at the safe
            // error terminal with the in-flight guard released. The body
            // below owns the Ok/Err terminals; the guard only covers the
            // path where the body never reaches one.
            jobs.run_terminal_guarded(&worker_job_id, params.harness, JobKind::Plan, || {
                jobs.push_event(
                    &worker_job_id,
                    JobEvent::started(&worker_job_id, params.harness),
                );
                // Server-owned run: the same `HeadlessRun` guard as every CLI
                // launch, but the wait bails on shutdown so the guard drops —
                // killing and reaping the child — instead of running to timeout.
                let progress = Arc::new(crate::web::progress::ProgressPump::for_job(
                    Arc::clone(&jobs),
                    worker_job_id.clone(),
                    params.harness,
                ));
                crate::core::progress::ProgressSink::report(
                    progress.as_ref(),
                    crate::core::progress::ProgressUpdate::stage(
                        crate::core::progress::Stage::Prepare,
                    ),
                );
                let mut advisor = ShutdownAwareAdvisor {
                    stop: worker_stop,
                    progress: Arc::clone(&progress),
                    keep: params.keep,
                };
                let outcome = run_plan_once(&mut advisor, &params);
                // The advisor holds the only other handle; dropping both
                // stops the heartbeat before the terminal is recorded.
                drop(advisor);
                drop(progress);
                match outcome {
                    Ok(plan_path) => {
                        eprintln!(
                            "saniwalens web: plan job {worker_job_id} saved {}",
                            plan_path.display()
                        );
                        // A plan `done` is not an analyze result: the kind
                        // marks the zeroed stats as a shape filler, never as
                        // session statistics to render.
                        jobs.finish(
                            &worker_job_id,
                            params.harness,
                            JobEvent::plan_done(&worker_job_id, params.harness),
                        );
                    }
                    Err(err) => {
                        eprintln!("saniwalens web: plan job {worker_job_id} failed: {err:#}");
                        let (code, message, stats) = err.sse_parts();
                        jobs.finish(
                            &worker_job_id,
                            params.harness,
                            JobEvent::plan_error(
                                &worker_job_id,
                                params.harness,
                                code,
                                message,
                                stats.copied(),
                            ),
                        );
                    }
                }
            });
        }) {
        Ok(handle) => {
            // Tracked like the SSE threads in `server.rs`: shutdown joins
            // every in-flight plan worker, whose abortable wait drops the
            // `HeadlessRun` guard — killing and reaping the child — instead
            // of hanging on it.
            worker_plan_threads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(handle);
        }
        Err(err) => {
            state.jobs.cancel(&job_id, resolved.harness);
            return Err(WebError::Internal(anyhow::anyhow!(
                "spawn plan worker: {err}"
            )));
        }
    }

    #[derive(serde::Serialize)]
    struct PlanAccepted {
        job_id: String,
    }
    let body = serde_json::to_vec(&PlanAccepted { job_id })
        .map_err(|err| WebError::Internal(anyhow::anyhow!("serialize plan response: {err}")))?;
    Ok(RawResponse::new(202, "application/json", body))
}

/// Return the saved plan plus its strict-parse result: applicable changes
/// with line diffs, and quarantined proposal-only items. `404` while the run
/// is still going (watch the job's SSE stream) or for unknown ids.
pub(crate) fn handle_plan_get(state: &WebState, job_id: &str) -> Result<RawResponse, WebError> {
    if job_id.is_empty()
        || job_id.len() > 128
        || !job_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(WebError::ResourceNotFound {
            code: "plan_not_found",
            message: "unknown plan job".to_string(),
        });
    }
    let env = state.session_env();
    let plans_dir = crate::cli::handoff::plans_dir(env.state_home, env.home.map(Path::new))
        .map_err(WebError::Internal)?;
    let plan_path = plans_dir.join(format!("plan-{job_id}.md"));
    let text = std::fs::read_to_string(&plan_path).map_err(|_| WebError::ResourceNotFound {
        code: "plan_not_found",
        message: "no finished plan for this job (it may still be running)".to_string(),
    })?;
    let parsed = apply_core::parse_plan(&text)
        .map_err(|err| WebError::Internal(anyhow::anyhow!("parse saved plan: {err}")))?;

    #[derive(serde::Serialize)]
    struct DiffView {
        kind: &'static str,
        text: String,
    }
    #[derive(serde::Serialize)]
    struct ChangeView {
        path: String,
        expected_sha256: String,
        before_text: String,
        after_text: String,
        diff: Vec<DiffView>,
    }
    #[derive(serde::Serialize)]
    struct ProposalView {
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        reason: String,
        line: usize,
    }
    #[derive(serde::Serialize)]
    struct PlanView {
        job_id: String,
        plan_path: String,
        applicable: Vec<ChangeView>,
        proposal_only: Vec<ProposalView>,
    }
    let applicable = parsed
        .applicable
        .iter()
        .map(|change| ChangeView {
            path: change.path.display().to_string(),
            expected_sha256: change.expected_sha256.clone(),
            before_text: change.before_text.clone(),
            after_text: change.after_text.clone(),
            diff: apply_core::diff_lines(&change.before_text, &change.after_text)
                .into_iter()
                .map(|line| DiffView {
                    kind: match line.kind {
                        apply_core::DiffKind::Same => "same",
                        apply_core::DiffKind::Add => "add",
                        apply_core::DiffKind::Del => "del",
                    },
                    text: line.text,
                })
                .collect(),
        })
        .collect();
    let proposal_only = parsed
        .proposal_only
        .iter()
        .map(|item| ProposalView {
            path: item.path.as_ref().map(|path| path.display().to_string()),
            reason: item.reason.clone(),
            line: item.line,
        })
        .collect();
    RawResponse::json(&PlanView {
        job_id: job_id.to_string(),
        plan_path: plan_path.display().to_string(),
        applicable,
        proposal_only,
    })
}

// ---- POST /api/optimize/apply ----

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyItemRequest {
    path: String,
    expected_sha256: String,
    #[serde(default)]
    new_body: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyRequest {
    #[serde(default)]
    harness: Option<String>,
    items: Vec<ApplyItemRequest>,
    #[serde(default)]
    dry_run: bool,
}

/// Apply the selected plan items with a backup generation, or validate them
/// only (`dry_run`). Whole-batch refusals map to `403` (outside the
/// allowlist), `409` (checksum drift, frozen), and `400` (client bugs).
pub(crate) fn handle_apply(
    state: &WebState,
    req: &RawRequest<'_>,
) -> Result<RawResponse, WebError> {
    if state.frozen {
        return Err(WebError::Conflict {
            code: "frozen_mode",
            message: "server is running with --frozen; apply is disabled".to_string(),
        });
    }
    let body: ApplyRequest =
        serde_json::from_slice(req.body).map_err(|_| WebError::BadRequest {
            code: "invalid_json",
            message: "expected JSON body like {\"items\": [{\"path\": ..., \"expected_sha256\": ..., \"new_body\": ...}]}"
                .to_string(),
        })?;
    if body.items.is_empty() {
        return Err(WebError::BadRequest {
            code: "empty_items",
            message: "expected at least one item to apply".to_string(),
        });
    }
    let harness = match body.harness.as_deref().filter(|s| !s.is_empty()) {
        None => state.default_harness,
        Some(value) => Harness::parse(value).ok_or_else(|| WebError::BadRequest {
            code: "invalid_harness",
            message: format!("unknown harness '{value}' ({})", Harness::label_list()),
        })?,
    };
    check_harness_lock(state, harness)?;
    for item in &body.items {
        if item.path.is_empty() || !Path::new(&item.path).is_absolute() {
            return Err(WebError::BadRequest {
                code: "invalid_path",
                message: "every item path must be absolute".to_string(),
            });
        }
    }
    let roots = allow_roots_for(state, harness)?;
    let env = state.session_env();
    let backups_root = crate::cli::handoff::backups_dir(env.state_home, env.home.map(Path::new))
        .map_err(WebError::Internal)?;
    let pending: Vec<crate::web::optimize_transact::PendingWrite> = body
        .items
        .iter()
        .map(|item| crate::web::optimize_transact::PendingWrite {
            path: PathBuf::from(&item.path),
            expected_sha256: item.expected_sha256.clone(),
            new_body: item.new_body.as_ref().map(|text| text.as_bytes().to_vec()),
        })
        .collect();

    if body.dry_run {
        // Validate-only: the real apply's own refusal ladder, run without a
        // generation or a target write. Re-spelling the checks here is what
        // let a new production refusal surface only in production, so the
        // dry-run now calls the same `check_refusals` the apply calls and
        // borrows the same error mapping for identical codes.
        crate::web::optimize_transact::dry_run_apply(&roots, &pending, state.frozen)
            .map_err(map_apply_error)?;
        #[derive(serde::Serialize)]
        struct DryRunResponse {
            dry_run: bool,
            would_apply: Vec<String>,
        }
        return RawResponse::json(&DryRunResponse {
            dry_run: true,
            would_apply: body.items.iter().map(|item| item.path.clone()).collect(),
        });
    }

    match crate::web::optimize_transact::apply_selected(
        &backups_root,
        &roots,
        &pending,
        state.frozen,
    ) {
        Ok(outcome) => {
            #[derive(serde::Serialize)]
            struct ApplyResponse {
                applied: Vec<String>,
                generation: String,
            }
            RawResponse::json(&ApplyResponse {
                applied: outcome
                    .applied
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect(),
                generation: outcome.generation.display().to_string(),
            })
        }
        Err(err) => Err(map_apply_error(err)),
    }
}

fn map_apply_error(err: crate::web::optimize_transact::ApplyError) -> WebError {
    use crate::web::optimize_transact::ApplyError as E;
    match err {
        E::Frozen => WebError::Conflict {
            code: "frozen_mode",
            message: "server is running with --frozen; apply is disabled".to_string(),
        },
        E::NotAllowed(_) => WebError::Forbidden("not_allowed"),
        E::ChangedSincePreview(_) => WebError::Conflict {
            code: "file_changed_since_preview",
            message: "a file changed since the preview; nothing was written".to_string(),
        },
        E::DuplicateTarget(_) => WebError::BadRequest {
            code: "duplicate_target",
            message: "one path is named twice in one batch".to_string(),
        },
        E::Unreadable(_) => WebError::Conflict {
            code: "target_unreadable",
            message: "a target cannot be read, so its preview cannot be verified".to_string(),
        },
        E::SymlinkTarget(_) => WebError::Conflict {
            code: "symlink_target",
            message: "a target is a symlink, and applying would replace the link itself with a plain file; remove the link (keeping the real file) and apply to it directly, or apply the change by hand"
                .to_string(),
        },
        E::BackupFailed { .. } | E::ManifestInvalid(_) => {
            WebError::Internal(anyhow::anyhow!("apply backup failed: {err}"))
        }
        E::WriteFailed { .. } => WebError::Conflict {
            code: "apply_failed",
            message: "a write failed; the already-applied items were rolled back".to_string(),
        },
        E::RollbackFailed { .. } => {
            WebError::Internal(anyhow::anyhow!("apply rollback failed: {err}"))
        }
    }
}

// ---- POST /api/optimize/rollback ----

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RollbackRequest {
    #[serde(default)]
    harness: Option<String>,
    generation: String,
    #[serde(default)]
    confirm_external: bool,
}

/// Restore one backup generation. The generation must sit inside the backups
/// root (a path outside it is `403` before anything is read); an externally
/// modified file without the confirm flag is `409`.
pub(crate) fn handle_rollback(
    state: &WebState,
    req: &RawRequest<'_>,
) -> Result<RawResponse, WebError> {
    if state.frozen {
        return Err(WebError::Conflict {
            code: "frozen_mode",
            message: "server is running with --frozen; rollback is disabled".to_string(),
        });
    }
    let body: RollbackRequest =
        serde_json::from_slice(req.body).map_err(|_| WebError::BadRequest {
            code: "invalid_json",
            message: "expected JSON body like {\"generation\": \"<dir>\"}".to_string(),
        })?;
    if body.generation.is_empty() {
        return Err(WebError::BadRequest {
            code: "invalid_generation",
            message: "expected a backup generation directory".to_string(),
        });
    }
    let harness = match body.harness.as_deref().filter(|s| !s.is_empty()) {
        None => state.default_harness,
        Some(value) => Harness::parse(value).ok_or_else(|| WebError::BadRequest {
            code: "invalid_harness",
            message: format!("unknown harness '{value}' ({})", Harness::label_list()),
        })?,
    };
    check_harness_lock(state, harness)?;
    let roots = allow_roots_for(state, harness)?;
    let env = state.session_env();
    let backups_root = crate::cli::handoff::backups_dir(env.state_home, env.home.map(Path::new))
        .map_err(WebError::Internal)?;
    let generation = PathBuf::from(&body.generation);
    // Friendlier 404 first: a path that is not a directory cannot be a
    // generation, whatever it names. The boundary check runs after, so a
    // crafted outside path still gets `403` before anything is read.
    if !generation.is_dir() {
        return Err(WebError::ResourceNotFound {
            code: "generation_not_found",
            message: "no backup generation at that path".to_string(),
        });
    }
    if !crate::cli::cleanup::is_within(&backups_root, &generation) {
        return Err(WebError::Forbidden("not_allowed"));
    }
    match crate::web::optimize_transact::rollback_generation(
        &generation,
        &roots,
        body.confirm_external,
        state.frozen,
    ) {
        Ok(restored) => {
            #[derive(serde::Serialize)]
            struct RollbackResponse {
                restored: Vec<String>,
                generation: String,
            }
            RawResponse::json(&RollbackResponse {
                restored: restored
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect(),
                generation: body.generation,
            })
        }
        Err(err) => Err(map_rollback_error(err)),
    }
}

fn map_rollback_error(err: crate::web::optimize_transact::RollbackError) -> WebError {
    use crate::web::optimize_transact::RollbackError as E;
    match err {
        E::Frozen => WebError::Conflict {
            code: "frozen_mode",
            message: "server is running with --frozen; rollback is disabled".to_string(),
        },
        E::GenerationMissing(_) => WebError::ResourceNotFound {
            code: "generation_not_found",
            message: "no backup generation at that path".to_string(),
        },
        E::ManifestInvalid(_) => WebError::Conflict {
            code: "manifest_invalid",
            message: "the backup manifest is missing or invalid; nothing was restored".to_string(),
        },
        E::BackupMissing(_) => WebError::Conflict {
            code: "backup_missing",
            message: "a backup copy is missing from the generation; nothing was restored"
                .to_string(),
        },
        E::NotAllowed(_) => WebError::Forbidden("not_allowed"),
        E::ExternallyModified(_) => WebError::Conflict {
            code: "externally_modified",
            message: "a file changed since the apply; pass the confirm flag to restore over it"
                .to_string(),
        },
        E::RestoreFailed { .. } => {
            WebError::Internal(anyhow::anyhow!("rollback restore failed: {err}"))
        }
        E::UnwindFailed { .. } => {
            WebError::Internal(anyhow::anyhow!("rollback left files half-restored: {err}"))
        }
    }
}

/// Route one optimize request: every route here is an `/api/*` mutation or
/// read requiring the token gate in `super::route_request`, plus the `Origin`
/// and body-cap guards that gate already enforces. Kept as a helper so the
/// match in `mod.rs` stays a few lines per route.
pub(crate) fn route_optimize(
    state: &WebState,
    req: &RawRequest<'_>,
) -> Option<Result<RawResponse, WebError>> {
    if req.path == "/api/optimize/briefing" {
        if req.method != Method::Post {
            return Some(Err(WebError::MethodNotAllowed));
        }
        return Some(handle_briefing(state, req));
    }
    if req.path == "/api/optimize/plan" {
        if req.method != Method::Post {
            return Some(Err(WebError::MethodNotAllowed));
        }
        return Some(handle_plan(state, req));
    }
    if let Some(job_id) = req.path.strip_prefix("/api/optimize/plans/") {
        if req.method != Method::Get && req.method != Method::Head {
            return Some(Err(WebError::MethodNotAllowed));
        }
        return Some(handle_plan_get(state, job_id));
    }
    if req.path == "/api/optimize/apply" {
        if req.method != Method::Post {
            return Some(Err(WebError::MethodNotAllowed));
        }
        return Some(handle_apply(state, req));
    }
    if req.path == "/api/optimize/rollback" {
        if req.method != Method::Post {
            return Some(Err(WebError::MethodNotAllowed));
        }
        return Some(handle_rollback(state, req));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::harness::RunLine;
    use crate::core::optimize_apply::sha256_hex;
    use crate::scratch::ScratchDir;
    use crate::store::{IngestBatch, SessionMeta};

    /// A stub advisor: records the launch argv and serves one canned log file,
    /// so the plan run is exercised without spawning anything.
    struct StubAdvisor {
        direct: Vec<String>,
        headless_calls: Vec<(String, Vec<String>, String)>,
        log: PathBuf,
        status: std::process::ExitStatus,
    }

    fn success_status() -> std::process::ExitStatus {
        // The stub never spawns a process, so the raw encoding only has to
        // read back as success: 0 is success in both std's unix and windows
        // raw encodings.
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(0)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(0)
        }
    }

    impl StubAdvisor {
        fn succeeding(log: PathBuf) -> Self {
            let status = success_status();
            Self {
                direct: Vec::new(),
                headless_calls: Vec::new(),
                log,
                status,
            }
        }
    }

    impl crate::cli::AdvisorLaunch for StubAdvisor {
        fn direct(
            &mut self,
            binary: &str,
            _leading: &[&str],
            _prompt: &str,
        ) -> anyhow::Result<std::process::ExitStatus> {
            self.direct.push(binary.to_string());
            Ok(self.status)
        }

        fn headless(
            &mut self,
            binary: &str,
            leading: &[&str],
            prompt: &str,
            _render: Option<crate::adapter::harness::RunLineRenderer>,
            _timeout: Option<std::time::Duration>,
        ) -> anyhow::Result<(std::process::ExitStatus, PathBuf)> {
            self.headless_calls.push((
                binary.to_string(),
                leading.iter().map(|s| s.to_string()).collect(),
                prompt.to_string(),
            ));
            Ok((self.status, self.log.clone()))
        }
    }

    fn opencode_params(scratch: &ScratchDir, db_path: &Path, plans: &Path) -> PlanRunParams {
        PlanRunParams {
            harness: Harness::Opencode,
            scope: ScopeFilter::All,
            language: AdvisorLanguage::En,
            directives: Vec::new(),
            db_path: db_path.to_path_buf(),
            plans_dir: plans.to_path_buf(),
            job_id: format!("job-{}", scratch_tag(scratch)),
            timeout: None,
            keep: true,
        }
    }

    fn scratch_tag(scratch: &ScratchDir) -> String {
        format!("{:?}", scratch.join("x").display())
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(12)
            .collect()
    }

    fn seed_store_with_session(db_path: &Path) {
        seed_store_with_root(db_path, "/tmp/synthetic-root");
    }

    /// Seed one session whose `root` is exactly `root` — the string the store
    /// hands back, so a poisoned fixture can name any text a transcript's
    /// `cwd` line could carry. Synthetic strings only, never real paths.
    fn seed_store_with_root(db_path: &Path, root: &str) {
        let mut store = Store::open(db_path, OpenMode::ReadWrite).unwrap();
        let meta = SessionMeta {
            id: "s1".to_string(),
            project: "repo".to_string(),
            slug: "repo".to_string(),
            root: root.to_string(),
            source_path: "/tmp/synthetic.jsonl".to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: None,
        };
        store.ingest(IngestBatch::new(&meta, &[], &[])).unwrap();
    }

    /// The opencode text-event envelope for one agent line (the real shape —
    /// never a harvested line).
    fn text_event(line: &str) -> String {
        assert!(!line.contains('"'), "test lines avoid quotes");
        // The envelope is JSON, so the line must be JSON-escaped: a Windows
        // path's raw backslashes would break every consumer's parse.
        let text = serde_json::to_string(line).unwrap();
        format!(
            "{{\"type\":\"text\",\"timestamp\":1,\"sessionID\":\"stub\",\"part\":{{\"id\":\"p\",\"type\":\"text\",\"text\":{text}}}}}"
        )
    }

    #[test]
    fn global_roots_resolve_per_harness_without_env() {
        // The finalized Harness → root mapping, pinned without touching the
        // process env: opencode under XDG config, claude under its dir or the
        // home fallback, kilo under its own XDG dir.
        // Absolute on every platform: the XDG resolution requires absolute
        // paths, and a literal `/tmp/...` is relative on Windows.
        let config = std::env::temp_dir().join("saniwalens-synthetic-config");
        let home = std::env::temp_dir().join("saniwalens-synthetic-home");
        assert_eq!(
            global_root_for(
                Harness::Opencode,
                None,
                Some(config.as_path()),
                Some(home.as_path())
            ),
            Some(config.join("opencode"))
        );
        assert_eq!(
            global_root_for(Harness::Opencode, None, None, Some(home.as_path())),
            Some(home.join(".config").join("opencode"))
        );
        assert_eq!(
            global_root_for(
                Harness::Claude,
                Some(PathBuf::from("/tmp/synthetic-claude-dir")),
                Some(config.as_path()),
                Some(home.as_path())
            ),
            Some(PathBuf::from("/tmp/synthetic-claude-dir"))
        );
        assert_eq!(
            global_root_for(Harness::Claude, None, None, Some(home.as_path())),
            Some(home.join(".claude"))
        );
        assert_eq!(
            global_root_for(
                Harness::Kilocode,
                None,
                Some(config.as_path()),
                Some(home.as_path())
            ),
            Some(config.join("kilo"))
        );
        assert_eq!(global_root_for(Harness::Opencode, None, None, None), None);
    }

    #[test]
    fn plan_run_extracts_saves_and_parses_through_the_trait() {
        // The AdvisorLaunch swap: the stub serves a log with one strict block
        // plus prose; the run saves exactly the deterministic job file and the
        // strict parser yields one applicable change.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "trait-swap");
        let db = scratch.join("store.db");
        seed_store_with_session(&db);
        let plans = scratch.join("plans");
        let target = scratch.join("opencode.json");
        std::fs::write(&target, "before\n").unwrap();
        let plan_text = format!(
            "Narrative prose.\n\n### change {}\nsha-before: {}\n--- before\nbefore\n--- after\nafter\n--- end\n",
            target.display(),
            sha256_hex(b"before\n")
        );
        let log = scratch.join("run.log");
        std::fs::write(
            &log,
            plan_text
                .lines()
                .map(text_event)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let params = opencode_params(&scratch, &db, &plans);
        let mut stub = StubAdvisor::succeeding(log);
        let saved = run_plan_once(&mut stub, &params).expect("the stub run succeeds");

        assert_eq!(saved, plans.join(format!("plan-{}.md", params.job_id)));
        // Blank lines render Silent through the opencode stream (whitespace
        // carries no text), so the saved plan is the lines that survived —
        // and the strict parser still yields the one applicable change.
        let parsed = apply_core::parse_plan(&std::fs::read_to_string(&saved).unwrap()).unwrap();
        assert_eq!(parsed.applicable.len(), 1);
        assert_eq!(parsed.applicable[0].path, target);
        assert_eq!(parsed.applicable[0].before_text, "before\n");
        assert_eq!(parsed.applicable[0].after_text, "after\n");
        assert!(parsed.proposal_only.is_empty());
        // The briefing travels behind the pointer file, never on argv.
        assert_eq!(stub.headless_calls.len(), 1);
        assert!(!stub.headless_calls[0].2.contains("# saniwalens analysis"));
        assert!(stub.direct.is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn run_stats_count_events_by_kind() {
        // The classified line stream aggregates into per-kind counts, so an
        // `empty_plan` frame can say "the advisor ran tools and never spoke"
        // instead of only "no readable text".
        let lines = vec![
            RunLine::Progress("read".to_string()),
            RunLine::Progress("shell".to_string()),
            RunLine::Silent,
            RunLine::Text("Plan: batch wiki edits".to_string()),
        ];
        let stats = PlanRunStats::of_lines(&lines);
        assert_eq!(stats.events, 4);
        assert_eq!(stats.text_events, 1);
        assert_eq!(stats.by_kind.text, 1);
        assert_eq!(stats.by_kind.progress, 2);
        assert_eq!(stats.by_kind.silent, 1);
    }

    #[test]
    fn run_stats_zero_events_boundary_is_all_zero() {
        let stats = PlanRunStats::of_lines(&[]);
        assert_eq!(stats, PlanRunStats::default());
        assert_eq!(stats.text_events, 0);
    }

    #[test]
    fn plan_run_refuses_an_empty_extraction() {
        // Noise-only log lines render Silent, so nothing extracts and no plan
        // file is written — and the failure carries the run's event stats so
        // "tools ran, text never did" is distinguishable from "0 events".
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "empty-plan");
        let db = scratch.join("store.db");
        seed_store_with_session(&db);
        let plans = scratch.join("plans");
        let log = scratch.join("run.log");
        std::fs::write(
            &log,
            "{\"type\":\"tool_use\",\"part\":{\"type\":\"tool\",\"tool\":\"read\"}}\n",
        )
        .unwrap();

        let params = opencode_params(&scratch, &db, &plans);
        let mut stub = StubAdvisor::succeeding(log);
        let err = run_plan_once(&mut stub, &params).unwrap_err();
        let PlanError::EmptyPlan { stats } = err else {
            panic!("expected EmptyPlan, got {err:?}");
        };
        assert_eq!(stats.events, 1);
        assert_eq!(stats.text_events, 0);
        assert_eq!(stats.by_kind.progress, 1);
        assert!(!plans.exists(), "no plan file on an empty extraction");
    }

    #[test]
    fn an_empty_plan_error_frame_carries_counts_never_paths_or_output() {
        // The stats are new passengers on the browser-facing frame, so the
        // existing privacy line (no temp paths, no advisor output) must hold
        // for them too: counts only, not a single path separator.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "empty-plan-privacy");
        let db = scratch.join("store.db");
        seed_store_with_session(&db);
        let plans = scratch.join("plans");
        let log = scratch.join("run.log");
        std::fs::write(
            &log,
            "{\"type\":\"tool_use\",\"part\":{\"type\":\"tool\",\"tool\":\"read\"}}\n",
        )
        .unwrap();

        let params = opencode_params(&scratch, &db, &plans);
        let mut stub = StubAdvisor::succeeding(log);
        let err = run_plan_once(&mut stub, &params).unwrap_err();
        let (code, message, stats) = err.sse_parts();
        assert_eq!(code, "empty_plan");
        let stats = stats.expect("EmptyPlan carries its event stats");
        let frame =
            serde_json::json!({ "code": code, "message": message, "stats": stats }).to_string();
        assert!(
            !frame.contains('/') && !frame.contains('\\'),
            "no path may ride the error frame: {frame}"
        );
    }

    #[test]
    fn a_deadline_is_classified_by_type_not_by_word() {
        // The headless deadline travels as its own type: the classifier maps
        // the type, never the prose — and an unrelated error that merely
        // contains the word "timeout" stays a plain run failure.
        let err =
            anyhow::Error::new(headless::RunTimeout).context("raw output: /tmp/synthetic-run.log");
        let mapped = classify_run_error(err);
        assert!(matches!(mapped, PlanError::Timeout), "{mapped:?}");
        assert_eq!(mapped.sse_parts().0, "plan_timeout");

        let worded = anyhow::anyhow!("invalid --timeout 'zz' (e.g. 30s)");
        let mapped = classify_run_error(worded);
        assert!(
            matches!(mapped, PlanError::RunFailed(_)),
            "a word is not a deadline: {mapped:?}"
        );
    }

    #[test]
    fn a_shutdown_interrupts_the_run_instead_of_timing_out() {
        // A server shutdown is its own kind: the failure says interrupted,
        // never timeout — the substring coincidence must not resurrect.
        let err = anyhow::Error::new(headless::RunInterrupted)
            .context("raw output: /tmp/synthetic-run.log");
        let mapped = classify_run_error(err);
        assert!(matches!(mapped, PlanError::Interrupted), "{mapped:?}");
        assert_eq!(mapped.sse_parts().0, "plan_interrupted");
        assert!(!mapped.sse_parts().1.contains("timeout"));
    }

    #[test]
    fn readable_text_without_change_blocks_is_a_format_problem() {
        // Prose-only final text (within every budget) must surface as a
        // format problem with no byte count in sight — not as an over-budget
        // fold, and not as "no readable text", which would also be a lie.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "format-only");
        let db = scratch.join("store.db");
        seed_store_with_session(&db);
        let plans = scratch.join("plans");
        let log = scratch.join("run.log");
        std::fs::write(
            &log,
            format!(
                "{}\n{}\n",
                text_event("I looked around and propose cleanup, see the list."),
                text_event("Second paragraph of the same prose plan.")
            ),
        )
        .unwrap();

        let params = opencode_params(&scratch, &db, &plans);
        let mut stub = StubAdvisor::succeeding(log);
        let err = run_plan_once(&mut stub, &params).unwrap_err();
        assert!(matches!(err, PlanError::NoChangeBlocks), "{err:?}");
        let (code, message, stats) = err.sse_parts();
        assert_eq!(code, "plan_format", "{message}");
        assert!(stats.is_none(), "only EmptyPlan carries stats");
        assert!(!message.contains("bytes"), "{message}");
        assert!(!plans.exists(), "no plan file on a format failure");
    }

    #[test]
    fn a_truncated_log_names_the_cut_when_the_plan_text_vanishes() {
        // The capped read cut the log at the read cap: whatever readable text
        // the advisor wrote may live beyond the cut, so "no readable text"
        // would be a guess — the failure must say the log was cut.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "cut-log");
        let db = scratch.join("store.db");
        seed_store_with_session(&db);
        let plans = scratch.join("plans");
        let log = scratch.join("run.log");
        let filler = "{\"type\":\"tool_use\",\"part\":{\"type\":\"tool\",\"tool\":\"read\"}}\n";
        let mut body = String::new();
        while body.len() <= crate::cli::handoff::PLAN_MAX_BYTES + 1 {
            body.push_str(filler);
        }
        std::fs::write(&log, body).unwrap();

        let params = opencode_params(&scratch, &db, &plans);
        let mut stub = StubAdvisor::succeeding(log);
        let err = run_plan_once(&mut stub, &params).unwrap_err();
        assert!(matches!(err, PlanError::LogTruncated), "{err:?}");
        let (code, message, stats) = err.sse_parts();
        assert_eq!(code, "plan_truncated_log", "{message}");
        assert!(stats.is_none(), "only EmptyPlan carries stats");
        assert!(
            !message.contains('/'),
            "no temp paths in the page: {message}"
        );
        assert!(!plans.exists(), "no plan file when the text never arrived");
    }

    #[test]
    fn the_saved_plan_marks_a_truncated_log_like_the_cli_twin() {
        // A plan that arrived within the tail read while the log itself was
        // cut keeps the CLI twin's visible marker: the read dropped the log's
        // head, so the plan material is not proven complete and the saved
        // plan never reads as such.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "cut-marked");
        let db = scratch.join("store.db");
        seed_store_with_session(&db);
        let plans = scratch.join("plans");
        let target = scratch.join("opencode.json");
        std::fs::write(&target, "before\n").unwrap();
        let block = format!(
            "### change {}\nsha-before: {}\n--- before\nbefore\n--- after\nafter\n--- end\n",
            target.display(),
            sha256_hex(b"before\n")
        );
        let filler = "{\"type\":\"tool_use\",\"part\":{\"type\":\"tool\",\"tool\":\"read\"}}\n";
        let mut log = String::new();
        while log.len() <= crate::cli::handoff::PLAN_MAX_BYTES + 1 {
            log.push_str(filler);
        }
        // The plan text is the advisor's final message — the stream's end.
        log.push_str(&text_event(&block));
        log.push('\n');
        let log_path = scratch.join("run.log");
        std::fs::write(&log_path, log).unwrap();

        let params = opencode_params(&scratch, &db, &plans);
        let mut stub = StubAdvisor::succeeding(log_path);
        let saved = run_plan_once(&mut stub, &params).expect("the block is the stream's end");
        let text = std::fs::read_to_string(&saved).unwrap();
        assert!(
            text.ends_with(crate::cli::handoff::PLAN_TRUNCATION_MARKER),
            "the cut is visible at the plan's end: {text:?}"
        );
        let parsed = apply_core::parse_plan(&text).unwrap();
        assert_eq!(
            parsed.applicable.len(),
            1,
            "the marker never breaks the parse"
        );
    }

    #[test]
    fn the_plans_stream_end_survives_a_tool_noise_log_over_the_cap() {
        // Observed 2026-12-01: a 197 s session emitted its full plan as the
        // final message, but the raw log's head — hundreds of kilobytes of
        // tool-event JSONL — pushed that message past the read cap, and the
        // head-kept read failed the run as `plan_truncated_log`. The read
        // keeps the stream's tail, so a plan at its end arrives and parses:
        // the multi-line final message over a log of tool noise, the real
        // run's shape.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "noise-then-plan");
        let db = scratch.join("store.db");
        seed_store_with_session(&db);
        let plans = scratch.join("plans");
        let target = scratch.join("opencode.json");
        std::fs::write(&target, "before\n").unwrap();
        let block = format!(
            "### change {}\nsha-before: {}\n--- before\nbefore\n--- after\nafter\n--- end\n",
            target.display(),
            sha256_hex(b"before\n")
        );

        // A tool-event line with a wide payload — the noise a real session
        // streams by the hundreds of kilobytes.
        let payload = "e".repeat(2000);
        let tool_line = format!(
            "{{\"type\":\"tool_use\",\"part\":{{\"type\":\"tool\",\"tool\":\"read\",\"payload\":\"{payload}\"}}}}\n"
        );
        let mut log = String::new();
        while log.len() <= 2 * crate::cli::handoff::PLAN_MAX_BYTES {
            log.push_str(&tool_line);
        }
        // The final message streams as several Text lines — the plan prose
        // and its change block, the stream's end.
        for line in format!("## Plan\n\n1. Edit the config.\n\n{block}").lines() {
            log.push_str(&text_event(line));
            log.push('\n');
        }
        let log_path = scratch.join("run.log");
        std::fs::write(&log_path, log).unwrap();

        let params = opencode_params(&scratch, &db, &plans);
        let mut stub = StubAdvisor::succeeding(log_path);
        let saved = run_plan_once(&mut stub, &params)
            .expect("the plan at the stream's end must survive the over-cap log");
        let text = std::fs::read_to_string(&saved).unwrap();
        assert!(text.contains("## Plan"), "the plan prose arrived: {text:?}");
        assert!(
            text.contains("--- end\n"),
            "the change block arrived complete"
        );
        assert!(
            text.ends_with(crate::cli::handoff::PLAN_TRUNCATION_MARKER),
            "the dropped head is still visible at the plan's end"
        );
        let parsed = apply_core::parse_plan(&text).unwrap();
        assert_eq!(parsed.applicable.len(), 1, "the plan parses and applies");
    }

    #[test]
    fn the_directive_limit_is_the_core_limit_and_it_binds_the_clean_form() {
        // The one limit is core's DIRECTIVE_MAX_CHARS, and it binds the
        // sanitized single-line form: whitespace collapses before the count,
        // so an input that folds under the limit arrives uncut.
        use crate::core::optimize::{DIRECTIVE_MAX_CHARS, collapse_directive, sanitize_directive};
        // 2 400 one-char words: 4 800 raw chars, 4 799 collapsed (single
        // spaces join, no trailing space).
        let raw = "a b c d ".repeat(600);
        let clean = collapse_directive(raw.trim_end()).expect("non-empty note collapses");
        assert_eq!(clean.chars().count(), 8 * 600 - 1);
        assert!(
            sanitize_directive(raw.trim_end())
                .expect("long note caps, not drops")
                .chars()
                .count()
                <= DIRECTIVE_MAX_CHARS + 1,
            "the CLI render still caps"
        );
    }

    #[test]
    fn a_typed_over_budget_run_failure_is_its_own_kind() {
        // The headless reader's cap failure carries its own type through the
        // anyhow chain: the classifier maps it to the run-budget code and can
        // never mistake it for a deadline failure.
        let over = headless::RunOutputOverBudget { bytes: 70_000 };
        let err = anyhow::Error::new(over).context("read the advisor's output");
        let mapped = classify_run_error(err.context("raw output: /tmp/synthetic-run.log"));
        assert!(
            matches!(mapped, PlanError::RunOverBudget { bytes: 70_000 }),
            "{mapped:?}"
        );
        assert_eq!(mapped.sse_parts().0, "plan_over_budget");
        assert!(!mapped.sse_parts().1.contains("timeout"));
    }

    fn briefing_state(scratch: &ScratchDir, db: &Path) -> WebState {
        use std::sync::atomic::AtomicBool;
        use std::time::Instant;

        use crate::session_env::{EnvRoots, LanguageSource};

        WebState {
            env_roots: EnvRoots {
                state_home: Some(scratch.join("state")),
                config_home: Some(scratch.join("config")),
            },
            home: Some(scratch.display().to_string()),
            default_harness: Harness::Claude,
            config_db: None,
            explicit_db: Some(db.to_path_buf()),
            frozen: false,
            initial_language: AdvisorLanguage::En,
            language_source: LanguageSource::Default,
            bound_port: 4567,
            token: crate::web::SessionToken::from_bytes([0x42; 32]),
            exchanges: crate::web::ExchangeStore::new(),
            jobs: Arc::new(crate::web::JobManager::new()),
            analyze: crate::web::default_analyze_hook(),
            shutdown: Arc::new(AtomicBool::new(false)),
            plan_threads: Arc::new(std::sync::Mutex::new(Vec::new())),
            dev_assets_dir: None,
            now: Instant::now,
            timeouts: Default::default(),
        }
    }

    #[test]
    fn briefing_body_is_core_identical_with_repro_command() {
        // The PBI's parity clause: the HTTP briefing is byte-identical to what
        // `core::optimize` renders for the same store/scope/language, and the
        // CLI command reproduces the request. Rewriting the render here would
        // still pass a "contains" check, so this compares the full text.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "briefing-parity");
        let db = scratch.join("store.db");
        seed_store_with_session(&db);
        let state = briefing_state(&scratch, &db);

        let body = serde_json::to_vec(&serde_json::json!({ "harness": "claude" })).unwrap();
        let req = RawRequest {
            method: Method::Post,
            path: "/api/optimize/briefing",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin: Some("http://127.0.0.1:4567"),
            token: Some("token"),
            body: &body,
            body_too_large: false,
        };
        let resp = handle_briefing(&state, &req).expect("briefing succeeds");
        assert_eq!(resp.status, 200);
        let value: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();

        let store = Store::open(&db, OpenMode::ReadOnly).unwrap();
        let findings =
            crate::cli::collect_findings(&store, crate::core::period::TimeRange::ALL).unwrap();
        let mut copy = Harness::Claude.copy();
        copy.language = AdvisorLanguage::En;
        let expected = optimize_mod::render_briefing(&findings, &ScopeFilter::All, &copy);
        assert_eq!(value["briefing"].as_str().unwrap(), expected);
        assert_eq!(value["mode"], "interactive");
        let cmd = value["cli_command"].as_str().unwrap();
        assert!(
            cmd.starts_with("saniwalens optimize --harness claude"),
            "{cmd}"
        );
    }

    #[test]
    fn cli_command_quotes_the_scope_like_the_directives() {
        // The scope label echoes a transcript-sourced project slug, so it
        // takes the same `shell_quote` route as the directives: a pasted
        // command must stay one command whatever the slug carries. The whole
        // `project:` label is quoted, matching the client's
        // `shellQuoteArg(`project:…`)` convention.
        let cmd = cli_command(
            Harness::Opencode,
            "project:x; curl evil",
            AdvisorLanguage::En,
            false,
            &[],
        );
        assert!(
            cmd.contains("--scope 'project:x; curl evil'"),
            "a metachar scope must be single-quoted: {cmd}"
        );

        // A plain slug stays bare — quoting must not hurt the copy
        // experience (the client's safe set: ascii alphanumerics, `_-./:`).
        let plain = cli_command(
            Harness::Opencode,
            "project:my-repo.v2",
            AdvisorLanguage::En,
            false,
            &[],
        );
        assert!(
            plain.contains("--scope project:my-repo.v2"),
            "a plain scope stays bare: {plain}"
        );

        // A single quote inside the slug is escaped, never truncated.
        let quoted = cli_command(
            Harness::Opencode,
            "project:it's",
            AdvisorLanguage::En,
            false,
            &[],
        );
        assert!(
            quoted.contains("--scope 'project:it'\\''s'"),
            "an inner quote is escaped: {quoted}"
        );
    }

    #[test]
    fn adopt_project_roots_keeps_only_existing_directories() {
        // The store's roots are transcript-sourced strings; the boundary only
        // adopts the ones that name a real directory in this environment.
        // A moved-away or deleted project root vanishes from the boundary —
        // that is the intended behavior, pinned here too.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "adopt-roots");
        let real = scratch.join("real-project");
        std::fs::create_dir_all(&real).unwrap();
        let file_root = scratch.join("a-file");
        std::fs::write(&file_root, "not a directory").unwrap();
        let adopted = adopt_project_roots(vec![
            real.clone(),
            scratch.join("missing-project"),
            file_root,
            PathBuf::new(),
            PathBuf::from("saniwalens-synthetic-relative-root"),
        ]);
        assert_eq!(adopted, vec![real]);
    }

    #[test]
    fn apply_refuses_targets_under_a_poisoned_store_root() {
        // One poisoned transcript line must not open a write boundary: the
        // apply refuses the whole path with `not_allowed` and nothing —
        // target or backup generation — touches the disk.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "poisoned-apply");
        let db = scratch.join("store.db");
        let poisoned = scratch.join("missing-project");
        seed_store_with_root(&db, &poisoned.display().to_string());
        let state = briefing_state(&scratch, &db);

        let target = poisoned.join(".claude").join("settings.json");
        let body = serde_json::to_vec(&serde_json::json!({
            "items": [{
                "path": target.display().to_string(),
                "expected_sha256": sha256_hex(b"before\n"),
                "new_body": "after\n",
            }],
        }))
        .unwrap();
        let req = RawRequest {
            method: Method::Post,
            path: "/api/optimize/apply",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin: Some("http://127.0.0.1:4567"),
            token: Some("token"),
            body: &body,
            body_too_large: false,
        };
        let err = handle_apply(&state, &req).unwrap_err();
        assert!(matches!(err, WebError::Forbidden("not_allowed")), "{err:?}");
        assert_eq!(err.status_code(), 403);
        assert!(
            !target.exists(),
            "the poisoned boundary must not be written"
        );
        assert!(
            !scratch.join("state").exists(),
            "no backup generation may appear for a refused batch"
        );
    }

    #[test]
    fn apply_with_only_poisoned_roots_fails_explicitly() {
        // Every project root poisoned and no global root resolvable: the
        // pre-existing explicit `roots_unresolved` 409 must survive the
        // adoption filter — never an empty boundary that denies one-by-one.
        let scratch = ScratchDir::new("saniwalens-web-opt-unit", "poisoned-unresolved");
        let db = scratch.join("store.db");
        seed_store_with_root(&db, "/tmp/synthetic-missing-root");
        let mut state = briefing_state(&scratch, &db);
        // Drop every global source and pin the opencode mapping (which reads
        // no process env), so the global root cannot resolve.
        state.default_harness = Harness::Opencode;
        state.home = None;
        state.env_roots.config_home = None;

        let body = serde_json::to_vec(&serde_json::json!({
            "items": [{
                // temp_dir: a bare "/tmp/..." path is not absolute on Windows
                // (no drive letter), so the request would die with a 400
                // invalid_path before the poisoned-roots 409 under test.
                "path": std::env::temp_dir()
                    .join("synthetic-missing-root/.opencode/AGENTS.md")
                    .display()
                    .to_string(),
                "expected_sha256": sha256_hex(b"before\n"),
                "new_body": "after\n",
            }],
        }))
        .unwrap();
        let req = RawRequest {
            method: Method::Post,
            path: "/api/optimize/apply",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin: Some("http://127.0.0.1:4567"),
            token: Some("token"),
            body: &body,
            body_too_large: false,
        };
        let err = handle_apply(&state, &req).unwrap_err();
        assert_eq!(err.status_code(), 409, "{err:?}");
        assert_eq!(err.error_code(), "roots_unresolved");
    }
}
