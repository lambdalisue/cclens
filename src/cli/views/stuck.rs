//! Stuck view: thrash bursts: files the agent kept re-editing in rapid bursts, the signature of getting stuck. Landed here under the view-landing rule
//! (`docs/specs/architecture.md`): new views live as one file under
//! `src/cli/views/` instead of growing the `src/cli/mod.rs` shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::core::findings;
use crate::core::period::TimeRange;
use crate::core::thrash::{THRASH_GAP_SECS, THRASH_MIN_EDITS};
use crate::store::Store;

use super::super::{
    Align, Format, TableSpec, ViewCtx, WindowMeta, empty_in_window, note, render_view, window_meta,
};

/// One rapid re-edit burst episode in [`StuckPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct StuckEpisodePayload {
    pub project: String,
    pub session_id: String,
    pub file: String,
    pub path: String,
    pub edits: u32,
    pub span_secs: i64,
}

/// Typed payload for `saniwalens stuck --format json` and `/api/views/stuck`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct StuckPayload {
    pub episodes: Vec<StuckEpisodePayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assemble the window-filtered thrash-episode payload from the store.
pub(crate) fn build_stuck_payload(store: &Store, window: TimeRange) -> Result<StuckPayload> {
    let episodes = findings::stuck_episodes(&store.file_edits(window)?)
        .into_iter()
        .map(|e| {
            let file = e.file().to_string();
            let span_secs = e.span_secs();
            StuckEpisodePayload {
                project: e.project,
                session_id: e.session_id,
                file,
                path: e.path,
                edits: e.edits,
                span_secs,
            }
        })
        .collect();
    Ok(StuckPayload {
        episodes,
        window: window_meta(window),
    })
}

/// Thrash bursts: a file edited many times in a short window — where the agent
/// got stuck and kept retrying, as opposed to a hotspot's healthy spread-out
/// edits. An episode is one session's edits to one path, so parallel work on
/// a same-named file is never presented as one agent looping (`core::thrash`).
pub(crate) fn stuck(
    store: &Store,
    _harness: &Harness,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let payload = build_stuck_payload(store, window)?;
    let json = serde_json::to_value(&payload)?;
    let empty_msg = payload.episodes.is_empty().then(|| {
        empty_in_window(
            &format!(
                "no thrash episodes (>= {THRASH_MIN_EDITS} rapid re-edits) — run analyze first"
            ),
            window,
        )
    });
    let table = TableSpec {
        headers: &["project", "file", "edits", "within"],
        aligns: &[Align::Left, Align::Left, Align::Right, Align::Right],
        rows: payload
            .episodes
            .iter()
            .take(20)
            .map(|e| {
                vec![
                    e.project.clone(),
                    e.file.clone(),
                    e.edits.to_string(),
                    format!("{}m{}s", e.span_secs / 60, e.span_secs % 60),
                ]
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        "Files the agent kept re-editing in rapid bursts — the signature of getting stuck\n\
         and retrying. Worth checking what blocked it there (a rule? missing context?).",
        |format| {
            table.render(format);
            note(&format!(
                "bursts of >= {THRASH_MIN_EDITS} edits to one file within {}m by a single session —\n\
                 likely where the agent got stuck. `--format json` carries the session id and\n\
                 full path to investigate with.",
                THRASH_GAP_SECS / 60
            ));
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::span::SessionStart;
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
    fn build_stuck_payload_empty_store_matches_json_contract() {
        let store = Store::in_memory().unwrap();
        let payload = build_stuck_payload(&store, TimeRange::ALL).unwrap();
        assert_eq!(
            payload,
            StuckPayload {
                episodes: vec![],
                window: None,
            }
        );
        assert_eq!(
            serde_json::to_value(&payload).unwrap(),
            serde_json::json!({ "episodes": [] })
        );
    }

    #[test]
    fn build_stuck_payload_detects_episodes_and_respects_window() {
        let mut store = Store::in_memory().unwrap();
        let mut edits = Vec::new();
        for i in 0..5 {
            edits.push((
                100_000_000 + i * 60_000,
                "file_edit",
                "main.rs",
                Some("/repo/src/main.rs"),
            ));
        }
        // Only 2 edits to other.rs (below threshold), plus late burst outside window.
        edits.push((
            100_000_000,
            "file_edit",
            "other.rs",
            Some("/repo/src/other.rs"),
        ));
        edits.push((
            100_060_000,
            "file_edit",
            "other.rs",
            Some("/repo/src/other.rs"),
        ));
        for i in 0..4 {
            edits.push((
                200_000_000 + i * 30_000,
                "file_edit",
                "late.rs",
                Some("/repo/src/late.rs"),
            ));
        }
        store
            .ingest(IngestBatch::new(&session("s1", 100_000_000), &[], &[]).work_events(&edits))
            .unwrap();

        let all = build_stuck_payload(&store, TimeRange::ALL).unwrap();
        assert_eq!(all.episodes.len(), 2);
        assert_eq!(all.window, None);

        let window = TimeRange {
            start: Some(90_000),
            end: Some(110_000),
        };
        let bounded = build_stuck_payload(&store, window).unwrap();
        assert!(bounded.window.is_some());
        assert_eq!(
            bounded.episodes,
            vec![StuckEpisodePayload {
                project: "demo".to_string(),
                session_id: "s1".to_string(),
                file: "main.rs".to_string(),
                path: "/repo/src/main.rs".to_string(),
                edits: 5,
                span_secs: 240,
            }]
        );
        let json = serde_json::to_value(&bounded).unwrap();
        assert_eq!(json["episodes"][0]["edits"], 5);
        assert_eq!(json["episodes"][0]["span_secs"], 240);
        assert!(json["window"]["since"].is_string());
    }
}
