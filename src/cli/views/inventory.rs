//! Inventory view: every installed config surface, what it weighs, and whether it was ever used. Landed here under the view-landing rule
//! (`docs/specs/architecture.md`): new views live as one file under
//! `src/cli/views/` instead of growing the `src/cli/mod.rs` shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::core::findings;
use crate::core::period::TimeRange;
use crate::core::scope::ScopeFilter;
use crate::store::Store;

use super::super::{
    Align, Format, TableSpec, ViewCtx, WindowMeta, in_scope, render_view, scope_cell, unused_label,
    unused_status, window_meta,
};

/// One surface (or orphaned usage entry) in [`InventoryPayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct InventoryItemPayload {
    pub kind: String,
    pub id: String,
    pub scope: Option<String>,
    pub project: Option<String>,
    pub static_tokens: Option<i64>,
    pub startup_tokens: Option<i64>,
    pub uses: Option<i64>,
    pub load_mode: Option<String>,
    pub status: String,
}

/// Typed payload for `saniwalens inventory --format json` and `/api/views/inventory`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct InventoryPayload {
    pub surfaces: Vec<InventoryItemPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assembled inventory payload plus the pre-filter empty check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InventoryAssembly {
    pub payload: InventoryPayload,
    pub is_empty: bool,
}

/// Join catalogued surfaces against usage into a typed inventory payload.
pub(crate) fn build_inventory_payload(
    store: &Store,
    filter: &ScopeFilter,
    window: TimeRange,
) -> Result<InventoryAssembly> {
    // Plain rows for the pure join: the store-row mapping is the fetch's half,
    // the join and the measurability routing live in `core::findings`.
    let catalog: Vec<findings::CatalogRow> = store
        .effective_catalog(window)?
        .into_iter()
        .filter(|e| in_scope(filter, &e.scope, &e.project))
        .map(findings::CatalogRow::from)
        .collect();
    let usage = store.usage_counts(window)?;
    let is_empty = catalog.is_empty() && usage.is_empty();
    let rows = findings::inventory_rows(&catalog, &usage, filter);

    let surfaces = rows
        .into_iter()
        .map(|row| {
            use findings::InventoryStatus as Status;
            match row.status {
                Status::Orphaned => InventoryItemPayload {
                    kind: row.kind,
                    id: row.id,
                    scope: None,
                    project: None,
                    static_tokens: None,
                    startup_tokens: None,
                    uses: row.uses,
                    load_mode: None,
                    status: "orphaned".to_string(),
                },
                status => InventoryItemPayload {
                    kind: row.kind,
                    id: row.id,
                    scope: Some(row.scope),
                    project: (!row.project.is_empty()).then_some(row.project),
                    static_tokens: row.static_tokens,
                    startup_tokens: row.startup_tokens,
                    uses: row.uses,
                    load_mode: row.load_mode,
                    status: match status {
                        Status::Unused => unused_status(window).to_string(),
                        Status::CatalogOnly => "catalog-only".to_string(),
                        Status::InUse => String::new(),
                        Status::Orphaned => unreachable!("handled above"),
                    },
                },
            }
        })
        .collect();

    Ok(InventoryAssembly {
        payload: InventoryPayload {
            surfaces,
            window: window_meta(window),
        },
        is_empty,
    })
}

/// Join the catalogued surfaces against usage: each installed surface with its
/// static cost and (for usage-measurable kinds) invocation count, unused ones
/// flagged. Usage with no matching surface is shown as orphaned.
pub(crate) fn inventory(
    store: &Store,
    harness: &Harness,
    filter: &ScopeFilter,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let assembly = build_inventory_payload(store, filter, window)?;
    let json = serde_json::to_value(&assembly.payload)?;
    let empty_msg = assembly
        .is_empty
        .then_some("nothing catalogued — run `saniwalens analyze` first".to_string());

    let preamble_text = harness.inventory_preamble().to_string();
    let table = TableSpec {
        headers: &[
            "kind",
            "id",
            "scope",
            "start tok",
            "static tok",
            "uses",
            "load mode",
            "status",
        ],
        aligns: &[
            Align::Left,
            Align::Left,
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Left,
            Align::Left,
        ],
        rows: {
            let mut table: Vec<Vec<String>> = Vec::new();
            for item in &assembly.payload.surfaces {
                if item.status == "orphaned" {
                    table.push(vec![
                        item.kind.clone(),
                        item.id.clone(),
                        "-".to_string(),
                        "-".to_string(),
                        "-".to_string(),
                        item.uses.map_or_else(|| "?".to_string(), |n| n.to_string()),
                        "-".to_string(),
                        "ORPHANED".to_string(),
                    ]);
                    continue;
                }
                // "unused" is only meaningful for usage-measurable kinds; catalog-only
                // kinds (rules, hooks, CLAUDE.md) emit no events, so 0 means nothing.
                let (uses_cell, status) = match item.status.as_str() {
                    "unused" | "unused-in-window" => (
                        item.uses.map_or_else(|| "?".to_string(), |n| n.to_string()),
                        unused_label(window),
                    ),
                    "catalog-only" => ("-".to_string(), "(catalog-only)"),
                    _ => (
                        item.uses.map_or_else(|| "?".to_string(), |n| n.to_string()),
                        "",
                    ),
                };
                let tokens =
                    |value: Option<i64>| value.map_or_else(|| "?".to_string(), |t| t.to_string());
                table.push(vec![
                    item.kind.clone(),
                    item.id.clone(),
                    scope_cell(
                        item.scope.as_deref().unwrap_or(""),
                        item.project.as_deref().unwrap_or(""),
                    ),
                    tokens(item.startup_tokens),
                    tokens(item.static_tokens),
                    uses_cell,
                    item.load_mode.clone().unwrap_or_default(),
                    status.to_string(),
                ]);
            }
            table
        },
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        &preamble_text,
        |format| table.render(format),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::span::SessionStart;
    use crate::core::surface::{LoadMode, Scope, Surface};
    use crate::core::usage::UsageEvent;
    use crate::store::{IngestBatch, SessionMeta};

    #[test]
    fn build_inventory_payload_empty_store_and_scoped_usage_only() {
        let mut store = Store::in_memory().unwrap();
        let empty = build_inventory_payload(&store, &ScopeFilter::All, TimeRange::ALL).unwrap();
        assert!(empty.is_empty);
        assert!(empty.payload.surfaces.is_empty());
        assert_eq!(empty.payload.window, None);

        // With usage present but no catalog rows, a scoped read yields no rows yet is not `is_empty`.
        let meta = SessionMeta {
            id: "s1".to_string(),
            project: "demo".to_string(),
            slug: "demo".to_string(),
            root: String::new(),
            source_path: "/tmp/s1.jsonl".to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: 1_700_000_000_000,
                ctx: 9_000,
            }),
        };
        let usage = UsageEvent {
            surface_kind: "skill".to_string(),
            surface_id: "orphan-skill".to_string(),
            started_epoch_ms: 1_700_000_000_000,
            tool_use_id: None,
        };
        store
            .ingest(IngestBatch::new(&meta, &[], &[usage]))
            .unwrap();

        let scoped = build_inventory_payload(&store, &ScopeFilter::Global, TimeRange::ALL).unwrap();
        assert!(!scoped.is_empty);
        assert!(scoped.payload.surfaces.is_empty());
    }

    #[test]
    fn build_inventory_payload_preserves_statuses_orphans_and_window() {
        let mut store = Store::in_memory().unwrap();
        store
            .replace_surfaces(&[
                Surface {
                    kind: "skill".to_string(),
                    id: "used-skill".to_string(),
                    scope: Scope::Global,
                    config_path: "/tmp/used/SKILL.md".to_string(),
                    static_tokens: Some(500),
                    startup_tokens: Some(100),
                    load_mode: LoadMode::OnDemand,
                    paths: vec![],
                    description: None,
                },
                Surface {
                    kind: "skill".to_string(),
                    id: "idle-skill".to_string(),
                    scope: Scope::Project("demo".to_string()),
                    config_path: "/tmp/idle/SKILL.md".to_string(),
                    static_tokens: Some(300),
                    startup_tokens: Some(50),
                    load_mode: LoadMode::StartupDescription,
                    paths: vec![],
                    description: None,
                },
                Surface {
                    kind: "rule".to_string(),
                    id: "coding-rule".to_string(),
                    scope: Scope::Global,
                    config_path: "/tmp/rule.md".to_string(),
                    static_tokens: Some(200),
                    startup_tokens: Some(200),
                    load_mode: LoadMode::StartupFull,
                    paths: vec![],
                    description: None,
                },
            ])
            .unwrap();
        let meta = SessionMeta {
            id: "s1".to_string(),
            project: "demo".to_string(),
            slug: "demo".to_string(),
            root: String::new(),
            source_path: "/tmp/s1.jsonl".to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: 1_700_000_000_000,
                ctx: 9_000,
            }),
        };
        store
            .ingest(IngestBatch::new(
                &meta,
                &[],
                &[
                    UsageEvent {
                        surface_kind: "skill".to_string(),
                        surface_id: "used-skill".to_string(),
                        started_epoch_ms: 1_700_000_000_000,
                        tool_use_id: None,
                    },
                    UsageEvent {
                        surface_kind: "skill".to_string(),
                        surface_id: "ghost-skill".to_string(),
                        started_epoch_ms: 1_700_000_000_000,
                        tool_use_id: None,
                    },
                ],
            ))
            .unwrap();

        let all = build_inventory_payload(&store, &ScopeFilter::All, TimeRange::ALL).unwrap();
        assert!(!all.is_empty);
        assert_eq!(all.payload.window, None);
        assert_eq!(all.payload.surfaces.len(), 4);

        let by_id = |id: &str| {
            all.payload
                .surfaces
                .iter()
                .find(|item| item.id == id)
                .unwrap()
                .clone()
        };
        assert_eq!(by_id("used-skill").status, "");
        assert_eq!(by_id("used-skill").project, None);
        assert_eq!(by_id("idle-skill").status, "unused");
        assert_eq!(by_id("idle-skill").project.as_deref(), Some("demo"));
        assert_eq!(by_id("coding-rule").status, "catalog-only");
        assert_eq!(by_id("coding-rule").uses, None);

        let ghost = by_id("ghost-skill");
        assert_eq!(
            ghost,
            InventoryItemPayload {
                kind: "skill".to_string(),
                id: "ghost-skill".to_string(),
                scope: None,
                project: None,
                static_tokens: None,
                startup_tokens: None,
                uses: Some(1),
                load_mode: None,
                status: "orphaned".to_string(),
            }
        );

        let window = TimeRange {
            start: Some(1_699_900_000),
            end: Some(1_700_100_000),
        };
        let windowed = build_inventory_payload(&store, &ScopeFilter::All, window).unwrap();
        assert!(windowed.payload.window.is_some());
        let idle = windowed
            .payload
            .surfaces
            .iter()
            .find(|item| item.id == "idle-skill")
            .unwrap();
        assert_eq!(idle.status, "unused-in-window");
        let val = serde_json::to_value(&windowed.payload).unwrap();
        assert!(val["window"]["since"].is_string());
        assert!(val["window"]["until"].is_string());

        // Scoped reads exclude orphaned usage and filter surfaces to the requested scope.
        let global_only =
            build_inventory_payload(&store, &ScopeFilter::Global, TimeRange::ALL).unwrap();
        assert!(
            global_only
                .payload
                .surfaces
                .iter()
                .all(|s| s.scope.as_deref() == Some("global") && s.status != "orphaned")
        );
        let project_only = build_inventory_payload(
            &store,
            &ScopeFilter::Project(Some("demo".to_string())),
            TimeRange::ALL,
        )
        .unwrap();
        assert_eq!(project_only.payload.surfaces.len(), 1);
        assert_eq!(project_only.payload.surfaces[0].id, "idle-skill");
    }
}
