//! Overhead view: what every session pays in context before any work starts, and how much is readable config. Landed here under the view-landing rule
//! (`docs/specs/architecture.md`): new views live as one file under
//! `src/cli/views/` instead of growing the `src/cli/mod.rs` shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::cli::report::Style;
use crate::core::period::TimeRange;
use crate::store::Store;

use super::super::{
    Align, Format, TableSpec, ViewCtx, WindowMeta, empty_in_window, note, render_view, window_meta,
};

/// One project's observed session-start floor row in [`OverheadPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct OverheadProjectRow {
    pub project: String,
    pub floor: i64,
    pub sessions: i64,
}

/// Typed payload for `saniwalens overhead --format json` and `/api/views/overhead`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct OverheadPayload {
    pub floor: Option<i64>,
    pub config_tokens: i64,
    pub residual: Option<i64>,
    pub per_project: Vec<OverheadProjectRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assemble the session-start overhead reconciliation payload from the store.
pub(crate) fn build_overhead_payload(store: &Store, window: TimeRange) -> Result<OverheadPayload> {
    let floor = store.baseline_floor(window)?;
    let config_tokens = store.always_on_config_tokens()?;
    let residual = floor.map(|floor| (floor - config_tokens).max(0));
    let per_project = store
        .baseline_floor_per_project(window)?
        .into_iter()
        .map(|(project, floor, sessions)| OverheadProjectRow {
            project,
            floor,
            sessions,
        })
        .collect();
    Ok(OverheadPayload {
        floor,
        config_tokens,
        residual,
        per_project,
        window: window_meta(window),
    })
}

/// Reconcile the empirical always-on floor against readable config. The floor is
/// what every session actually starts with; subtracting the config we can read
/// leaves the residual — system prompt, built-in tools, and MCP tool schemas the
/// catalog cannot weigh. The per-project floors let you infer an MCP server's
/// real cost by comparing a project that enables it against one that does not.
pub(crate) fn overhead(
    store: &Store,
    harness: &Harness,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let payload = build_overhead_payload(store, window)?;
    let json = serde_json::to_value(&payload)?;
    // No session start observed — say so rather than substituting a mid-session
    // context that would read as a startup cost. The session count is only
    // read on the empty path, as before.
    let empty_msg: Option<String> = match payload.floor {
        Some(_) => None,
        None => {
            let (sessions, _) = store.session_stats(window)?;
            Some(if sessions == 0 {
                empty_in_window("no data — run `saniwalens analyze` first", window)
            } else {
                format!(
                    "always-on floor unavailable — none of the {sessions} analyzed session(s)\n\
                     carries an observable session start. A store written before session-start\n\
                     tracking keeps its old rows (analyze never re-reads a closed session), so\n\
                     the floor appears as newer sessions are analyzed. Discarding the store\n\
                     would backfill it from the {} still on disk, at the cost of every\n\
                     session whose {} {} has already pruned.",
                    harness.raw_source(),
                    harness.source_noun(),
                    harness.display_name()
                )
            })
        }
    };
    let style = Style::stdout();
    let config = payload.config_tokens;
    let floor_text = payload
        .floor
        .zip(payload.residual)
        .map(|(floor, residual)| {
            (
                floor,
                residual,
                format!(
                    "Observed always-on floor (leanest session-start context): {}",
                    style.bold(&format!("{floor} tokens"))
                ),
            )
        });
    let table = TableSpec {
        headers: &["project", "floor_tokens", "sessions"],
        aligns: &[Align::Left, Align::Right, Align::Right],
        rows: payload
            .per_project
            .iter()
            .map(|row| {
                vec![
                    row.project.clone(),
                    row.floor.to_string(),
                    row.sessions.to_string(),
                ]
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        "What every session pays in context before any work starts, and how much of\n\
         it your own config files account for.",
        |format| {
            let Some((_, residual, floor_line)) = floor_text else {
                return;
            };
            println!("{floor_line}");
            println!(
                "  readable config ({}): {config} tokens",
                harness.readable_config()
            );
            println!(
                "  residual (system prompt + built-in tools + MCP schemas):                {residual} tokens"
            );
            println!(
                "{}",
                style.dim(
                    "  -> the residual is what you cannot read from files; compare projects below\n\
                     \x20    to see an MCP server's marginal cost (a project that enables it starts higher)."
                )
            );
            println!();
            table.render(format);
            note(
                "each floor is the leanest start across that project's sessions — a project with\n\
                 few sessions may not have caught a fresh one, so compare like counts.",
            );
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::span::SessionStart;
    use crate::core::surface::{LoadMode, Scope, Surface};
    use crate::store::{IngestBatch, SessionMeta};

    #[test]
    fn build_overhead_payload_empty_store_matches_json_contract() {
        let store = Store::in_memory().unwrap();
        let payload = build_overhead_payload(&store, TimeRange::ALL).unwrap();
        assert_eq!(
            payload,
            OverheadPayload {
                floor: None,
                config_tokens: 0,
                residual: None,
                per_project: vec![],
                window: None,
            }
        );
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "config_tokens": 0,
                "floor": null,
                "per_project": [],
                "residual": null,
            })
        );
    }

    #[test]
    fn build_overhead_payload_reconciles_floor_and_clamps_residual() {
        let mut store = Store::in_memory().unwrap();
        store
            .replace_surfaces(&[Surface {
                kind: "claude_md".to_string(),
                id: "CLAUDE.md".to_string(),
                scope: Scope::Global,
                config_path: "/tmp/CLAUDE.md".to_string(),
                static_tokens: Some(400),
                startup_tokens: Some(400),
                load_mode: LoadMode::StartupFull,
                paths: vec![],
                description: None,
            }])
            .unwrap();
        let meta = SessionMeta {
            id: "s1".to_string(),
            project: "alpha".to_string(),
            slug: "alpha".to_string(),
            root: String::new(),
            source_path: "/tmp/s1.jsonl".to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: 1_700_000_000_000,
                ctx: 1_000,
            }),
        };
        store.ingest(IngestBatch::new(&meta, &[], &[])).unwrap();

        let payload = build_overhead_payload(&store, TimeRange::ALL).unwrap();
        assert_eq!(payload.floor, Some(1_000));
        assert_eq!(payload.config_tokens, 400);
        assert_eq!(payload.residual, Some(600));
        assert_eq!(
            payload.per_project,
            vec![OverheadProjectRow {
                project: "alpha".to_string(),
                floor: 1_000,
                sessions: 1,
            }]
        );
        assert_eq!(payload.window, None);

        // When config tokens exceed floor, residual clamps at 0.
        let small = SessionMeta {
            id: "s2".to_string(),
            project: "beta".to_string(),
            slug: "beta".to_string(),
            root: String::new(),
            source_path: "/tmp/s2.jsonl".to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: 1_700_000_000_000,
                ctx: 200,
            }),
        };
        store.ingest(IngestBatch::new(&small, &[], &[])).unwrap();
        let window = TimeRange {
            start: Some(1_699_900_000),
            end: Some(1_700_100_000),
        };
        let clamped = build_overhead_payload(&store, window).unwrap();
        assert_eq!(clamped.floor, Some(200));
        assert_eq!(clamped.config_tokens, 400);
        assert_eq!(clamped.residual, Some(0));
        assert!(clamped.window.is_some());

        let json = serde_json::to_value(&clamped).unwrap();
        assert!(json["window"]["since"].is_string());
        assert!(json["window"]["until"].is_string());
    }
}
