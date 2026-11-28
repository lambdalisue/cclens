//! Sessions view: one row per session — what it spent, how long it ran,
//! and how often it stumbled. Landed here under the view-landing rule
//! (`docs/specs/architecture.md`): views live as one file under
//! `src/cli/views/`, never as growth in the `src/cli/mod.rs` shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::core::period::TimeRange;
use crate::store::{SessionRow, Store};

use super::super::{
    Align, Format, TableSpec, ViewCtx, WindowMeta, empty_in_window, render_view, window_meta,
};

/// One session cost/duration/friction row in [`SessionsPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct SessionItemPayload {
    pub session: String,
    pub project: String,
    pub slug: String,
    pub started_at: String,
    pub out_tokens: i64,
    pub duration_sec: i64,
    pub friction: i64,
}

/// Typed payload for `saniwalens sessions --format json` and `/api/views/sessions`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct SessionsPayload {
    pub sessions: Vec<SessionItemPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assemble the sorted, window-filtered sessions breakdown payload from the store.
pub(crate) fn build_sessions_payload(
    store: &Store,
    sort: SessionSort,
    window: TimeRange,
) -> Result<SessionsPayload> {
    let mut rows = store.session_breakdown(window)?;
    sort_sessions(&mut rows, sort);
    let sessions = rows
        .into_iter()
        .map(|row| SessionItemPayload {
            session: row.id,
            project: row.project,
            slug: row.slug,
            started_at: row.started_at,
            out_tokens: row.out_tokens,
            duration_sec: row.duration_sec,
            friction: row.friction,
        })
        .collect();
    Ok(SessionsPayload {
        sessions,
        window: window_meta(window),
    })
}

/// Sort key for the sessions table. Tokens first: cost is what the view is
/// for; duration and friction are the alternate cuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionSort {
    Tokens,
    Duration,
    Friction,
}

impl SessionSort {
    /// Canonical lowercase label matching `--sort` / `?sort=`.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Tokens => "tokens",
            Self::Duration => "duration",
            Self::Friction => "friction",
        }
    }
}

/// Parse `--sort`. Unknown values fail with the accepted list, like `--by`.
pub(crate) fn parse_sort(value: Option<&str>) -> Result<SessionSort> {
    match value.unwrap_or("tokens") {
        "tokens" => Ok(SessionSort::Tokens),
        "duration" => Ok(SessionSort::Duration),
        "friction" => Ok(SessionSort::Friction),
        other => anyhow::bail!("unknown --sort '{other}' (tokens|duration|friction)"),
    }
}

/// Order rows by the chosen cut, largest first. Ties fall back to the
/// session id so the order never churns between runs.
pub(crate) fn sort_sessions(rows: &mut [SessionRow], by: SessionSort) {
    rows.sort_by(|a, b| {
        let key = |r: &SessionRow| match by {
            SessionSort::Tokens => r.out_tokens,
            SessionSort::Duration => r.duration_sec,
            SessionSort::Friction => r.friction,
        };
        key(b).cmp(&key(a)).then_with(|| a.id.cmp(&b.id))
    });
}

/// The `project/slug` cell: the slug when it names the project, the project
/// otherwise (slugs fold worktrees; the project is what the reader owns).
fn session_cell(row: &SessionItemPayload) -> String {
    if row.slug.is_empty() || row.slug == row.project {
        row.project.clone()
    } else {
        format!("{}/{}", row.project, row.slug)
    }
}

pub(crate) fn sessions(
    store: &Store,
    _harness: &Harness,
    sort: SessionSort,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let payload = build_sessions_payload(store, sort, window)?;
    let json = serde_json::to_value(&payload)?;
    let empty_msg = payload.sessions.is_empty().then(|| {
        empty_in_window(
            "no sessions in the evaluation window — run `saniwalens analyze` first",
            window,
        )
    });
    let table = TableSpec {
        headers: &[
            "session", "project", "started", "tokens", "secs", "friction",
        ],
        aligns: &[
            Align::Left,
            Align::Left,
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Right,
        ],
        rows: payload
            .sessions
            .iter()
            .map(|row| {
                vec![
                    row.session.clone(),
                    session_cell(row),
                    row.started_at.clone(),
                    row.out_tokens.to_string(),
                    row.duration_sec.to_string(),
                    row.friction.to_string(),
                ]
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        "Every session: what it spent, how long it ran, and how often tool\n\
         calls kept failing inside it. Quiet sessions read 0 — they ran, they\n\
         just did not stumble — rather than vanishing from the list.",
        |format| table.render(format),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, tokens: i64, duration: i64, friction: i64) -> SessionRow {
        SessionRow {
            id: id.to_string(),
            project: "demo".to_string(),
            slug: "demo".to_string(),
            started_at: "2023-11-14T22:13:21+00:00".to_string(),
            out_tokens: tokens,
            duration_sec: duration,
            friction,
        }
    }

    #[test]
    fn sessions_sort_by_each_cut_largest_first() {
        let mut rows = vec![row("b", 10, 30, 0), row("a", 20, 5, 9), row("c", 20, 99, 1)];
        sort_sessions(&mut rows, SessionSort::Tokens);
        assert_eq!(rows[0].id, "a");
        assert_eq!(rows[1].id, "c");
        sort_sessions(&mut rows, SessionSort::Duration);
        assert_eq!(rows[0].id, "c");
        sort_sessions(&mut rows, SessionSort::Friction);
        assert_eq!(rows[0].id, "a");
    }

    #[test]
    fn ties_fall_back_to_the_session_id() {
        let mut rows = vec![row("b", 10, 10, 0), row("a", 10, 10, 0)];
        sort_sessions(&mut rows, SessionSort::Tokens);
        assert_eq!(rows[0].id, "a");
    }

    #[test]
    fn unknown_sort_values_fail_with_the_list() {
        assert!(parse_sort(None).is_ok());
        assert!(parse_sort(Some("tokens")).is_ok());
        assert!(parse_sort(Some("bogus")).is_err());
    }

    #[test]
    fn build_sessions_payload_empty_sort_variants_and_window() {
        use crate::core::span::{SessionStart, Source, Span};
        use crate::store::{IngestBatch, SessionMeta};

        let mut store = Store::in_memory().unwrap();
        let empty = build_sessions_payload(&store, SessionSort::Tokens, TimeRange::ALL).unwrap();
        assert_eq!(
            empty,
            SessionsPayload {
                sessions: vec![],
                window: None,
            }
        );
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            serde_json::json!({ "sessions": [] })
        );

        let make_meta = |id: &str, sub_tokens: i64, start_ms: i64| SessionMeta {
            id: id.to_string(),
            project: "demo".to_string(),
            slug: format!("demo-{id}"),
            root: String::new(),
            source_path: format!("/tmp/{id}.jsonl"),
            sub_tokens,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: start_ms,
                ctx: 9_000,
            }),
        };
        let make_span = |ms: i64, out_tokens: u64| Span {
            skill: "a".to_string(),
            source: Source::Slash,
            started_epoch_ms: ms,
            duration_sec: 10.0,
            out_tokens,
            ctx_growth: 0,
            ctx_start: 0,
            ctx_peak: 0,
            model: None,
            is_trailing: false,
            spawns: vec![],
            sub_tokens: 0,
            sub_agent_count: 0,
            sub_tokens_estimated: false,
        };

        let t0 = 1_700_000_000_000_i64;
        // s1: highest tokens (130), shortest duration (0)
        store
            .ingest(IngestBatch::new(
                &make_meta("s1", 30, t0),
                &[make_span(t0, 100)],
                &[],
            ))
            .unwrap();
        // s2: mid tokens (50), longest duration (300), highest friction (2)
        store
            .ingest(
                IngestBatch::new(&make_meta("s2", 50, t0), &[], &[]).tool_errors(&[
                    (t0 + 100_000, "timeout", "t", "Bash", "s"),
                    (t0 + 300_000, "timeout", "t", "Bash", "s"),
                ]),
            )
            .unwrap();
        // s3: outside window
        store
            .ingest(IngestBatch::new(
                &make_meta("s3", 999, 1_800_000_000_000),
                &[],
                &[],
            ))
            .unwrap();

        let window = TimeRange {
            start: Some(1_699_900_000),
            end: Some(1_700_100_000),
        };
        let by_tokens = build_sessions_payload(&store, SessionSort::Tokens, window).unwrap();
        assert!(by_tokens.window.is_some());
        let ids_tokens: Vec<&str> = by_tokens
            .sessions
            .iter()
            .map(|s| s.session.as_str())
            .collect();
        assert_eq!(ids_tokens, vec!["s1", "s2"]);

        let by_duration = build_sessions_payload(&store, SessionSort::Duration, window).unwrap();
        let ids_dur: Vec<&str> = by_duration
            .sessions
            .iter()
            .map(|s| s.session.as_str())
            .collect();
        assert_eq!(ids_dur, vec!["s2", "s1"]);

        let by_friction = build_sessions_payload(&store, SessionSort::Friction, window).unwrap();
        assert_eq!(by_friction.sessions[0].session, "s2");
        assert_eq!(by_friction.sessions[0].friction, 2);
        assert_eq!(by_friction.sessions[1].friction, 0);
    }
}
