//! Failures view: recurring tool failures by category, ranked, each with what it suggests fixing. Landed here under the view-landing rule
//! (`docs/specs/architecture.md`): new views live as one file under
//! `src/cli/views/` instead of growing the `src/cli/mod.rs` shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::cli::report::Style;
use crate::core::findings;
use crate::core::friction::ErrorCategory;
use crate::core::period::TimeRange;
use crate::core::scope::ScopeFilter;
use crate::store::Store;

use super::super::{
    Align, Format, TableSpec, ViewCtx, WindowMeta, empty_in_window, note, render_view, window_meta,
};

/// One recurring failure category row in [`FailuresPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct FailureRowPayload {
    pub project: Option<String>,
    pub category: String,
    pub count: i64,
    pub spread_projects: Option<usize>,
    pub suggestion: String,
}

/// Stored failure categories not recognized by [`ErrorCategory`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct UnknownLabelsPayload {
    pub count: usize,
    pub labels: Vec<String>,
}

/// Typed payload for `saniwalens failures --format json` and `/api/views/failures`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct FailuresPayload {
    pub total: i64,
    pub failures: Vec<FailureRowPayload>,
    pub unknown_labels: UnknownLabelsPayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assemble the scope- and window-filtered failures payload from the store.
pub(crate) fn build_failures_payload(
    store: &Store,
    harness: &Harness,
    filter: &ScopeFilter,
    window: TimeRange,
) -> Result<FailuresPayload> {
    let cells = store.error_counts_by_project(window)?;
    // The scope-blind totals feed only the `All` scope; other scopes route
    // the per-project cells, so no second query runs for them.
    let all: Vec<(String, i64)> = match filter {
        ScopeFilter::All => store.error_counts(window)?,
        _ => Vec::new(),
    };
    let counts = findings::friction_rows(&cells, &all, filter);
    let total: i64 = counts.iter().map(|row| row.count).sum();

    // Unknown stored labels (typos, schema drift) are still listed — nothing
    // is dropped — but their unknown-ness warns instead of silently joining
    // `Other`'s suggestion. Warn-once shape mirrors the waste view.
    let mut unknown_labels: Vec<String> = counts
        .iter()
        .filter(|row| !ErrorCategory::is_known_label(&row.category))
        .map(|row| row.category.clone())
        .collect();
    unknown_labels.sort();
    unknown_labels.dedup();

    let instruction_file = harness.instruction_file();
    let failures = counts
        .into_iter()
        .map(|row| FailureRowPayload {
            project: row.project,
            suggestion: ErrorCategory::from_label(&row.category).suggestion(instruction_file),
            category: row.category,
            count: row.count,
            spread_projects: row.spread,
        })
        .collect();

    Ok(FailuresPayload {
        total,
        failures,
        unknown_labels: UnknownLabelsPayload {
            count: unknown_labels.len(),
            labels: unknown_labels,
        },
        window: window_meta(window),
    })
}

/// Where the work stumbles: recurring tool failures by category, ranked, each
/// with what it suggests fixing. This is about the work, not the config —
/// recurring failures are fixable friction that wastes turns and tokens.
/// `--scope` routes by ownership (`core::scope`): `global` shows the failures
/// no project owns, `project` each project's majority-owned failures, and
/// `project:<slug>` everything that happened in that one project.
pub(crate) fn failures(
    store: &Store,
    harness: &Harness,
    filter: &ScopeFilter,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let payload = build_failures_payload(store, harness, filter, window)?;
    let total = payload.total;
    let unknown_labels = &payload.unknown_labels.labels;
    if !unknown_labels.is_empty() {
        eprintln!(
            "{}",
            Style::stderr().warn(&format!(
                "warning: {} stored categor{} unknown ({}); shown with the unclassified suggestion",
                unknown_labels.len(),
                if unknown_labels.len() == 1 {
                    "y is"
                } else {
                    "ies are"
                },
                unknown_labels.join(", ")
            ))
        );
    }

    let json = serde_json::to_value(&payload)?;
    let empty_msg = (total == 0).then(|| {
        empty_in_window(
            "no tool failures found for this scope — run `saniwalens analyze` first?",
            window,
        )
    });
    let preamble_text = match filter {
        ScopeFilter::All => {
            "Tool calls that kept failing the same way, grouped by kind of failure.\n\
             Every row wastes turns and tokens; the suggestion says what usually fixes it."
                .to_string()
        }
        ScopeFilter::Global => {
            format!(
                "Failures spread across several projects — no single project owns them, so\n\
                 they read as habits or global-config problems. Fix these in {}.",
                harness.global_config_ref()
            )
        }
        ScopeFilter::Project(None) => {
            format!(
                "Failures each project owns (it holds the majority of that kind). Fix each\n\
                 in that project's own {}, not globally.",
                harness.project_config_ref()
            )
        }
        ScopeFilter::Project(Some(_)) => {
            format!(
                "Every recurring failure inside this one project, most frequent first.\n\
                 Fix them in this project's own {}.",
                harness.project_config_ref()
            )
        }
    };
    let with_project = matches!(filter, ScopeFilter::Project(None));
    let table = TableSpec {
        headers: if with_project {
            &["project", "error", "count", "suggestion"]
        } else {
            &["error", "count", "suggestion"]
        },
        aligns: if with_project {
            &[Align::Left, Align::Left, Align::Right, Align::Left]
        } else {
            &[Align::Left, Align::Right, Align::Left]
        },
        rows: payload
            .failures
            .iter()
            .map(|row| {
                let mut cells = Vec::new();
                if with_project {
                    cells.push(row.project.clone().unwrap_or_default());
                }
                let error = match row.spread_projects {
                    Some(spread) => format!("{} (across {spread} projects)", row.category),
                    None => row.category.clone(),
                };
                cells.extend([error, row.count.to_string(), row.suggestion.clone()]);
                cells
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        &preamble_text,
        |format| {
            table.render(format);
            note(&format!(
                "{total} tool failures (denials from the transcript's own marker where present; \
                 everything else is a lexical heuristic)"
            ));
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::span::SessionStart;
    use crate::store::{IngestBatch, SessionMeta};

    fn session(id: &str, project: &str, start_ms: i64) -> SessionMeta {
        SessionMeta {
            id: id.to_string(),
            project: project.to_string(),
            slug: project.to_string(),
            root: String::new(),
            source_path: format!("/tmp/{id}.jsonl"),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: start_ms,
                ctx: 9_000,
            }),
        }
    }

    #[test]
    fn build_failures_payload_empty_store_matches_json_contract() {
        let store = Store::in_memory().unwrap();
        let payload =
            build_failures_payload(&store, &Harness::Claude, &ScopeFilter::All, TimeRange::ALL)
                .unwrap();
        assert_eq!(
            payload,
            FailuresPayload {
                total: 0,
                failures: vec![],
                unknown_labels: UnknownLabelsPayload {
                    count: 0,
                    labels: vec![],
                },
                window: None,
            }
        );
        assert_eq!(
            serde_json::to_value(&payload).unwrap(),
            serde_json::json!({
                "total": 0,
                "failures": [],
                "unknown_labels": {
                    "count": 0,
                    "labels": [],
                },
            })
        );
    }

    #[test]
    fn build_failures_payload_respects_scopes_unknown_labels_and_window() {
        let mut store = Store::in_memory().unwrap();
        store
            .ingest(
                IngestBatch::new(&session("s1", "alpha", 100_000_000), &[], &[]).tool_errors(&[
                    (100_001_000, "timeout", "timed out", "Bash", "sleep"),
                    (
                        100_002_000,
                        "edit-precondition",
                        "not found",
                        "Edit",
                        "a.rs",
                    ),
                    (
                        100_003_000,
                        "edit-precondition",
                        "not found",
                        "Edit",
                        "b.rs",
                    ),
                ]),
            )
            .unwrap();
        store
            .ingest(
                IngestBatch::new(&session("s2", "beta", 100_000_000), &[], &[]).tool_errors(&[
                    (100_004_000, "timeout", "timed out", "Bash", "sleep"),
                    (100_005_000, "weird-typo", "mystery", "Edit", "c.rs"),
                    (100_006_000, "weird-typo", "mystery", "Edit", "d.rs"),
                    (200_000_000, "command-not-found", "late", "Bash", "foo"),
                ]),
            )
            .unwrap();

        let window = TimeRange {
            start: Some(90_000),
            end: Some(110_000),
        };
        let all =
            build_failures_payload(&store, &Harness::Claude, &ScopeFilter::All, window).unwrap();
        assert_eq!(all.total, 6);
        assert!(all.window.is_some());
        assert_eq!(
            all.unknown_labels,
            UnknownLabelsPayload {
                count: 1,
                labels: vec!["weird-typo".to_string()],
            }
        );
        assert!(
            all.failures
                .iter()
                .all(|row| row.project.is_none() && row.spread_projects.is_none())
        );

        let global =
            build_failures_payload(&store, &Harness::Claude, &ScopeFilter::Global, window).unwrap();
        let timeout = global
            .failures
            .iter()
            .find(|r| r.category == "timeout")
            .unwrap();
        assert_eq!(timeout.project, None);
        assert_eq!(timeout.spread_projects, Some(2));
        assert_eq!(timeout.count, 2);

        let project_alpha = build_failures_payload(
            &store,
            &Harness::Claude,
            &ScopeFilter::Project(Some("alpha".to_string())),
            window,
        )
        .unwrap();
        assert_eq!(project_alpha.total, 3);
        assert!(
            project_alpha
                .failures
                .iter()
                .all(|row| row.project.as_deref() == Some("alpha") && row.spread_projects.is_none())
        );

        let project_all = build_failures_payload(
            &store,
            &Harness::Opencode,
            &ScopeFilter::Project(None),
            window,
        )
        .unwrap();
        assert!(project_all.failures.iter().any(|r| {
            r.project.as_deref() == Some("beta") && r.category == "weird-typo" && r.count == 2
        }));
    }
}
