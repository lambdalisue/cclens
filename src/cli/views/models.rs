//! Model breakdown view: which models the tokens went to, split the way the
//! costs actually divide — main-thread usage events vs subagent runs. Landed
//! here under the view-landing rule (`docs/specs/architecture.md`): a new
//! view is one file under `src/cli/views/`, never growth in the shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::core::period::TimeRange;
use crate::core::usage::bundle_models;
use crate::store::Store;

use super::super::{
    Align, Format, TableSpec, ViewCtx, WindowMeta, empty_in_window, render_view, window_meta,
};

/// One main-thread model cost row in [`ModelsPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ModelMainRowPayload {
    pub model: String,
    pub events: i64,
    pub out_tokens: u64,
}

/// One subagent model cost row in [`ModelsPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ModelSubagentRowPayload {
    pub model: String,
    pub runs: i64,
    pub out_tokens: u64,
}

/// Typed payload for `saniwalens models --format json` and `/api/views/models`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ModelsPayload {
    pub main: Vec<ModelMainRowPayload>,
    pub subagents: Vec<ModelSubagentRowPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assemble the window-filtered per-model cost split payload from the store.
pub(crate) fn build_models_payload(store: &Store, window: TimeRange) -> Result<ModelsPayload> {
    let main = bundle_models(store.model_usage_events(window)?)
        .into_iter()
        .map(|row| ModelMainRowPayload {
            model: row.model,
            events: row.count,
            out_tokens: row.out_tokens,
        })
        .collect();
    let subagents = bundle_models(store.model_usage_subagents(window)?)
        .into_iter()
        .map(|row| ModelSubagentRowPayload {
            model: row.model,
            runs: row.count,
            out_tokens: row.out_tokens,
        })
        .collect();
    Ok(ModelsPayload {
        main,
        subagents,
        window: window_meta(window),
    })
}

/// Per-model cost split for one window: main-thread rows (model-attributed
/// usage events) and subagent rows (runs grouped by their own model).
/// `tool_error` rows are excluded upstream — their `model` column carries the
/// originating tool, not a model — and missing models bundle as `unknown`
/// (a dropped row would read as a smaller total).
pub(crate) fn models(
    store: &Store,
    _harness: &Harness,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let payload = build_models_payload(store, window)?;
    let json = serde_json::to_value(&payload)?;
    let empty_msg = (payload.main.is_empty() && payload.subagents.is_empty()).then(|| {
        empty_in_window(
            "no model usage found — run `saniwalens analyze` first",
            window,
        )
    });
    let total_main: u64 = payload.main.iter().map(|row| row.out_tokens).sum();
    let total_sub: u64 = payload.subagents.iter().map(|row| row.out_tokens).sum();
    let mut combined: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
    for (model, tokens) in payload
        .main
        .iter()
        .map(|row| (row.model.as_str(), row.out_tokens))
        .chain(
            payload
                .subagents
                .iter()
                .map(|row| (row.model.as_str(), row.out_tokens)),
        )
    {
        *combined.entry(model).or_default() += tokens;
    }
    let (top_model, top_tokens) = combined
        .iter()
        .max_by_key(|(_, tokens)| *tokens)
        .map(|(model, tokens)| (*model, *tokens))
        .unwrap_or(("", 0));
    let summary = format!(
        "tokens: main-thread {total_main}, subagents {total_sub} — by model, costliest first"
    );
    let concentration = concentration_note(total_main + total_sub, top_model, top_tokens);
    let main_table = TableSpec {
        headers: &["model", "events", "out tokens"],
        aligns: &[Align::Left, Align::Right, Align::Right],
        rows: payload
            .main
            .iter()
            .map(|row| {
                vec![
                    row.model.clone(),
                    row.events.to_string(),
                    row.out_tokens.to_string(),
                ]
            })
            .collect(),
    };
    let subs_table = TableSpec {
        headers: &["model", "runs", "out tokens"],
        aligns: &[Align::Left, Align::Right, Align::Right],
        rows: payload
            .subagents
            .iter()
            .map(|row| {
                vec![
                    row.model.clone(),
                    row.runs.to_string(),
                    row.out_tokens.to_string(),
                ]
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        "Where the tokens went, by model: main-thread usage first, then the\n\
         subagent runs grouped by their own model. An `unknown` row is usage\n\
         with no recorded model — bundled, never dropped.",
        |format| {
            println!("{summary}");
            if let Some(note) = concentration {
                println!("{note}");
            }
            println!();
            if !main_table.rows.is_empty() {
                main_table.render(format);
                println!();
            }
            if subs_table.rows.is_empty() {
                return;
            }
            subs_table.render(format);
        },
    )
}

/// Warn when the model mix is concentrated enough to act on: one model holds
/// at least four fifths of the combined output tokens. The note names the
/// model and its share, not the decision — the reader decides whether to
/// shift work.
pub(crate) fn concentration_note(total: u64, top_model: &str, top_tokens: u64) -> Option<String> {
    if total > 0 && top_tokens.saturating_mul(5) >= total.saturating_mul(4) {
        Some(format!(
            "note: {top_model} holds {}% of this window's output tokens",
            top_tokens * 100 / total
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::span::{SessionStart, Source, Span};
    use crate::core::subagent::SubagentRun;
    use crate::store::{IngestBatch, SessionMeta};

    fn session(id: &str, start_ms: i64) -> SessionMeta {
        SessionMeta {
            id: id.to_string(),
            project: "demo".to_string(),
            slug: "demo".to_string(),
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
    fn concentration_fires_at_four_fifths() {
        assert_eq!(
            concentration_note(100, "opus", 80),
            Some("note: opus holds 80% of this window's output tokens".to_string())
        );
        assert_eq!(concentration_note(100, "opus", 79), None);
        assert_eq!(concentration_note(0, "opus", 0), None);
    }

    #[test]
    fn build_models_payload_empty_and_populated_match_json_contract() {
        let mut store = Store::in_memory().unwrap();
        let empty = build_models_payload(&store, TimeRange::ALL).unwrap();
        assert_eq!(
            empty,
            ModelsPayload {
                main: vec![],
                subagents: vec![],
                window: None,
            }
        );
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            serde_json::json!({ "main": [], "subagents": [] })
        );

        let start_ms = 1_700_000_000_000_i64;
        let span = |model: Option<&str>, out_tokens: u64, epoch_ms: i64| Span {
            skill: "commit".to_string(),
            source: Source::Slash,
            started_epoch_ms: epoch_ms,
            duration_sec: 1.0,
            out_tokens,
            ctx_growth: 0,
            ctx_start: 0,
            ctx_peak: 0,
            model: model.map(str::to_string),
            is_trailing: false,
            spawns: vec![],
            sub_tokens: 0,
            sub_agent_count: 0,
            sub_tokens_estimated: false,
        };
        store
            .ingest(
                IngestBatch::new(
                    &session("s1", start_ms),
                    &[
                        span(Some("opus"), 100, start_ms + 1_000),
                        span(None, 20, start_ms + 2_000),
                        span(Some("sonnet"), 500, 1_800_000_000_000),
                    ],
                    &[],
                )
                .subagent_runs(&[
                    SubagentRun {
                        agent: Some("Explore".to_string()),
                        agent_id: "e1".to_string(),
                        run_path: "/tmp/e1.jsonl".to_string(),
                        tool_use_id: None,
                        parent_agent_id: None,
                        spawn_depth: 1,
                        model: Some("sonnet".to_string()),
                        prompt_id: None,
                        out_tokens: 80,
                        started_epoch_ms: start_ms + 1_000,
                        root_tool_use_id: None,
                    },
                    SubagentRun {
                        agent: Some("Bash".to_string()),
                        agent_id: "b1".to_string(),
                        run_path: "/tmp/b1.jsonl".to_string(),
                        tool_use_id: None,
                        parent_agent_id: None,
                        spawn_depth: 1,
                        model: None,
                        prompt_id: None,
                        out_tokens: 10,
                        started_epoch_ms: start_ms + 2_000,
                        root_tool_use_id: None,
                    },
                ])
                .tool_errors(&[(
                    start_ms + 3_000,
                    "timeout",
                    "timed out",
                    "Bash",
                    "sleep",
                )]),
            )
            .unwrap();

        let window = TimeRange {
            start: Some(1_699_900_000),
            end: Some(1_700_100_000),
        };
        let payload = build_models_payload(&store, window).unwrap();
        assert!(payload.window.is_some());
        assert_eq!(
            payload.main,
            vec![
                ModelMainRowPayload {
                    model: "opus".to_string(),
                    events: 1,
                    out_tokens: 100,
                },
                ModelMainRowPayload {
                    model: "unknown".to_string(),
                    events: 1,
                    out_tokens: 20,
                },
            ]
        );
        assert_eq!(
            payload.subagents,
            vec![
                ModelSubagentRowPayload {
                    model: "sonnet".to_string(),
                    runs: 1,
                    out_tokens: 80,
                },
                ModelSubagentRowPayload {
                    model: "unknown".to_string(),
                    runs: 1,
                    out_tokens: 10,
                },
            ]
        );
    }
}
