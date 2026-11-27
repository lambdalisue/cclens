//! Waste view: the flagged config-cleanup opportunities (unused, costly+rare,
//! always-on heavy) with their evidence and owning scope. Landed here under the
//! view-landing rule (`docs/specs/architecture.md`): new views live as one file
//! under `src/cli/views/` instead of growing the `src/cli/mod.rs` shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::cli::report::Style;
use crate::core::glob_match::DEFAULT_MATCH_BUDGET;
use crate::core::period::TimeRange;
use crate::core::scope::ScopeFilter;
use crate::core::surface::{
    DuplicateCandidate, HEAVY_TOKENS, LoadMode, RuleGlobs, StartupSavings, Wedge, classify_wedge,
    has_described_purpose, is_usage_measurable, never_fires, on_demand_tokens, redundant_pairs,
    startup_savings, supports_never_fires,
};
use crate::store::{CatalogEntry, Store};

use super::super::{
    Align, Format, TableSpec, ViewCtx, WindowMeta, empty_in_window, in_scope, render_view,
    savings_cell, savings_suggestion, scope_cell, window_meta,
};

/// The never-fires evidence fetch cap: distinct read targets matched against
/// every rule's globs, fetched with the briefing readers' LIMIT convention
/// (`saturating_limit` / `range_params`). Sized well above a realistic
/// window; over the cap the evidence is a head cut of the same ordered
/// stream (see `Store::file_read_targets`), which can only weaken a would-be
/// match into a false never-fires — a degraded-evidence state, not a
/// redefinition of the window.
const READ_TARGETS_LIMIT: usize = 5_000;

/// How removing a waste row saves context at session start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WasteSavingsKind {
    Tokens,
    UnknownSchema,
    Declutter,
}

impl From<StartupSavings> for WasteSavingsKind {
    fn from(savings: StartupSavings) -> Self {
        match savings {
            StartupSavings::Tokens(_) => Self::Tokens,
            StartupSavings::UnknownSchema => Self::UnknownSchema,
            StartupSavings::Declutter => Self::Declutter,
        }
    }
}

/// One ranked cleanup opportunity in [`WastePayload`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct WasteRowPayload {
    pub wedge: String,
    pub kind: String,
    pub id: String,
    pub scope: String,
    pub project: Option<String>,
    pub savings: WasteSavingsKind,
    pub savings_tokens: Option<u64>,
    pub startup_tokens: Option<u64>,
    pub on_demand_tokens: Option<u64>,
    pub uses: Option<i64>,
    pub suggestion: String,
}

impl WasteRowPayload {
    /// Reconstruct [`StartupSavings`] for shared table cell formatting.
    fn startup_savings(&self) -> StartupSavings {
        match self.savings {
            WasteSavingsKind::Tokens => StartupSavings::Tokens(self.savings_tokens.unwrap_or(0)),
            WasteSavingsKind::UnknownSchema => StartupSavings::UnknownSchema,
            WasteSavingsKind::Declutter => StartupSavings::Declutter,
        }
    }
}

/// Excluded catalog rows whose `load_mode` label did not parse.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct UnknownLoadModesPayload {
    pub count: usize,
    pub labels: Vec<String>,
}

/// Typed payload for `/api/views/waste` (and backing `saniwalens waste --format json`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct WastePayload {
    pub wedges: Vec<WasteRowPayload>,
    pub unknown_load_modes: UnknownLoadModesPayload,
    pub unresolved_rules: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

impl WastePayload {
    /// Exact CLI `--format json` contract: `wedges`, `unknown_load_modes`, and
    /// optional `window` (CLI emits `unresolved_rules` on stderr instead).
    pub(crate) fn cli_json(&self) -> Result<serde_json::Value> {
        #[derive(serde::Serialize)]
        struct CliView<'a> {
            wedges: &'a [WasteRowPayload],
            unknown_load_modes: &'a UnknownLoadModesPayload,
            #[serde(skip_serializing_if = "Option::is_none")]
            window: &'a Option<WindowMeta>,
        }
        Ok(serde_json::to_value(CliView {
            wedges: &self.wedges,
            unknown_load_modes: &self.unknown_load_modes,
            window: &self.window,
        })?)
    }
}

/// Assembled waste payload plus CLI stderr warning formatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WasteAssembly {
    pub payload: WastePayload,
}

/// Sort and deduplicate warning labels/ids for CLI stderr formatting.
fn dedup_sorted(items: &[String]) -> String {
    let mut unique = items.to_vec();
    unique.sort();
    unique.dedup();
    unique.join(", ")
}

impl WasteAssembly {
    /// Degraded-evidence warning lines for CLI stderr (empty when none fired).
    pub(crate) fn warning_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let unknown = &self.payload.unknown_load_modes;
        if !unknown.labels.is_empty() {
            lines.push(format!(
                "warning: {} catalog row(s) with unknown load_mode ({}) excluded from wedge routing",
                unknown.count,
                dedup_sorted(&unknown.labels)
            ));
        }
        let unresolved = &self.payload.unresolved_rules;
        if !unresolved.is_empty() {
            lines.push(format!(
                "warning: {} rule(s) with path globs too costly to evaluate ({}) excluded from never-fires detection",
                unresolved.len(),
                dedup_sorted(unresolved)
            ));
        }
        lines
    }
}

/// Assemble the ranked waste opportunities and degraded-evidence metadata.
pub(crate) fn build_waste_payload(
    store: &Store,
    filter: &ScopeFilter,
    window: TimeRange,
) -> Result<WasteAssembly> {
    let catalog: Vec<_> = store
        .effective_catalog(window)?
        .into_iter()
        .filter(|e| in_scope(filter, &e.scope, &e.project))
        .collect();

    struct Row<'a> {
        wedge: Wedge,
        kind: &'a str,
        id: &'a str,
        scope: &'a str,
        project: &'a str,
        uses: i64,
        savings: StartupSavings,
        /// What every session pays for having it installed.
        startup_tokens: Option<u64>,
        /// What its body costs when loaded — an invocation cost, never a saving.
        on_demand_tokens: Option<u64>,
        /// The rendered suggestion: the never-fires/redundant evidence when the
        /// row carries one, else the generic wedge suggestion. Built once here
        /// so the JSON and table renderers cannot drift apart.
        suggestion: String,
    }

    let mut found: Vec<Row> = Vec::new();
    // PBI 07: no silent coercion — an unparsable label is warned + counted,
    // never a known mode. Unknown rows are excluded from wedge routing:
    // filing them under any default mode would misstate what removal saves.
    let mut unknown_load_modes: Vec<String> = Vec::new();
    for entry in &catalog {
        let measurable = is_usage_measurable(&entry.kind);
        let load_mode = match LoadMode::from_label(&entry.load_mode) {
            Some(load_mode) => load_mode,
            None => {
                unknown_load_modes.push(entry.load_mode.clone());
                continue;
            }
        };
        let static_tokens = entry.static_tokens.map(|tokens| tokens as u64);
        let startup_tokens = entry.startup_tokens.map(|tokens| tokens as u64);
        if let Some(wedge) = classify_wedge(
            measurable,
            load_mode,
            static_tokens,
            entry.uses,
            HEAVY_TOKENS,
        ) {
            let savings = startup_savings(load_mode, startup_tokens);
            let on_demand = on_demand_tokens(load_mode, static_tokens);
            found.push(Row {
                wedge,
                kind: &entry.kind,
                id: &entry.id,
                scope: &entry.scope,
                project: &entry.project,
                uses: entry.uses,
                savings,
                startup_tokens,
                on_demand_tokens: on_demand,
                suggestion: savings_suggestion(wedge, savings, on_demand),
            });
        }
    }

    // Never-fires (PBI 04): path-conditional rules whose globs matched
    // nothing read in-window. Rules without declared globs are skipped (the
    // core matcher), and a window with no read targets at all yields no
    // flags — no evidence, never an accusation. A rule whose glob evaluation
    // exceeds the comparison budget is likewise no evidence: it is excluded
    // and warned about below, never flagged from an unfinished scan.
    let read_targets = store.file_read_targets(window, READ_TARGETS_LIMIT)?;
    let rules: Vec<RuleGlobs> = catalog
        .iter()
        .filter(|e| supports_never_fires(&e.kind))
        .filter_map(|e| match LoadMode::from_label(&e.load_mode) {
            Some(LoadMode::PathConditional) if !e.paths.is_empty() => Some(RuleGlobs {
                id: e.id.clone(),
                scope: e.scope.clone(),
                project: e.project.clone(),
                globs: e.paths.clone(),
                static_tokens: e.static_tokens.map(|tokens| tokens as u64),
            }),
            _ => None,
        })
        .collect();
    let verdict = never_fires(&rules, &read_targets, DEFAULT_MATCH_BUDGET);
    let hits = verdict.hits;
    let hit_ids: std::collections::HashSet<&str> = hits.iter().map(|hit| hit.id.as_str()).collect();
    for rule in &rules {
        if !hit_ids.contains(rule.id.as_str()) {
            continue;
        }
        let body = match rule.static_tokens {
            Some(n) => format!("{n}-token body"),
            None => "body".to_string(),
        };
        found.push(Row {
            wedge: Wedge::NeverFires,
            kind: "rule",
            id: &rule.id,
            scope: &rule.scope,
            project: &rule.project,
            uses: 0,
            savings: StartupSavings::Declutter,
            startup_tokens: None,
            on_demand_tokens: rule.static_tokens,
            suggestion: format!(
                "never fired in window [{}] — narrow its paths or delete its {body}",
                rule.globs.join(", ")
            ),
        });
    }

    // Redundant (PBI 15): surfaces of kinds that declare a described purpose,
    // whose descriptions overlap enough to be the same purpose. Each paired
    // surface gets one row naming its first counterpart — mutual,
    // deterministic, no pair listed twice. Descriptions come from the catalog
    // (`description` column); a surface without one can never match.
    let dupes: Vec<DuplicateCandidate> = catalog
        .iter()
        .filter(|e| has_described_purpose(&e.kind))
        .filter_map(|e| {
            e.description.as_deref().map(|d| DuplicateCandidate {
                id: e.id.as_str(),
                kind: e.kind.as_str(),
                scope: e.scope.as_str(),
                project: e.project.as_str(),
                description: d,
            })
        })
        .collect();
    let mut paired: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (i, j) in redundant_pairs(&dupes) {
        paired.entry(i).or_insert(j);
        paired.entry(j).or_insert(i);
    }
    let mut paired_ids: Vec<usize> = paired.keys().copied().collect();
    paired_ids.sort();
    for i in paired_ids {
        let other = &dupes[paired[&i]];
        let me = &dupes[i];
        let entry = catalog_entry(&catalog, me);
        let load_mode = LoadMode::from_label(&entry.load_mode).unwrap_or(LoadMode::OnDemand);
        found.push(Row {
            wedge: Wedge::Redundant,
            kind: &entry.kind,
            id: &entry.id,
            scope: &entry.scope,
            project: &entry.project,
            uses: entry.uses,
            savings: startup_savings(load_mode, entry.startup_tokens.map(|t| t as u64)),
            startup_tokens: entry.startup_tokens.map(|t| t as u64),
            on_demand_tokens: on_demand_tokens(load_mode, entry.static_tokens.map(|t| t as u64)),
            suggestion: format!(
                "redundant with {}/{} ({}) — merge it with its double or delete one",
                other.kind, other.id, other.scope
            ),
        });
    }

    found.sort_by_key(|row| savings_rank(row.savings));

    let wedges: Vec<WasteRowPayload> = found
        .into_iter()
        .map(|row| {
            let savings_tokens = match row.savings {
                StartupSavings::Tokens(n) => Some(n),
                StartupSavings::UnknownSchema | StartupSavings::Declutter => None,
            };
            WasteRowPayload {
                wedge: row.wedge.label().to_string(),
                kind: row.kind.to_string(),
                id: row.id.to_string(),
                scope: row.scope.to_string(),
                project: (!row.project.is_empty()).then(|| row.project.to_string()),
                savings: row.savings.into(),
                savings_tokens,
                startup_tokens: row.startup_tokens,
                on_demand_tokens: row.on_demand_tokens,
                uses: is_usage_measurable(row.kind).then_some(row.uses),
                suggestion: row.suggestion,
            }
        })
        .collect();

    Ok(WasteAssembly {
        payload: WastePayload {
            wedges,
            unknown_load_modes: UnknownLoadModesPayload {
                count: unknown_load_modes.len(),
                labels: unknown_load_modes,
            },
            unresolved_rules: verdict.unresolved,
            window: window_meta(window),
        },
    })
}

pub(crate) fn waste(
    store: &Store,
    _harness: &Harness,
    filter: &ScopeFilter,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    let assembly = build_waste_payload(store, filter, window)?;

    // Warn + count: excluded rows never reach a wedge, so stderr keeps the
    // visibility out of piped output (`usage` view warns the same way).
    for line in assembly.warning_lines() {
        eprintln!("{}", Style::stderr().warn(&line));
    }

    let json = assembly.payload.cli_json()?;
    let empty_msg = assembly.payload.wedges.is_empty().then(|| {
        empty_in_window(
            "nothing wasteful found — run `saniwalens analyze` first",
            window,
        )
    });
    let table = TableSpec {
        headers: &[
            "problem",
            "surface",
            "scope",
            "saves@start",
            "uses",
            "suggestion",
        ],
        aligns: &[
            Align::Left,
            Align::Left,
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Left,
        ],
        rows: assembly
            .payload
            .wedges
            .iter()
            .map(|row| {
                let uses_cell = row.uses.map_or_else(|| "-".to_string(), |n| n.to_string());
                vec![
                    row.wedge.clone(),
                    format!("{}/{}", row.kind, row.id),
                    scope_cell(&row.scope, row.project.as_deref().unwrap_or("")),
                    savings_cell(row.startup_savings(), row.startup_tokens),
                    uses_cell,
                    row.suggestion.clone(),
                ]
            })
            .collect(),
    };
    render_view(
        ViewCtx::single(format, window),
        json,
        empty_msg.as_deref(),
        "Concrete cleanup opportunities in your config, ranked by what removing each\n\
         one actually saves at session start. A \"~\" figure is declutter-only — just\n\
         the description is loaded at startup; the body costs nothing until invoked.",
        |format| table.render(format),
    )
}

/// View-only (waste view): sort key — real measured savings first (largest
/// first), then unmeasured MCP schemas, then declutter-only.
fn savings_rank(savings: StartupSavings) -> (u8, std::cmp::Reverse<u64>) {
    match savings {
        StartupSavings::Tokens(n) => (0, std::cmp::Reverse(n)),
        StartupSavings::UnknownSchema => (1, std::cmp::Reverse(0)),
        StartupSavings::Declutter => (2, std::cmp::Reverse(0)),
    }
}

/// The candidate's own catalog row: the resolved entry feeds the row's
/// project, usage and token figures, so a near-miss is misattribution. The
/// catalog's unique key is the full `(kind, id, scope, project)` tuple
/// (`Store::effective_catalog` groups by it) — `scope` alone separates global
/// from project rows but not two projects that installed the same surface id,
/// so all four parts must match.
fn catalog_entry<'a>(catalog: &'a [CatalogEntry], me: &DuplicateCandidate<'_>) -> &'a CatalogEntry {
    catalog
        .iter()
        .find(|e| {
            e.kind == me.kind && e.id == me.id && e.scope == me.scope && e.project == me.project
        })
        .expect("duplicate candidate comes from the catalog")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &str, id: &str, scope: &str, project: &str) -> CatalogEntry {
        CatalogEntry {
            kind: kind.to_string(),
            id: id.to_string(),
            scope: scope.to_string(),
            project: project.to_string(),
            static_tokens: Some(400),
            startup_tokens: Some(40),
            load_mode: "startup_description".to_string(),
            uses: 3,
            paths: Vec::new(),
            description: Some("Write git commit messages with hooks".to_string()),
        }
    }

    #[test]
    fn requery_resolves_the_candidates_own_project_row() {
        let catalog = vec![
            entry("skill", "commit-helper", "project", "alpha"),
            entry("skill", "commit-helper", "project", "beta"),
        ];
        let me = DuplicateCandidate {
            id: "commit-helper",
            kind: "skill",
            scope: "project",
            project: "beta",
            description: "Write git commit messages with hooks",
        };
        assert_eq!(
            catalog_entry(&catalog, &me).project,
            "beta",
            "same (kind, id, scope) in another project must not win the lookup"
        );
    }

    #[test]
    fn requery_still_separates_global_from_project_rows() {
        let catalog = vec![
            entry("skill", "commit-helper", "global", ""),
            entry("skill", "commit-helper", "project", "beta"),
        ];
        let me = DuplicateCandidate {
            id: "commit-helper",
            kind: "skill",
            scope: "project",
            project: "beta",
            description: "Write git commit messages with hooks",
        };
        assert_eq!(catalog_entry(&catalog, &me).project, "beta");
    }

    #[test]
    fn build_waste_payload_empty_store_matches_cli_and_web_contracts() {
        let store = Store::in_memory().unwrap();
        let assembly = build_waste_payload(&store, &ScopeFilter::All, TimeRange::ALL).unwrap();
        assert!(assembly.payload.wedges.is_empty());
        assert_eq!(
            assembly.payload.unknown_load_modes,
            UnknownLoadModesPayload {
                count: 0,
                labels: vec![],
            }
        );
        assert!(assembly.payload.unresolved_rules.is_empty());
        assert_eq!(assembly.payload.window, None);
        assert!(assembly.warning_lines().is_empty());

        assert_eq!(
            assembly.payload.cli_json().unwrap(),
            serde_json::json!({
                "unknown_load_modes": { "count": 0, "labels": [] },
                "wedges": [],
            })
        );
    }

    #[test]
    fn build_waste_payload_surfaces_warnings_and_preserves_cli_json_contract() {
        use crate::core::span::SessionStart;
        use crate::core::surface::{LoadMode, Scope, Surface};
        use crate::scratch::ScratchDir;
        use crate::store::{IngestBatch, OpenMode, SessionMeta};

        let dir = ScratchDir::new("saniwalens-waste-unit", "warnings");
        let db = dir.join("store.db");
        let hostile_glob = format!("{}*", "a/".repeat(260));
        {
            let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
            store
                .replace_surfaces(&[
                    Surface {
                        kind: "claude_md".to_string(),
                        id: "CLAUDE.md".to_string(),
                        scope: Scope::Project("demo".to_string()),
                        config_path: "/tmp/CLAUDE.md".to_string(),
                        static_tokens: Some(1_000),
                        startup_tokens: Some(1_000),
                        load_mode: LoadMode::StartupFull,
                        paths: vec![],
                        description: None,
                    },
                    Surface {
                        kind: "rule".to_string(),
                        id: "hostile-rule".to_string(),
                        scope: Scope::Global,
                        config_path: "/tmp/rules/hostile.md".to_string(),
                        static_tokens: Some(300),
                        startup_tokens: Some(0),
                        load_mode: LoadMode::PathConditional,
                        paths: vec![hostile_glob],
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
                    timestamp_ms: 100_000_000,
                    ctx: 9_000,
                }),
            };
            store
                .ingest(IngestBatch::new(&meta, &[], &[]).work_events(&[(
                    100_000_000,
                    "file_read",
                    "main.rs",
                    Some("/repo/src/main.rs"),
                )]))
                .unwrap();
        }
        // Inject a row with an unknown load_mode to test degraded-evidence warning surfacing.
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "INSERT INTO surfaces (kind, id, scope, project, config_path, static_tokens, startup_tokens, load_mode, attrs_json, description)
                 VALUES ('skill', 'weird-skill', 'global', '', '/tmp/weird/SKILL.md', 100, 20, 'mystery_mode', NULL, NULL)",
                [],
            )
            .unwrap();
        }

        let store = Store::open(&db, OpenMode::ReadOnly).unwrap();
        let window = TimeRange {
            start: Some(90_000),
            end: Some(110_000),
        };
        let assembly = build_waste_payload(&store, &ScopeFilter::All, window).unwrap();

        assert_eq!(assembly.payload.wedges.len(), 1);
        assert_eq!(assembly.payload.wedges[0].wedge, "ALWAYS-ON HEAVY");
        assert_eq!(assembly.payload.wedges[0].project.as_deref(), Some("demo"));
        assert_eq!(assembly.payload.wedges[0].savings, WasteSavingsKind::Tokens);
        assert_eq!(assembly.payload.wedges[0].savings_tokens, Some(1_000));
        assert_eq!(assembly.payload.wedges[0].uses, None);
        assert_eq!(
            assembly.payload.unknown_load_modes,
            UnknownLoadModesPayload {
                count: 1,
                labels: vec!["mystery_mode".to_string()],
            }
        );
        assert_eq!(
            assembly.payload.unresolved_rules,
            vec!["hostile-rule".to_string()]
        );
        assert!(assembly.payload.window.is_some());

        let warnings = assembly.warning_lines();
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("unknown load_mode (mystery_mode)"));
        assert!(warnings[1].contains("path globs too costly to evaluate (hostile-rule)"));

        // Web payload serialization exposes unresolved_rules; CLI JSON omits it.
        let web_json = serde_json::to_value(&assembly.payload).unwrap();
        assert_eq!(
            web_json["unresolved_rules"],
            serde_json::json!(["hostile-rule"])
        );
        let cli_json = assembly.payload.cli_json().unwrap();
        assert!(
            !cli_json
                .as_object()
                .unwrap()
                .contains_key("unresolved_rules")
        );
        assert!(cli_json.as_object().unwrap().contains_key("window"));
        assert_eq!(cli_json["unknown_load_modes"]["count"], 1);
    }

    #[test]
    fn build_waste_payload_covers_unknown_schema_unused_never_fires_and_redundant() {
        use crate::core::span::SessionStart;
        use crate::core::surface::{LoadMode, Scope, Surface};
        use crate::store::{IngestBatch, SessionMeta};

        let mut store = Store::in_memory().unwrap();
        store
            .replace_surfaces(&[
                Surface {
                    kind: "mcp_server".to_string(),
                    id: "playwright".to_string(),
                    scope: Scope::Global,
                    config_path: "/tmp/mcp.json".to_string(),
                    static_tokens: None,
                    startup_tokens: None,
                    load_mode: LoadMode::ToolSchema,
                    paths: vec![],
                    description: None,
                },
                Surface {
                    kind: "skill".to_string(),
                    id: "commit-a".to_string(),
                    scope: Scope::Global,
                    config_path: "/tmp/a/SKILL.md".to_string(),
                    static_tokens: Some(400),
                    startup_tokens: Some(40),
                    load_mode: LoadMode::StartupDescription,
                    paths: vec![],
                    description: Some("Write git commit messages with hooks".to_string()),
                },
                Surface {
                    kind: "skill".to_string(),
                    id: "commit-b".to_string(),
                    scope: Scope::Project("demo".to_string()),
                    config_path: "/tmp/b/SKILL.md".to_string(),
                    static_tokens: Some(400),
                    startup_tokens: Some(40),
                    load_mode: LoadMode::StartupDescription,
                    paths: vec![],
                    description: Some("Write git commits with hooks".to_string()),
                },
                Surface {
                    kind: "rule".to_string(),
                    id: "docs-rule".to_string(),
                    scope: Scope::Global,
                    config_path: "/tmp/docs.md".to_string(),
                    static_tokens: Some(600),
                    startup_tokens: Some(0),
                    load_mode: LoadMode::PathConditional,
                    paths: vec!["docs/**".to_string()],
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
                timestamp_ms: 100_000_000,
                ctx: 9_000,
            }),
        };
        store
            .ingest(IngestBatch::new(&meta, &[], &[]).work_events(&[(
                100_000_000,
                "file_read",
                "main.rs",
                Some("/repo/src/main.rs"),
            )]))
            .unwrap();

        let all = build_waste_payload(&store, &ScopeFilter::All, TimeRange::ALL).unwrap();
        // Ranking: UnknownSchema (playwright) before Declutter rows.
        assert_eq!(all.payload.wedges[0].id, "playwright");
        assert_eq!(
            all.payload.wedges[0].savings,
            WasteSavingsKind::UnknownSchema
        );
        assert_eq!(all.payload.wedges[0].savings_tokens, None);
        assert_eq!(all.payload.wedges[0].project, None);
        assert_eq!(all.payload.wedges[0].uses, Some(0));

        assert!(
            all.payload
                .wedges
                .iter()
                .any(|w| w.id == "docs-rule" && w.wedge == "NEVER-FIRES" && w.uses.is_none())
        );
        assert!(
            all.payload
                .wedges
                .iter()
                .any(|w| w.id == "commit-a" && w.wedge == "REDUNDANT" && w.project.is_none())
        );
        assert!(all.payload.wedges.iter().any(|w| {
            w.id == "commit-b" && w.wedge == "REDUNDANT" && w.project.as_deref() == Some("demo")
        }));

        // Scoped filter keeps only that scope's wedges.
        let project_only = build_waste_payload(
            &store,
            &ScopeFilter::Project(Some("demo".to_string())),
            TimeRange::ALL,
        )
        .unwrap();
        assert!(
            project_only
                .payload
                .wedges
                .iter()
                .all(|w| w.project.as_deref() == Some("demo"))
        );
    }
}
