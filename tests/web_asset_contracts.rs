//! Contract tests over the embedded web assets' JavaScript source.
//!
//! The dashboard ships as zero-build ES modules, so its cross-cutting
//! invariants are pinned the way the `src/web/assets.rs` unit tests pin
//! theirs: marker and ordering checks over the bytes the asset route serves.
//! Everything asserted here is read from the repository's own asset text —
//! no session data, no filesystem state, fully synthetic by construction.

use std::time::Instant;

use saniwalens::adapter::harness::Harness;
use saniwalens::core::optimize::AdvisorLanguage;
use saniwalens::session_env::{EnvRoots, LanguageSource};
use saniwalens::web::assets::serve_static;
use saniwalens::web::{WebStateConfig, default_analyze_hook};

/// Serve an embedded asset and return its body as text.
fn asset(path: &str) -> String {
    let state = WebStateConfig {
        env_roots: EnvRoots {
            state_home: None,
            config_home: None,
        },
        home: None,
        default_harness: Harness::Claude,
        config_db: None,
        explicit_db: None,
        frozen: false,
        initial_language: AdvisorLanguage::En,
        language_source: LanguageSource::Default,
        dev_assets_dir: None,
        analyze: default_analyze_hook(),
        now: Instant::now,
        timeouts: Default::default(),
    }
    .into_state(4567)
    .expect("web state materializes");
    let response = serve_static(&state, path).expect("asset serves");
    String::from_utf8(response.body).expect("asset is utf-8")
}

/// Slice `src` from the first occurrence of `start` up to the first
/// occurrence of `end` after it (the region between two source markers).
fn between<'a>(src: &'a str, start: &str, end: &str) -> &'a str {
    let from = src
        .find(start)
        .unwrap_or_else(|| panic!("missing start marker {start:?}"));
    let after = &src[from + start.len()..];
    let to = after
        .find(end)
        .unwrap_or_else(|| panic!("missing end marker {end:?} after {start:?}"));
    &after[..to]
}

// ---- PBI 2026-11-30-19: the screen renders only current-state responses ----

/// Every async response path must verify its request generation (or plan
/// jobId) through the one shared pure helper before writing state: a late
/// response under a superseded condition must never repaint the screen.
#[test]
fn every_async_response_path_verifies_its_generation_before_writing_state() {
    let src = asset("/assets/app.js");

    // The convention lives in exactly one pure helper pair, exported so a
    // future JS test runner can exercise it directly.
    assert_eq!(
        src.matches("export function isStaleGeneration").count(),
        1,
        "the generation rule must be defined exactly once"
    );
    assert_eq!(
        src.matches("export function isCurrentPlanJob").count(),
        1,
        "the jobId rule must be defined exactly once"
    );

    // View loads route through the same helper instead of a local comparison.
    assert!(
        !src.contains("seq !== requestSeq"),
        "view loads must use the shared generation helper"
    );

    // SQL: the staleness check sits between the request and the result write,
    // so a response that lands after a condition change is dropped.
    let sql = between(
        src.as_str(),
        "async function runSql",
        "function handleError",
    );
    let sql_await = sql.find("await runSqlQuery").expect("sql request");
    let sql_guard = sql
        .find("isStaleGeneration(gen, requestSeq)")
        .expect("sql generation guard");
    let sql_write = sql.find("sql.result = result").expect("sql result write");
    assert!(
        sql_await < sql_guard && sql_guard < sql_write,
        "sql guard must sit between the request and the result write"
    );

    // Plan stream: the success path is jobId-guarded, symmetric with the
    // failure path, so an old plan's completion cannot overwrite a new run.
    let finish = between(
        src.as_str(),
        "async function finishPlanStream",
        "function inferBrowserLanguage",
    );
    let finish_await = finish.find("await fetchPlanResult").expect("plan request");
    let finish_guard = finish
        .find("isCurrentPlanJob(opt.plan, jobId)")
        .expect("plan jobId guard");
    let finish_write = finish
        .find("opt.result = result")
        .expect("plan result write");
    assert!(
        finish_await < finish_guard && finish_guard < finish_write,
        "plan success path must verify jobId before writing the result"
    );

    // The manual result fetch is guarded by the same helper.
    let manual = between(
        src.as_str(),
        "async onOptimizeFetchResult()",
        "onOptimizeSelectAll()",
    );
    assert!(
        manual.contains("isCurrentPlanJob(opt.plan, jobId)"),
        "the manual result fetch must verify the plan jobId"
    );

    // Briefing: a re-request while one is in flight is queued and supersedes
    // the in-flight response instead of being silently discarded, and the
    // landing response is generation-checked.
    assert!(
        src.contains("opt.briefingPending = true"),
        "a queued briefing re-request must be recorded, never dropped"
    );
    assert!(
        src.contains("isStaleGeneration(gen, briefingSeq)"),
        "briefing responses must verify the generation they were issued under"
    );

    // A changed optimize target invalidates the previous plan's outcome, so
    // old diffs can never be applied against new conditions.
    assert_eq!(
        src.matches("function invalidatePlanOutcome()").count(),
        1,
        "the invalidation must be defined exactly once"
    );
    let calls = src.matches("invalidatePlanOutcome()").count();
    assert!(
        calls >= 4,
        "draft change and directive add/remove must invalidate the plan outcome (found {calls} references incl. definition)"
    );
    let draft = between(
        src.as_str(),
        "onOptimizeDraftChange(field, value)",
        "onOptimizeAddDirective()",
    );
    assert!(
        draft.contains("invalidatePlanOutcome()"),
        "a draft change must invalidate the plan outcome"
    );
}

// ---- PBI 2026-11-30-20: the cleanup confirmation matches the real delete ----

/// The confirm banner counts what the preview counted, so a keep change must
/// retire the shown preview and its armed confirmation, and the apply must
/// verify the previewed condition before deleting.
#[test]
fn cleanup_keep_change_retires_the_stale_preview_and_apply_verifies_the_previewed_keep() {
    let src = asset("/assets/app.js");

    // keep input: a changed condition drops the stale preview, shows guidance
    // pointing at the new condition, redraws, and returns focus to the input.
    let input = between(
        src.as_str(),
        "onCleanupKeepInput(value)",
        "async onCleanupPreview()",
    );
    assert!(
        input.contains("preview = null"),
        "a keep change must drop the stale preview"
    );
    assert!(
        input.contains("cleanup.stale_preview"),
        "guidance must point at the new condition (literal i18n key)"
    );
    assert!(
        input.contains("rerender()"),
        "the invalidated panel must be redrawn"
    );
    assert!(
        input.contains("focus()"),
        "focus must return to the keep input after the redraw"
    );
    assert!(
        !input.contains("previewing"),
        "the keep input must not gate on unrelated in-flight state"
    );

    // apply: the parsed keep must equal the preview's own keep before the
    // destructive POST goes out, so the banner count always equals the
    // deleted count.
    let apply = between(
        src.as_str(),
        "async onCleanupApply()",
        "onSettingsDraftChange",
    );
    assert!(
        apply.contains("keep !== state.cleanup.preview.keep")
            || apply.contains("keep === state.cleanup.preview.keep"),
        "apply must verify the armed preview's keep"
    );

    // The guidance key exists in both dictionaries.
    let i18n = asset("/assets/i18n.js");
    assert_eq!(
        i18n.matches("\"cleanup.stale_preview\":").count(),
        2,
        "en and ja must both define the stale-preview guidance"
    );
}

// ---- PBI 2026-11-30-21: the exported snapshot is shareable as-is ----

/// Project strings on the export path are transcript-derived paths or
/// path-derived slugs; the snapshot may not carry a user name or a home
/// hierarchy, and the dead `secrets` parameter must not linger as a false
/// safety hook.
#[test]
fn snapshot_export_scrubs_project_paths_and_drops_the_dead_secrets_argument() {
    let src = asset("/assets/export.js");

    // One pure scrubber owns the share-safe rule, with its rules enumerated
    // as constants.
    assert_eq!(
        src.matches("export function shareableProjectName").count(),
        1,
        "the share-safe rule must be defined exactly once"
    );
    for constant in ["SHARE_PATH", "SHARE_HOME_SLUG", "SHARE_ROOT_SLUG"] {
        assert!(
            src.contains(constant),
            "the share-safe rules must be enumerated as constants ({constant})"
        );
    }

    // It runs at every project emit point: waste wedges, failure categories,
    // stuck episodes, and the sessions table.
    for marker in [
        "shareableProjectName(w.project)",
        "shareableProjectName(f.project)",
        "shareableProjectName(e.project)",
        "shareableProjectName(s.slug || s.project)",
    ] {
        assert!(
            src.contains(marker),
            "project emit point must scrub: {marker}"
        );
    }

    // The dead `secrets` parameter is gone: the only caller never passed it,
    // and a safety hook nothing pulls is a trap for the next maintainer.
    assert!(
        !src.contains("secrets"),
        "export.js must not carry the dead secrets parameter"
    );

    // Redaction order is unchanged: redact before HTML escape.
    assert!(
        src.contains("escapeHtml(redact(v))"),
        "esc must still run redact before escaping"
    );
}

// ---- PBI 2026-11-30-10: a pasted CLI command is safe in the shell ----

/// The clipboard is the one route a rendered command takes into the user's
/// shell, so every scope value the UI interpolates must survive a paste. The
/// quoting rule mirrors the server's `shell_quote` and lives in exactly one
/// helper.
#[test]
fn cli_scope_arguments_are_shell_quoted_by_one_shared_rule() {
    let src = asset("/assets/views.js");

    // The quoting rule is defined exactly once and exported for direct
    // exercise, like the generation helpers.
    assert_eq!(
        src.matches("export function shellQuoteArg").count(),
        1,
        "the shell-quoting rule must be defined exactly once"
    );
    assert!(
        src.contains("const SHELL_SAFE"),
        "the safe character class must be a named constant"
    );

    // Every project-scoped interpolation goes through the helper: the two
    // health story cards and the explain panel.
    assert!(
        src.matches("shellQuoteArg(`project:").count() >= 3,
        "every project-scoped command builder must quote the scope value"
    );
    assert!(
        !src.contains("--scope project:${"),
        "no unquoted scope interpolation may remain"
    );

    // The explain panel routes through the same helper.
    let explain = between(
        src.as_str(),
        "function renderExplainPanel",
        "function makeMetricCell",
    );
    assert!(
        explain.contains("shellQuoteArg(`project:"),
        "the explain panel must quote its scope value"
    );
}

// ---- PBI 2026-11-30-24: the live log summarizes, the failure carries stats ----

/// The plan run's progress tail compresses consecutive identical labels
/// through one pure helper (the newest few stay raw), and an `empty_plan`
/// failure carries its per-kind event statistics to the screen — counts
/// only, never paths.
#[test]
fn the_progress_log_compresses_runs_and_the_failure_carries_stats() {
    let opt = asset("/assets/optimize.js");
    let app = asset("/assets/app.js");

    // One pure compression helper and one formatter, exported like the
    // generation helpers so a future JS test runner can exercise them.
    assert_eq!(
        opt.matches("export function pushProgressLine").count(),
        1,
        "the run-length rule must be defined exactly once"
    );
    assert_eq!(
        opt.matches("export function formatProgressLine").count(),
        1,
        "the entry format must be defined exactly once"
    );
    assert!(
        opt.contains("PROGRESS_LOG_RAW_TAIL"),
        "the raw tail must be a named constant, not a bare literal"
    );

    // app.js pushes through the helper: the raw ring buffer is gone, so no
    // path may bypass the compression.
    assert!(
        !app.contains(".liveLog.push("),
        "the raw live-log push must be gone"
    );
    assert!(
        app.contains("pushProgressLine("),
        "the live log must flow through the compression helper"
    );

    // The error stream forwards the stats payload and the plan state keeps
    // it beside the message.
    assert!(
        opt.contains("frame.data && frame.data.stats"),
        "the SSE error frame must forward its stats payload"
    );
    assert!(
        app.contains("opt.plan.stats = err && err.stats"),
        "the plan state must keep the failure's stats"
    );

    // Rendering: each live-log entry goes through the formatter (advisor
    // output still lands in `textContent`), and the stats line renders only
    // when the failure carried one.
    let plan_view = between(
        opt.as_str(),
        "const tail = el(\"ul\", \"mono plan-live-log\")",
        "if (plan && plan.status === \"error\")",
    );
    assert!(
        plan_view.contains("formatProgressLine(entry)"),
        "the live log must render through the entry formatter"
    );
    let err_view = between(
        opt.as_str(),
        "if (plan && plan.status === \"error\")",
        "if (opt.resultError)",
    );
    assert!(
        err_view.contains("plan.stats && typeof plan.stats.events === \"number\""),
        "the stats line must branch on the payload's presence"
    );
    assert!(
        err_view.contains("optimize.plan_stats"),
        "the stats line must use the dictionary key in both languages"
    );
}

// ---- the directive editor must survive its own keystrokes ----

/// Typing an order into the directives editor used to repaint the whole
/// dashboard on every keystroke: the field was destroyed under the user's
/// cursor, focus fell out of the editor, and only the first character ever
/// landed. Typing must stay in state alone; only a changed optimize target
/// repaints.
#[test]
fn directive_typing_does_not_rebuild_the_dashboard() {
    let app = asset("/assets/app.js");
    let draft = between(
        app.as_str(),
        "onOptimizeDraftChange(field, value)",
        "onOptimizeAddDirective()",
    );
    let repaint = draft
        .find("rerender()")
        .expect("a changed optimize target must repaint");
    assert!(
        draft[..repaint].contains("field === \"directiveInput\""),
        "typing an order must be excluded from the repaint path (the field would be destroyed mid-keystroke)"
    );

    // The add button's enabled state follows the typed text without a
    // repaint, in the editor itself.
    let opt = asset("/assets/optimize.js");
    let editor = between(
        opt.as_str(),
        "function renderDirectivesEditor",
        "function renderBriefingCard",
    );
    assert!(
        editor.contains("syncAddEnabled"),
        "the add button must follow the field in place, without a repaint"
    );

    // The briefing settle that an add queues must not strand the user
    // without the editor.
    assert!(
        app.contains("directiveEditorRefocus"),
        "the briefing settle after an add must return focus to the directive editor"
    );
}

// ---- the directive editor must not swallow IME confirm Enter ----

/// A Japanese IME spends Enter to confirm the kana-to-kanji conversion.
/// That Enter belongs to the composition and must add nothing: browsers
/// mark the commit keydown inconsistently (isComposing / keyCode 229, or
/// the composition already reported as ended), so the guard must stack all
/// three and clear the tracked flag one frame late.
#[test]
fn the_directive_editor_ignores_the_ime_confirm_enter() {
    let opt = asset("/assets/optimize.js");
    let editor = between(
        opt.as_str(),
        "function renderDirectivesEditor",
        "function renderBriefingCard",
    );
    assert!(
        editor.contains("compositionstart") && editor.contains("compositionend"),
        "the editor must track the composition session"
    );
    assert!(
        editor.contains("ev.isComposing || ev.keyCode === 229 || composing"),
        "the commit Enter must be excluded by every marker browsers use (isComposing, 229, tracked flag)"
    );
    assert!(
        editor.contains("requestAnimationFrame"),
        "the tracked flag must clear one frame late (the commit keydown can land after compositionend)"
    );
}

// ---- the progress digest: structured frames, localized copy, no tail noise ----

/// Job `progress` frames are structured (stage, counts, heartbeat): the
/// browser renders them through one formatter with localized copy, the
/// analyze band shows the digest and the finished run's counts, and a
/// heartbeat never extends the plan's tool tail.
#[test]
fn the_progress_digest_renders_through_one_formatter_and_skips_heartbeats_in_the_tail() {
    let opt = asset("/assets/optimize.js");
    let app = asset("/assets/app.js");
    let workflow = asset("/assets/workflow.js");

    assert_eq!(
        opt.matches("export function formatProgressDigest").count(),
        1,
        "the digest line must be defined exactly once"
    );
    assert!(
        opt.contains("progress.stage_${digest.stage}"),
        "stage copy must come from the i18n catalog keyed by the wire stage"
    );
    assert!(
        workflow.contains("formatProgressDigest(") && workflow.contains("\"workflow-progress"),
        "the analyze band must render the digest line"
    );
    assert!(
        workflow.contains("\"workflow.summary\""),
        "the finished run must show its counts summary"
    );
    let consumer = between(
        app.as_str(),
        "onEvent: (frame) => {",
        "if (planStreamController === controller)",
    );
    assert!(
        consumer.contains("!data.heartbeat") && consumer.contains("data.details"),
        "only a non-heartbeat frame's batched tool markers may extend the live tail"
    );
}

// ---- PBI 2026-12-01-02: terminal-free recovery keeps the auth boundary ----

/// The session token may persist only in the tab's sessionStorage — never
/// in localStorage (shared across tabs, outlives the tab) or a cookie
/// (sent automatically, which would reopen CSRF) — and only api.js touches
/// it.
#[test]
fn the_session_token_persists_in_session_storage_only() {
    for path in [
        "/assets/api.js",
        "/assets/app.js",
        "/assets/views.js",
        "/assets/views_extra.js",
        "/assets/workflow.js",
        "/assets/optimize.js",
        "/assets/export.js",
        "/assets/boot.js",
    ] {
        let src = asset(path);
        assert!(
            !src.contains("localStorage."),
            "{path} must not use localStorage"
        );
        assert!(
            !src.contains("document.cookie"),
            "{path} must not use cookies"
        );
        if path != "/assets/api.js" {
            assert!(
                !src.contains("sessionStorage."),
                "{path}: only api.js may hold the session token"
            );
        }
    }
    let api = asset("/assets/api.js");
    assert_eq!(
        api.matches("sessionStorage.setItem(").count(),
        1,
        "exactly one write path stores the token"
    );
    let set = between(&api, "function setSessionToken(token) {", "\n}");
    assert!(
        set.contains("sessionStorage.setItem(SESSION_KEY, token)"),
        "{set}"
    );
    // A 401 drops the stored token too, so a dead token is never replayed.
    let clear = between(&api, "export function clearSessionToken() {", "\n}");
    assert!(
        clear.contains("sessionStorage.removeItem(SESSION_KEY)"),
        "{clear}"
    );
}

/// A refused launch code falls back to the tab's stored session before the
/// auth gate, and a refused stored session lands on the reconnect screen.
#[test]
fn boot_resumes_the_stored_session_and_401_opens_the_reconnect_screen() {
    let app = asset("/assets/app.js");
    let boot = between(&app, "async function boot() {", "\nboot();");
    assert!(boot.contains("refused && restoreStoredSession()"), "{boot}");
    assert!(
        boot.contains("} else if (restoreStoredSession()) {"),
        "{boot}"
    );
    let handle = between(&app, "function handleError(err) {", "\n}");
    assert!(
        handle.contains("state.reconnect = { reason: \"refused\" }"),
        "{handle}"
    );
}
