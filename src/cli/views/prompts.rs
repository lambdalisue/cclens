//! Prompts view: how the user steers the session, and which repeated
//! prompts are worth promoting to a skill file. Landed here under the
//! view-landing rule (`docs/specs/architecture.md`): views live as one file
//! under `src/cli/views/`, never as growth in the `src/cli/mod.rs` shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::adapter::transcript::prompt_text_at;
use crate::cli::report::Style;
use crate::core::period::TimeRange;
use crate::core::prompt::{SkillCandidate, cluster_candidates};
use crate::store::Store;

use super::super::{Align, Format, TableSpec, ViewCtx, WindowMeta, note, render_view, window_meta};

/// One behavioral prompt category share in [`PromptsPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PromptBehaviorPayload {
    pub behavior: String,
    pub count: i64,
    pub share_pct: i64,
}

/// One repeated prompt template candidate in [`PromptsPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PromptCandidatePayload {
    pub template: String,
    pub count: usize,
    pub example: String,
    pub sources: Vec<String>,
    /// Full source count retained for CLI table formatting (`(+N more)`) while
    /// JSON `sources` stays capped at 10 entries.
    #[serde(skip)]
    total_sources: usize,
}

/// Typed payload for `saniwalens prompts --format json` and `/api/views/prompts`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PromptsPayload {
    pub total: i64,
    pub behaviors: Vec<PromptBehaviorPayload>,
    pub candidates: Vec<PromptCandidatePayload>,
    pub pruned_prompts: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assemble the window-filtered prompt behavior and skill-candidate payload from the store.
pub(crate) fn build_prompts_payload(store: &Store, window: TimeRange) -> Result<PromptsPayload> {
    let counts = store.prompt_behavior_counts(window)?;
    let total: i64 = counts.iter().map(|(_, n)| n).sum();
    // Skill candidates (PBI 12): repeated prompt shapes are skill material.
    // Texts are re-read from transcripts at report time — never stored — and
    // rotated or missing sources count as pruned, never as errors.
    let (raw_candidates, pruned_prompts) = skill_candidates(store, window)?;
    let behaviors = counts
        .into_iter()
        .map(|(behavior, count)| PromptBehaviorPayload {
            behavior,
            count,
            share_pct: if total > 0 {
                (count as f64 * 100.0 / total as f64).round() as i64
            } else {
                0
            },
        })
        .collect();
    let candidates = raw_candidates
        .into_iter()
        .map(|c| {
            let total_sources = c.sources.len();
            PromptCandidatePayload {
                template: c.template,
                count: c.count,
                example: c.example,
                sources: c.sources.into_iter().take(10).collect(),
                total_sources,
            }
        })
        .collect();
    Ok(PromptsPayload {
        total,
        behaviors,
        candidates,
        pruned_prompts,
        window: window_meta(window),
    })
}

/// Show the mix of how the user steers the session, and what it suggests. Heavy
/// steering points to room for more autonomy; frequent corrections point to
/// clearer upfront specs. The classes are lexical heuristics (`core::prompt`).
pub(crate) fn prompts(
    store: &Store,
    harness: &Harness,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let payload = build_prompts_payload(store, window)?;
    let total = payload.total;
    let pruned = payload.pruned_prompts;
    let json = serde_json::to_value(&payload)?;
    // The empty wording stays the view's data (session counts, the harness
    // harvest note) while the empty branch itself is the spine's: the
    // bespoke `if total == 0` block is gone, routed through `render_view`.
    let empty_msg = if total == 0 {
        Some(prompts_empty_message(store, window)?)
    } else {
        None
    };
    let preamble_text = format!(
        "How you steer {}, classified per prompt: instruct (substantive asks),\n\
         steer (\"go ahead\" / \"yes\"), correct (\"no, instead…\"), question. Lots of\n\
         steering = room for more autonomy; lots of correcting = unclear upfront specs.",
        harness.display_name()
    );
    let style = Style::stdout();
    let pct_for = |name: &str| {
        payload
            .behaviors
            .iter()
            .find(|b| b.behavior == name)
            .map_or(0, |b| b.share_pct)
    };

    let behaviors_table = TableSpec {
        headers: &["behavior", "count", "share"],
        aligns: &[Align::Left, Align::Right, Align::Right],
        rows: payload
            .behaviors
            .iter()
            .map(|b| {
                vec![
                    b.behavior.clone(),
                    b.count.to_string(),
                    format!("{}%", b.share_pct),
                ]
            })
            .collect(),
    };
    let steer = pct_for("steer");
    let correct = pct_for("correct");
    let candidates_table = TableSpec {
        headers: &["candidate", "times", "e.g.", "from"],
        aligns: &[Align::Left, Align::Right, Align::Left, Align::Left],
        rows: payload
            .candidates
            .iter()
            .map(|c| {
                let example = if c.example.chars().count() > 60 {
                    format!("{} …", c.example.chars().take(59).collect::<String>())
                } else {
                    c.example.clone()
                };
                let first_source = c.sources.first().map_or("", String::as_str);
                let from = if c.total_sources <= 1 {
                    first_source.to_string()
                } else {
                    format!("{first_source} (+{} more)", c.total_sources - 1)
                };
                vec![c.template.clone(), c.count.to_string(), example, from]
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        &preamble_text,
        |format| {
            behaviors_table.render(format);
            note(&format!(
                "{total} prompts (behavioral classes are lexical heuristics)"
            ));
            let mut flagged = false;
            if steer >= 25 {
                flagged = true;
                println!(
                    "  - {}",
                    style.warn(&format!(
                        "{steer}% steering (\"go ahead\" / \"yes\" / \"next\"): you approve in small \
                         steps — room for more autonomy (clearer upfront scope, /loop, longer leash)."
                    ))
                );
            }
            if correct >= 10 {
                flagged = true;
                println!(
                    "  - {}",
                    style.warn(&format!(
                        "{correct}% corrections (\"no\" / \"instead\" / \"戻して\"): rework after a \
                         wrong turn — tighter initial specs or rules could cut it."
                    ))
                );
            }
            if !flagged {
                println!(
                    "  - {}",
                    style.good(&format!(
                        "healthy mix: mostly substantive instructions, low correction ({correct}%) — \
                         good alignment, no obvious babysitting or rework problem."
                    ))
                );
            }
            if !candidates_table.rows.is_empty() {
                println!();
                println!("Candidate new skills — prompts worth promoting to a skill file:");
                candidates_table.render(format);
            }
            if pruned > 0 {
                note(&format!(
                    "{pruned} prompt(s) referenced rotated or missing transcripts — excluded from candidates, not silently dropped"
                ));
            }
        },
    )
}

/// The prompts empty message: what an empty prompt half means depends on the
/// store (sessions analyzed but no prompt signal = this harness harvests
/// none, so `analyze` would send the user in a circle) and on the window.
/// Data for the spine's empty slot — the wording is byte-pinned, only the
/// branch moves into [`render_view`].
fn prompts_empty_message(store: &crate::store::Store, window: TimeRange) -> Result<String> {
    // An analyzed store with sessions but no prompts means this harness
    // harvests no prompt signal (opencode v1 does not) — telling the user
    // to run `analyze` again would send them in a circle.
    let (sessions, _) = store.session_stats(window)?;
    Ok(if !window.is_all() {
        if sessions > 0 {
            format!(
                "no prompts in the evaluation window — the store holds {sessions} analyzed session(s) within it"
            )
        } else {
            "no prompts in the evaluation window".to_string()
        }
    } else if sessions > 0 {
        format!(
            "no prompts harvested for this harness — the store holds {sessions} analyzed session(s)"
        )
    } else {
        "no prompts found — run `saniwalens analyze` first".to_string()
    })
}

/// Skill-candidate extraction for the prompts view (PBI 12): group the
/// window's prompt texts by reusable shape, keep repeats, count the rest as
/// pruned. Texts resolve through the adapter one pointer at a time — never
/// stored — and rotated or missing sources count as pruned, never as errors.
/// The refs arrive ordered by transcript then line, so candidates keep the
/// same first-seen order as the grouped read this replaces (PBI C7).
pub(crate) fn skill_candidates(
    store: &Store,
    window: TimeRange,
) -> Result<(Vec<SkillCandidate>, i64)> {
    use std::path::Path;
    let refs = store.prompt_refs(window)?;
    let mut texts: Vec<(String, String)> = Vec::new();
    let mut pruned: i64 = 0;
    for (path, line) in &refs {
        match prompt_text_at(Path::new(path), *line) {
            Some(text) => texts.push((text, format!("{path}:{line}"))),
            None => pruned += 1,
        }
    }
    let candidates = cluster_candidates(
        texts
            .iter()
            .map(|(text, source)| (text.as_str(), source.as_str())),
    );
    Ok((candidates, pruned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::span::SessionStart;
    use crate::scratch::ScratchDir;
    use crate::store::{IngestBatch, SessionMeta};

    fn user_line(text: &str) -> String {
        format!(
            "{{\"type\":\"user\",\"timestamp\":\"2023-11-14T22:13:20.000Z\",\"message\":{{\"content\":{}}}}}",
            serde_json::to_string(text).unwrap()
        )
    }

    #[test]
    fn build_prompts_payload_empty_store_matches_json_contract() {
        let store = Store::in_memory().unwrap();
        let payload = build_prompts_payload(&store, TimeRange::ALL).unwrap();
        assert_eq!(
            payload,
            PromptsPayload {
                total: 0,
                behaviors: vec![],
                candidates: vec![],
                pruned_prompts: 0,
                window: None,
            }
        );
        assert_eq!(
            serde_json::to_value(&payload).unwrap(),
            serde_json::json!({
                "total": 0,
                "behaviors": [],
                "candidates": [],
                "pruned_prompts": 0,
            })
        );
    }

    #[test]
    fn build_prompts_payload_caps_sources_counts_pruned_and_respects_window() {
        let dir = ScratchDir::new("saniwalens-prompts-unit", "payload");
        let t1 = dir.join("s1.jsonl");
        let lines: Vec<String> = (0..12)
            .map(|i| user_line(&format!("fix the typo in file{i}.rs")))
            .collect();
        std::fs::write(&t1, lines.join("\n")).unwrap();

        let mut store = Store::in_memory().unwrap();
        let start_ms = 1_700_000_000_000_i64;
        let meta = SessionMeta {
            id: "s1".to_string(),
            project: "demo".to_string(),
            slug: "demo".to_string(),
            root: String::new(),
            source_path: t1.display().to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: start_ms,
                ctx: 9_000,
            }),
        };
        let mut prompts: Vec<(usize, i64, &str)> = (0..11)
            .map(|i| (i, start_ms + (i as i64) * 1_000, "instruct"))
            .collect();
        prompts.push((11, start_ms + 11_000, "steer"));
        store
            .ingest(IngestBatch::new(&meta, &[], &[]).prompts(&prompts))
            .unwrap();

        // Missing/rotated transcript ref counts as pruned.
        let gone = SessionMeta {
            id: "gone".to_string(),
            project: "demo".to_string(),
            slug: "demo".to_string(),
            root: String::new(),
            source_path: dir.join("missing.jsonl").display().to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: start_ms,
                ctx: 9_000,
            }),
        };
        store
            .ingest(IngestBatch::new(&gone, &[], &[]).prompts(&[
                (0, start_ms + 12_000, "correct"),
                (1, 1_800_000_000_000, "instruct"),
            ]))
            .unwrap();

        let window = TimeRange {
            start: Some(1_699_900_000),
            end: Some(1_700_100_000),
        };
        let payload = build_prompts_payload(&store, window).unwrap();
        assert_eq!(payload.total, 13);
        assert_eq!(payload.pruned_prompts, 1);
        assert!(payload.window.is_some());
        assert_eq!(payload.candidates.len(), 1);
        assert_eq!(payload.candidates[0].template, "fix the typo in <PATH>");
        assert_eq!(payload.candidates[0].count, 12);
        assert_eq!(
            payload.candidates[0].sources.len(),
            10,
            "JSON payload caps sources at 10"
        );
        assert_eq!(payload.candidates[0].total_sources, 12);
        let json = serde_json::to_value(&payload).unwrap();
        assert!(json["candidates"][0].get("total_sources").is_none());
        let instruct = payload
            .behaviors
            .iter()
            .find(|b| b.behavior == "instruct")
            .unwrap();
        assert_eq!(instruct.count, 11);
        assert_eq!(instruct.share_pct, 85);
    }
}
