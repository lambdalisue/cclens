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
