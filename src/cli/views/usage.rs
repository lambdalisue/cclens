//! Usage view: how often each skill ran and what it cost, per skill or over time with --by. Landed here under the view-landing rule
//! (`docs/specs/architecture.md`): new views live as one file under
//! `src/cli/views/` instead of growing the `src/cli/mod.rs` shell.

use anyhow::{Context, Result};

use crate::adapter::harness::Harness;
use crate::core::bucket::{Bucket, JST_OFFSET_SECS, bucket_label};
use crate::core::optimize::AgentCost;
use crate::core::period::TimeRange;
use crate::core::subagent::SplitCoverage;
use crate::core::trend::SkillUsage;
use crate::store::Store;

use super::super::{
    Align, Format, TableSpec, ViewCtx, WindowMeta, empty_in_window, render_view,
    warn_missing_agent_split, window_meta,
};

/// Main-thread skill output vs subagent output totals in [`UsagePayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct UsageTokensPayload {
    pub main_out: i64,
    pub sub_tokens: i64,
    pub sub_agents: i64,
}

/// Typed payload for `saniwalens usage --format json` and `/api/views/usage`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct UsagePayload {
    pub tokens: UsageTokensPayload,
    pub agent_split: SplitCoverage,
    pub agents: Vec<AgentCost>,
    pub skills: Vec<SkillUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// One time-bucketed skill rollup row in [`UsageByTimePayload`].
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct UsageBucketRowPayload {
    pub bucket: String,
    pub count: i64,
    pub out_tokens: i64,
    pub ctx_growth: i64,
    pub duration_sec: f64,
}

/// Typed payload for `saniwalens usage --by <bucket> --format json` and time-bucketed `/api/views/usage`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct UsageByTimePayload {
    pub buckets: Vec<UsageBucketRowPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assemble the per-skill and per-agent usage payload from the store.
pub(crate) fn build_usage_payload(store: &Store, window: TimeRange) -> Result<UsagePayload> {
    let skills = store.skill_usage(window)?;
    // Where the tokens actually go: main-thread skill output vs subagents. The
    // subagent figure is usually the larger by far — worth seeing before reading
    // the per-skill table.
    let main_out: i64 = skills.iter().map(|row| row.out_tokens).sum();
    let (sub_tokens, sub_agents) = store.subagent_totals(window)?;
    let agents = store.subagent_by_agent(window)?;
    // How much of the total the rows actually account for: a store that kept
    // totals for sessions whose transcripts were pruned before their runs were
    // extracted has rows for only part of it, and the rows must not pass for
    // the whole. It travels with the rows in every format.
    let agent_split = SplitCoverage::new(
        sub_tokens,
        sub_agents,
        agents.iter().map(|a| (a.runs, a.out_tokens)),
    );
    Ok(UsagePayload {
        tokens: UsageTokensPayload {
            main_out,
            sub_tokens,
            sub_agents,
        },
        agent_split,
        agents,
        skills,
        window: window_meta(window),
    })
}

/// Assemble the time-bucketed skill usage payload (JST) from the store.
pub(crate) fn build_usage_by_time_payload(
    store: &Store,
    bucket: Bucket,
    window: TimeRange,
) -> Result<UsageByTimePayload> {
    let events = store.skill_event_costs(window)?;

    let mut totals: std::collections::BTreeMap<String, (i64, i64, i64, f64)> =
        std::collections::BTreeMap::new();
    for event in &events {
        let label = bucket_label(event.started_epoch, bucket, JST_OFFSET_SECS);
        let row = totals.entry(label).or_default();
        row.0 += 1;
        row.1 += event.out_tokens;
        row.2 += event.ctx_growth;
        row.3 += event.duration_sec;
    }

    let buckets = totals
        .into_iter()
        .map(
            |(bucket, (count, out_tokens, ctx_growth, duration_sec))| UsageBucketRowPayload {
                bucket,
                count,
                out_tokens,
                ctx_growth,
                duration_sec,
            },
        )
        .collect();
    Ok(UsageByTimePayload {
        buckets,
        window: window_meta(window),
    })
}

pub(crate) fn usage(
    store: &Store,
    _harness: &Harness,
    by: Option<&str>,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    if let Some(by) = by {
        let bucket = Bucket::parse(by)
            .with_context(|| format!("unknown --by value '{by}' (year|month|week|day|hour)"))?;
        return usage_by_time(store, bucket, window, format);
    }

    let payload = build_usage_payload(store, window)?;
    // Ahead of the format branches: a machine consumer reading an empty `agents`
    // beside a nonzero total needs the reason as much as a human does, and it
    // goes to stderr precisely so it can be given to both.
    warn_missing_agent_split(&payload.agent_split, window);
    let json = serde_json::to_value(&payload)?;
    let main_out = payload.tokens.main_out;
    let sub_tokens = payload.tokens.sub_tokens;
    let sub_agents = payload.tokens.sub_agents;
    // A subagent total with neither table behind it is not "nothing happened" —
    // it is a store whose per-agent split has not been extracted yet, and saying
    // "no usage" there would be false.
    let empty_msg = (payload.skills.is_empty() && payload.agents.is_empty() && sub_tokens == 0)
        .then(|| {
            empty_in_window(
                "no skill usage found — run `saniwalens analyze` first",
                window,
            )
        });
    let agents_table = TableSpec {
        headers: &["agent", "runs", "out tokens"],
        aligns: &[Align::Left, Align::Right, Align::Right],
        rows: payload
            .agents
            .iter()
            .map(|row| {
                vec![
                    row.agent.clone().unwrap_or_else(|| "(unknown)".to_string()),
                    row.runs.to_string(),
                    row.out_tokens.to_string(),
                ]
            })
            .collect(),
    };
    let skills_table = TableSpec {
        headers: &["skill", "runs", "out tokens", "ctx growth", "seconds"],
        aligns: &[
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
        ],
        rows: payload
            .skills
            .iter()
            .map(|row| {
                vec![
                    row.skill.clone(),
                    row.invocations.to_string(),
                    row.out_tokens.to_string(),
                    row.ctx_growth.to_string(),
                    format!("{:.0}", row.duration_sec),
                ]
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        "What ran and what it cost. First the subagent bill per agent type\n\
         (costliest first), then how often each skill ran — output tokens written,\n\
         context growth while it ran, and wall-clock seconds (most-invoked first).\n\
         A section with nothing to show is omitted.",
        |format| {
            println!(
                "tokens: main-thread skill output {main_out}, subagents {sub_tokens} ({sub_agents} agents)"
            );
            // Stated between the total and the table, so the table below is read as
            // the part it is. Under a drawn window the gap is the straddle, so the
            // note names the window rather than the pruned transcripts.
            if let Some(note) = payload.agent_split.partial_note_in(window) {
                println!("{note}");
            }
            println!();

            // The subagent figure is usually the larger one, so break it down by agent
            // type before the per-skill table: a spawn count alone cannot tell an
            // expensive agent from a cheap one that runs often.
            if !agents_table.rows.is_empty() {
                agents_table.render(format);
                println!();
            }

            if skills_table.rows.is_empty() {
                return;
            }
            skills_table.render(format);
        },
    )
}

/// Skill usage rolled up per time bucket (JST). A long span is assigned whole to
/// its start bucket (`docs/specs/cli.md`).
pub(crate) fn usage_by_time(
    store: &Store,
    bucket: Bucket,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let payload = build_usage_by_time_payload(store, bucket, window)?;
    let json = serde_json::to_value(&payload)?;
    let empty_msg = payload.buckets.is_empty().then(|| {
        empty_in_window(
            "no skill usage found — run `saniwalens analyze` first",
            window,
        )
    });
    let table = TableSpec {
        headers: &["bucket", "runs", "out tokens", "ctx growth", "seconds"],
        aligns: &[
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
        ],
        rows: payload
            .buckets
            .into_iter()
            .map(|row| {
                vec![
                    row.bucket,
                    row.count.to_string(),
                    row.out_tokens.to_string(),
                    row.ctx_growth.to_string(),
                    format!("{:.0}", row.duration_sec),
                ]
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        "Skill activity per time bucket (times in JST). A long-running skill counts\n\
         whole in the bucket it started in, so fine buckets can show spikes.",
        |format| table.render(format),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::span::{SessionStart, Source, Span};
    use crate::core::subagent::SubagentRun;
    use crate::store::{IngestBatch, SessionMeta};

    fn session(id: &str, sub_tokens: i64, start_ms: i64) -> SessionMeta {
        SessionMeta {
            id: id.to_string(),
            project: "demo".to_string(),
            slug: "demo".to_string(),
            root: String::new(),
            source_path: format!("/tmp/{id}.jsonl"),
            sub_tokens,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: start_ms,
                ctx: 9_000,
            }),
        }
    }

    fn span(skill: &str, out_tokens: u64, epoch_ms: i64) -> Span {
        Span {
            skill: skill.to_string(),
            source: Source::Slash,
            started_epoch_ms: epoch_ms,
            duration_sec: 2.0,
            out_tokens,
            ctx_growth: 5,
            ctx_start: 0,
            ctx_peak: 5,
            model: None,
            is_trailing: false,
            spawns: vec![],
            sub_tokens: 0,
            sub_agent_count: 0,
            sub_tokens_estimated: false,
        }
    }

    #[test]
    fn build_usage_payload_empty_and_populated_match_json_contract() {
        let mut store = Store::in_memory().unwrap();
        let empty = build_usage_payload(&store, TimeRange::ALL).unwrap();
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            serde_json::json!({
                "tokens": { "main_out": 0, "sub_tokens": 0, "sub_agents": 0 },
                "agent_split": {
                    "total_tokens": 0,
                    "total_runs": 0,
                    "known_tokens": 0,
                    "known_runs": 0,
                    "missing_tokens": 0,
                    "missing_runs": 0,
                },
                "agents": [],
                "skills": [],
            })
        );

        let start_ms = 1_700_000_000_000_i64;
        store
            .ingest(
                IngestBatch::new(
                    &session("s1", 500, start_ms),
                    &[
                        span("commit", 300, start_ms + 100_000),
                        span("review", 100, start_ms + 200_000),
                    ],
                    &[],
                )
                .subagent_runs(&[SubagentRun {
                    agent: Some("Explore".to_string()),
                    agent_id: "Explore-1".to_string(),
                    run_path: "/tmp/example/subagents/Explore-1.jsonl".to_string(),
                    tool_use_id: None,
                    parent_agent_id: None,
                    spawn_depth: 1,
                    model: Some("opus".to_string()),
                    prompt_id: None,
                    out_tokens: 400,
                    started_epoch_ms: start_ms + 100_000,
                    root_tool_use_id: None,
                }]),
            )
            .unwrap();

        let window = TimeRange {
            start: Some(1_699_900_000),
            end: Some(1_700_100_000),
        };
        let payload = build_usage_payload(&store, window).unwrap();
        assert_eq!(
            payload.tokens,
            UsageTokensPayload {
                main_out: 400,
                sub_tokens: 500,
                sub_agents: 0,
            }
        );
        assert_eq!(payload.agents.len(), 1);
        assert_eq!(payload.skills.len(), 2);
        assert!(payload.window.is_some());
        let json = serde_json::to_value(&payload).unwrap();
        assert!(json["window"]["since"].is_string());
    }

    #[test]
    fn build_usage_by_time_payload_buckets_and_respects_window() {
        let mut store = Store::in_memory().unwrap();
        let empty = build_usage_by_time_payload(&store, Bucket::Month, TimeRange::ALL).unwrap();
        assert!(empty.buckets.is_empty());
        assert_eq!(empty.window, None);
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            serde_json::json!({ "buckets": [] })
        );

        let start_ms = 1_700_000_000_000_i64;
        store
            .ingest(IngestBatch::new(
                &session("s1", 0, start_ms),
                &[
                    span("commit", 300, start_ms + 100_000),
                    span("review", 100, start_ms + 200_000),
                    span("late", 50, 1_800_000_000_000),
                ],
                &[],
            ))
            .unwrap();

        let window = TimeRange {
            start: Some(1_699_900_000),
            end: Some(1_700_100_000),
        };
        let payload = build_usage_by_time_payload(&store, Bucket::Month, window).unwrap();
        assert!(payload.window.is_some());
        assert_eq!(payload.buckets.len(), 1);
        assert_eq!(payload.buckets[0].bucket, "2023-11");
        assert_eq!(payload.buckets[0].count, 2);
        assert_eq!(payload.buckets[0].out_tokens, 400);
        assert_eq!(payload.buckets[0].ctx_growth, 10);
        assert_eq!(payload.buckets[0].duration_sec, 4.0);

        let day_payload = build_usage_by_time_payload(&store, Bucket::Day, window).unwrap();
        assert_eq!(day_payload.buckets[0].bucket, "2023-11-15");
    }
}
