//! Doctor view: the one-screen health check: what to fix first, what a session costs, and what is fine as-is. Landed here under the view-landing rule
//! (`docs/specs/architecture.md`): new views live as one file under
//! `src/cli/views/` instead of growing the `src/cli/mod.rs` shell.

use anyhow::Result;

use crate::adapter::harness::Harness;
use crate::cli::report::{Style, sanitize_cell};
use crate::core::friction::ErrorCategory;
use crate::core::optimize as optimize_mod;
use crate::core::period::TimeRange;
use crate::core::scope::ScopeFilter;
use crate::session_env::home_dir;
use crate::store::Store;

use super::super::{
    Format, WindowMeta, collect_findings, emit_json, empty_in_window, eprint_window,
    warn_missing_agent_split, window_line, window_meta,
};

/// Global findings payload: the global fields of [`optimize_mod::Findings`]
/// without `projects` (which lives at the top level of [`DoctorPayload`]).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub(crate) struct GlobalFindingsPayload {
    pub main_out: i64,
    pub sub_tokens: i64,
    pub sub_agents: i64,
    pub agents: Vec<optimize_mod::AgentCost>,
    pub agent_split: crate::core::subagent::SplitCoverage,
    pub floor: i64,
    pub config_tokens: i64,
    pub friction_global: Vec<optimize_mod::FrictionCat>,
    pub cd_pct: Option<i64>,
    pub top_commands: Vec<(String, i64)>,
    pub hotspots: Vec<(String, i64)>,
    pub unused: Vec<optimize_mod::SurfaceRef>,
    pub always_on_heavy: Vec<optimize_mod::SurfaceRef>,
    pub steer_pct: Option<i64>,
    pub correct_pct: Option<i64>,
}

/// Typed payload for `saniwalens doctor --format json` and `/api/views/doctor`.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct DoctorPayload {
    pub global: Option<GlobalFindingsPayload>,
    pub projects: Vec<optimize_mod::ProjectFindings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowMeta>,
}

/// Assemble the scope- and window-filtered doctor payload from the store.
pub(crate) fn build_doctor_payload(
    store: &Store,
    filter: &ScopeFilter,
    window: TimeRange,
) -> Result<DoctorPayload> {
    let optimize_mod::Findings {
        main_out,
        sub_tokens,
        sub_agents,
        agents,
        agent_split,
        floor,
        config_tokens,
        friction_global,
        cd_pct,
        top_commands,
        hotspots,
        unused,
        always_on_heavy,
        steer_pct,
        correct_pct,
        projects,
    } = collect_findings(store, window)?;

    let global = filter.includes_global().then_some(GlobalFindingsPayload {
        main_out,
        sub_tokens,
        sub_agents,
        agents,
        agent_split,
        floor,
        config_tokens,
        friction_global,
        cd_pct,
        top_commands,
        hotspots,
        unused,
        always_on_heavy,
        steer_pct,
        correct_pct,
    });
    let projects = projects
        .into_iter()
        .filter(|p| filter.includes_project(&p.project))
        .collect();
    Ok(DoctorPayload {
        global,
        projects,
        window: window_meta(window),
    })
}

/// One-screen health check: the few most actionable findings from every view,
/// split by the config layer that owns each fix — the global picture first,
/// then each project's own findings ("optimize my global setup" and "optimize
/// this project" are different tasks). `--scope` narrows to one layer.
pub(crate) fn doctor(
    store: &Store,
    harness: &Harness,
    filter: &ScopeFilter,
    window: TimeRange,
    format: Format,
) -> Result<()> {
    eprint_window(window);
    let payload = build_doctor_payload(store, filter, window)?;

    if format == Format::Json {
        return emit_json(&serde_json::to_value(&payload)?);
    }

    // The text form is written for someone who has never seen saniwalens's
    // vocabulary: every item says what happened, why it costs, and what to do
    // — prioritized, so the report reads top to bottom as a to-do list.
    let style = Style::stdout();
    let (session_count, project_count) = store.session_stats(window)?;
    if session_count == 0 {
        println!(
            "{}",
            empty_in_window(
                "nothing analyzed yet — run `saniwalens analyze` first",
                window
            )
        );
        return Ok(());
    }
    println!(
        "{}",
        style.heading(&format!(
            "{} usage health check — {session_count} sessions across \
             {project_count} projects",
            harness.display_name()
        ))
    );
    // The evaluation window, in-band for a text reader: the session count and
    // every section below are already window-filtered.
    if let Some(line) = window_line(window) {
        println!("{}", style.dim(&line));
    }

    let visible = &payload.projects;
    // The prose bypasses render()'s sanitize choke point, so every
    // transcript-derived value it interpolates is sanitized here — the
    // agent names in agent_lines included: a hostile or
    // hallucinated name, path, or root must not carry control chars (ESC,
    // C0/C1, BEL) or invisible bidi/zero-width format chars to the terminal.
    let display = |p: &optimize_mod::ProjectFindings| {
        sanitize_cell(&if p.root.is_empty() {
            p.project.clone()
        } else {
            tilde_path(&p.root)
        })
    };

    // ---- WHAT TO FIX FIRST: recurring problems, biggest first. -------------
    struct Item {
        weight: i64,
        lines: Vec<String>,
    }
    let mut items: Vec<Item> = Vec::new();
    for p in visible {
        if p.total_friction() == 0 {
            continue;
        }
        let mut lines = vec![format!(
            "In {}, {} tool calls failed in recurring ways:",
            style.bold(&display(p)),
            style.warn(&p.total_friction().to_string())
        )];
        for cat in p.friction.iter().take(3) {
            lines.push(format!(
                "  {:>4}× {} {}",
                cat.count,
                cat.label,
                style.dim(&format!(
                    "— {}",
                    ErrorCategory::from_label(&cat.label).suggestion(harness.instruction_file())
                ))
            ));
        }
        if let Some(worst) = p.thrash.first() {
            lines.push(format!(
                "  …and the agent got stuck re-editing {} ({} edits in {}m).",
                sanitize_cell(&worst.file),
                worst.edits,
                worst.span_secs.div_euclid(60).max(1)
            ));
        }
        lines.push(format!(
            "  Fix in this project's own {} — details: {}",
            harness.project_config_ref(),
            style.command(&format!(
                "saniwalens failures --scope project:{}",
                sanitize_cell(&p.project)
            ))
        ));
        items.push(Item {
            weight: p.total_friction(),
            lines,
        });
    }
    if let Some(global) = &payload.global {
        for cat in &global.friction_global {
            items.push(Item {
                weight: cat.count,
                lines: vec![
                    format!(
                        "The same failure hit {} different projects ({}× total): {} {}",
                        cat.projects,
                        style.warn(&cat.count.to_string()),
                        style.bold(&cat.label),
                        style.dim(&format!(
                            "— {}",
                            ErrorCategory::from_label(&cat.label)
                                .suggestion(harness.instruction_file())
                        ))
                    ),
                    format!(
                        "  No single project owns it, so the fix belongs in {} — \
                         details: {}",
                        harness.global_config_ref(),
                        style.command("saniwalens failures --scope global")
                    ),
                ],
            });
        }
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.weight));
    let dropped_items = items.len().saturating_sub(4);
    items.truncate(4);
    if let Some(global) = &payload.global {
        if let Some(cd_pct) = global.cd_pct.filter(|pct| *pct >= 25) {
            items.push(Item {
                weight: 0,
                lines: vec![format!(
                    "{} of all Bash commands are just `cd` — a working-directory \
                     convention in your global {} would cut the churn.",
                    style.warn(&format!("{cd_pct}%")),
                    harness.instruction_file()
                )],
            });
        }
        if let (Some(steer), Some(correct)) = (global.steer_pct, global.correct_pct)
            && (correct >= 10 || steer >= 25)
        {
            items.push(Item {
                weight: 0,
                lines: vec![format!(
                    "{steer}% of your prompts steer and {correct}% correct — rework that \
                     clearer upfront specs could cut. Details: {}",
                    style.command("saniwalens prompts")
                )],
            });
        }
    }

    println!("\n{}", style.heading("WHAT TO FIX FIRST"));
    if items.is_empty() {
        println!("  {}", style.good("nothing recurring found — looking good"));
    }
    for (i, item) in items.iter().enumerate() {
        if let Some((first, rest)) = item.lines.split_first() {
            println!("  {}. {first}", i + 1);
            for line in rest {
                println!("   {line}");
            }
        }
    }
    // Never truncate silently (reporting honesty, cli.md).
    if dropped_items > 0 {
        println!(
            "  {}",
            style.dim(&format!(
                "… and {dropped_items} smaller recurring problem(s) — see `saniwalens failures --scope project`"
            ))
        );
    }

    // ---- COST: what a session pays, in plain words. -------------------------
    if let Some(global) = &payload.global {
        println!("\n{}", style.heading("COST (token estimates, not billing)"));
        if global.floor > 0 {
            let residual = (global.floor - global.config_tokens).max(0);
            println!(
                "  Every session starts with ~{} tokens of context before any work:",
                style.bold(&fmt_tokens(global.floor))
            );
            if residual > 0 {
                println!(
                    "  {} comes from your own global config files; the other {} is {}",
                    fmt_tokens(global.config_tokens),
                    fmt_tokens(residual),
                    harness.display_name()
                );
                println!(
                    "  {}",
                    style.dim(
                        "itself (system prompt, built-in tools, MCP schemas) plus each \
                         project's own config (AGENTS.md, skill descriptions) — `saniwalens \
                         overhead` splits it per project."
                    )
                );
            } else {
                // The global config estimate already covers the observed floor —
                // attributing a "0" to the harness would read as a claim.
                println!(
                    "  ~all of it is accounted for by your own config files (skill \
                     descriptions, AGENTS.md) — nothing is left over to attribute; \
                     `saniwalens overhead` splits it per project."
                );
            }
        }
        println!(
            "  Output written so far: {} tokens by skills on the main thread, {} by {} subagent runs.",
            fmt_tokens(global.main_out),
            fmt_tokens(global.sub_tokens),
            global.sub_agents
        );
        warn_missing_agent_split(&global.agent_split, window);
        for line in agent_lines(
            &global.agents,
            &global.agent_split,
            &style.command("saniwalens usage"),
            window,
        ) {
            if line.starts_with('…') {
                println!("  {}", style.dim(&line));
            } else {
                println!("  {line}");
            }
        }
    }

    // ---- CONFIG WORTH PRUNING: installed-but-dead weight, by owner. ---------
    let mut pruning: Vec<String> = Vec::new();
    if let Some(global) = &payload.global
        && (!global.unused.is_empty() || !global.always_on_heavy.is_empty())
    {
        pruning.push(format!(
            "  {}: {} → {}",
            harness.global_config_ref(),
            prune_phrase(&global.unused, &global.always_on_heavy),
            style.command("saniwalens waste --scope global")
        ));
    }
    let mut prunable: Vec<_> = visible
        .iter()
        .filter(|p| !p.unused.is_empty() || !p.always_on_heavy.is_empty())
        .collect();
    prunable.sort_by_key(|p| std::cmp::Reverse(p.unused.len() + p.always_on_heavy.len()));
    for p in prunable.iter().take(3) {
        pruning.push(format!(
            "  {}: {} → {}",
            display(p),
            prune_phrase(&p.unused, &p.always_on_heavy),
            style.command(&format!(
                "saniwalens waste --scope project:{}",
                sanitize_cell(&p.project)
            ))
        ));
    }
    if !pruning.is_empty() {
        println!("\n{}", style.heading("CONFIG WORTH PRUNING"));
        println!(
            "  {}",
            style.dim("Installed config that costs attention (or context) without earning it:")
        );
        for line in pruning {
            println!("{line}");
        }
        if prunable.len() > 3 {
            println!(
                "  {}",
                style.dim(&format!(
                    "… and {} more project(s) with prunable config — see `saniwalens waste --scope project`",
                    prunable.len() - 3
                ))
            );
        }
    }

    // ---- LOOKS HEALTHY: say explicitly what needs no action. ----------------
    if let Some(global) = &payload.global {
        let mut healthy: Vec<String> = Vec::new();
        if let (Some(steer), Some(correct)) = (global.steer_pct, global.correct_pct)
            && correct < 10
            && steer < 25
        {
            healthy.push(format!(
                "prompting mix ({steer}% steering / {correct}% corrections) — good autonomy balance"
            ));
        }
        if global.friction_global.is_empty() {
            healthy.push("no failure habit spans multiple projects".to_string());
        }
        if global.always_on_heavy.is_empty() && global.floor > 0 {
            healthy.push(format!(
                "your global config is lean ({} of the ~{} startup tokens)",
                fmt_tokens(global.config_tokens),
                fmt_tokens(global.floor)
            ));
        }
        if !healthy.is_empty() {
            println!("\n{}", style.heading("LOOKS HEALTHY"));
            for line in healthy {
                println!("  {}", style.good(&line));
            }
        }
    }
    Ok(())
}

/// View-only (doctor view): `"3 unused surfaces, 4 always-on files costing ~8.5k
/// tokens/session"` — the pruning line's plain-language phrase, zero parts
/// dropped; it moves with the doctor view, not with the shell.
fn prune_phrase(
    unused: &[optimize_mod::SurfaceRef],
    always_on_heavy: &[optimize_mod::SurfaceRef],
) -> String {
    let mut parts = Vec::new();
    if !unused.is_empty() {
        parts.push(format!(
            "{} installed but never used",
            plural(unused.len(), "surface")
        ));
    }
    if !always_on_heavy.is_empty() {
        let tokens: i64 = always_on_heavy
            .iter()
            .filter_map(|s| s.startup_tokens)
            .sum();
        parts.push(format!(
            "{} loaded every session (~{} tokens each time)",
            plural(always_on_heavy.len(), "heavy file"),
            fmt_tokens(tokens)
        ));
    }
    parts.join(", ")
}

/// View-only (doctor view): the singular/plural phrasing behind `prune_phrase` alone.
fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// The doctor's lines naming the agents behind the subagent figure — "which
/// agent" is the actionable half of it. The top rows are introduced as "most
/// of" the output only when they actually exceed half of it; when the rows
/// are a partial split (`SplitCoverage`), the gap is stated first so the
/// names are not read as the whole bill. `full_split` is the styled command
/// that shows every row. An unavailable split yields nothing: that case is
/// reported on stderr with its refresh hint. Under a drawn window the gap is
/// the two time axes at work, so the sentence names the window instead of the
/// pruned transcripts (`window.is_all()` keeps the full-history wording).
fn agent_lines(
    agents: &[optimize_mod::AgentCost],
    coverage: &crate::core::subagent::SplitCoverage,
    full_split: &str,
    window: TimeRange,
) -> Vec<String> {
    let mut lines = Vec::new();
    let top: Vec<String> = agents
        .iter()
        .take(3)
        .map(|a| {
            format!(
                "{} {} ({} run{})",
                sanitize_cell(a.label()),
                fmt_tokens(a.out_tokens),
                a.runs,
                if a.runs == 1 { "" } else { "s" }
            )
        })
        .collect();
    if top.is_empty() {
        return lines;
    }
    let shown: i64 = agents.iter().take(top.len()).map(|a| a.out_tokens).sum();
    let intro = if coverage.is_partial() {
        if window.is_all() {
            lines.push(format!(
                "Only {} of those tokens ({} of {} runs) have a per-agent split — the rest were \
                 analyzed before runs were extracted and their transcripts are gone.",
                fmt_tokens(coverage.known_tokens),
                coverage.known_runs,
                coverage.total_runs
            ));
        } else {
            lines.push(format!(
                "Only {} of those tokens ({} of {} runs) have a per-agent split — the rest \
                 fall outside the report window.",
                fmt_tokens(coverage.known_tokens),
                coverage.known_runs,
                coverage.total_runs
            ));
        }
        "Among the runs that have one"
    } else if coverage.is_majority(shown) {
        "Most of that subagent output"
    } else {
        "The largest agent types"
    };
    lines.push(format!(
        "{intro}: {}. Full split: {full_split}",
        top.join(", ")
    ));
    // Never truncate silently (reporting honesty, cli.md).
    if agents.len() > top.len() {
        lines.push(format!(
            "… and {} more agent type(s) not shown",
            agents.len() - top.len()
        ));
    }
    lines
}

#[cfg(test)]
fn doctor_agent_lines(
    f: &optimize_mod::Findings,
    full_split: &str,
    window: TimeRange,
) -> Vec<String> {
    agent_lines(&f.agents, &f.agent_split, full_split, window)
}

/// View-only (doctor view): humanize a token count: `6467406` → `6.5M`, `32139` → `32.1k`.
fn fmt_tokens(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

/// View-only (doctor view): shorten an absolute path under the home directory to `~/…` for display.
fn tilde_path(path: &str) -> String {
    shorten_to_tilde(path, home_dir())
}

/// View-only (doctor view, via `tilde_path`): the shortening itself, separated from
/// the environment lookup so it stays pure and testable. A separator must follow the
/// prefix, so `/home/metadata` is not mistaken for something under `/home/me`; either
/// separator counts, so a Windows path shortens against a Windows home.
fn shorten_to_tilde(path: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|home| !home.is_empty()) else {
        return path.to_string();
    };
    // The two sides come from different places — `home` from the environment,
    // `path` from the cwd a transcript recorded — so on Windows they can spell
    // the same directory differently; the OS accepts either. Only the
    // comparison is folded. The suffix is sliced from the original at the same
    // offset, which stays valid because folding swaps one ASCII byte for
    // another, so the display keeps whatever spelling the path really had.
    let fold = |s: &str| s.replace('\\', "/");
    match fold(path).strip_prefix(&fold(home)) {
        Some("") => "~".to_string(),
        Some(rest) if rest.starts_with('/') => format!("~{}", &path[home.len()..]),
        _ => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::subagent::SplitCoverage;

    fn agent(name: &str, runs: i64, out_tokens: i64) -> optimize_mod::AgentCost {
        optimize_mod::AgentCost {
            agent: Some(name.to_string()),
            runs,
            out_tokens,
        }
    }

    fn findings_with_agents(
        sub_tokens: i64,
        sub_agents: i64,
        agents: Vec<optimize_mod::AgentCost>,
    ) -> optimize_mod::Findings {
        optimize_mod::Findings {
            sub_tokens,
            sub_agents,
            agent_split: SplitCoverage::new(
                sub_tokens,
                sub_agents,
                agents.iter().map(|a| (a.runs, a.out_tokens)),
            ),
            agents,
            ..Default::default()
        }
    }

    #[test]
    fn doctor_calls_the_top_rows_most_of_the_output_only_when_they_are() {
        let f = findings_with_agents(
            1_000_000,
            10,
            vec![agent("a", 4, 700_000), agent("b", 6, 300_000)],
        );
        let lines = doctor_agent_lines(&f, "saniwalens usage", TimeRange::ALL);
        assert_eq!(
            lines,
            vec![
                "Most of that subagent output: a 700.0k (4 runs), b 300.0k (6 runs). \
                 Full split: saniwalens usage"
            ]
        );
    }

    #[test]
    fn doctor_does_not_call_a_minority_of_the_output_most_of_it() {
        // A long tail: ten types at a tenth each, so the three shown cover 30%
        // of the output, and "most" would be false even with a complete split.
        let agents: Vec<_> = (0..10)
            .map(|i| agent(&format!("t{i}"), 1, 100_000))
            .collect();
        let f = findings_with_agents(1_000_000, 10, agents);
        let lines = doctor_agent_lines(&f, "saniwalens usage", TimeRange::ALL);
        assert_eq!(
            lines,
            vec![
                "The largest agent types: t0 100.0k (1 run), t1 100.0k (1 run), t2 100.0k \
                 (1 run). Full split: saniwalens usage",
                "… and 7 more agent type(s) not shown",
            ]
        );
    }

    #[test]
    fn doctor_labels_a_partial_split_before_naming_its_agents() {
        // The rows explain 12% of the total: saying "most of that output" here
        // would blame the listed types for tokens no row accounts for.
        let f = findings_with_agents(
            3_093_466,
            375,
            vec![
                agent("general-purpose", 11, 315_663),
                agent("codex:codex-rescue", 14, 62_067),
            ],
        );
        let lines = doctor_agent_lines(&f, "saniwalens usage", TimeRange::ALL);
        assert_eq!(
            lines,
            vec![
                "Only 377.7k of those tokens (25 of 375 runs) have a per-agent split — the \
                 rest were analyzed before runs were extracted and their transcripts are gone.",
                "Among the runs that have one: general-purpose 315.7k (11 runs), \
                 codex:codex-rescue 62.1k (14 runs). Full split: saniwalens usage",
            ]
        );
    }

    #[test]
    fn doctor_labels_a_windowed_partial_split_with_the_window() {
        // Under a drawn window the gap is the straddle — the total reads the
        // session's stamped start, the rows read each run's own epoch — so the
        // doctor names the window instead of the pruned transcripts.
        let f = findings_with_agents(
            3_093_466,
            375,
            vec![
                agent("general-purpose", 11, 315_663),
                agent("codex:codex-rescue", 14, 62_067),
            ],
        );
        let window = TimeRange {
            start: Some(1_790_780_400),
            end: Some(1_791_385_199),
        };
        let lines = doctor_agent_lines(&f, "saniwalens usage", window);
        assert!(
            lines[0].contains("fall outside the report window"),
            "{}",
            lines[0]
        );
        assert!(
            !lines[0].contains("analyzed before runs were extracted"),
            "{}",
            lines[0]
        );
        // Without a window the pruned-transcript wording stays, byte for byte.
        let lines = doctor_agent_lines(&f, "saniwalens usage", TimeRange::ALL);
        assert!(
            lines[0].contains("analyzed before runs were extracted"),
            "{}",
            lines[0]
        );
    }

    #[test]
    fn doctor_names_no_agents_when_the_split_is_unavailable() {
        // The gap is reported on stderr with its refresh hint; there is
        // nothing to list in-band.
        let f = findings_with_agents(3_093_466, 375, vec![]);
        assert!(doctor_agent_lines(&f, "saniwalens usage", TimeRange::ALL).is_empty());
    }

    #[test]
    fn doctor_agent_lines_sanitize_the_agent_label() {
        // The agent type is a raw transcript string (the sidecar's
        // agentType); it must cross the same sanitize boundary as every
        // other prose interpolation, keeping the readable data.
        let f = findings_with_agents(
            40_000,
            1,
            vec![agent(
                "ev\u{1b}[31m\u{202e}il\u{200b}\u{9b}agent\u{7}",
                1,
                40_000,
            )],
        );
        let lines = doctor_agent_lines(&f, "saniwalens usage", TimeRange::ALL);
        assert!(
            lines[0].contains("evilagent"),
            "readable data kept: {}",
            lines[0]
        );
        for line in &lines {
            assert!(
                !line.chars().any(|c| c.is_control()
                    || matches!(c as u32, 0x202a..=0x202e | 0x200b..=0x200f | 0xfeff)),
                "{line:?}"
            );
        }
    }

    #[test]
    fn shorten_to_tilde_replaces_the_home_prefix() {
        assert_eq!(
            shorten_to_tilde("/tmp/example/me/.claude", Some("/tmp/example/me")),
            "~/.claude"
        );
        // Home itself collapses to a bare tilde.
        assert_eq!(
            shorten_to_tilde("/tmp/example/me", Some("/tmp/example/me")),
            "~"
        );
    }

    #[test]
    fn shorten_to_tilde_accepts_a_backslash_separator() {
        assert_eq!(
            shorten_to_tilde(r"C:\example\me\.claude", Some(r"C:\example\me")),
            r"~\.claude"
        );
    }

    #[test]
    fn shorten_to_tilde_matches_a_home_spelled_with_the_other_separator() {
        // Windows takes either separator, and the home comes from the
        // environment while the path comes from a recorded cwd — so the two can
        // disagree on spelling while naming the same directory.
        assert_eq!(
            shorten_to_tilde("C:/example/me/.claude", Some(r"C:\example\me")),
            "~/.claude"
        );
        assert_eq!(
            shorten_to_tilde(r"C:\example\me\.claude", Some("C:/example/me")),
            r"~\.claude"
        );
        // The suffix keeps the spelling the path actually had, not the folded
        // one used for the comparison.
        assert_eq!(
            shorten_to_tilde(r"C:\example\me\a/b\c", Some("C:/example/me")),
            r"~\a/b\c"
        );
    }

    #[test]
    fn shorten_to_tilde_leaves_a_path_outside_home_alone() {
        assert_eq!(
            shorten_to_tilde("/tmp/other", Some("/tmp/example/me")),
            "/tmp/other"
        );
        // A sibling that merely shares the prefix is not under home.
        assert_eq!(
            shorten_to_tilde("/tmp/example/metadata", Some("/tmp/example/me")),
            "/tmp/example/metadata"
        );
    }

    #[test]
    fn shorten_to_tilde_passes_the_path_through_without_a_home() {
        assert_eq!(shorten_to_tilde("/tmp/example/me", None), "/tmp/example/me");
        assert_eq!(
            shorten_to_tilde("/tmp/example/me", Some("")),
            "/tmp/example/me"
        );
    }

    #[test]
    fn build_doctor_payload_empty_store_matches_json_contract() {
        let store = Store::in_memory().unwrap();
        let payload = build_doctor_payload(&store, &ScopeFilter::All, TimeRange::ALL).unwrap();
        assert!(payload.global.is_some());
        assert!(payload.projects.is_empty());
        assert_eq!(payload.window, None);

        let value = serde_json::to_value(&payload).unwrap();
        let obj = value.as_object().unwrap();
        assert!(obj.contains_key("global"));
        assert!(obj.contains_key("projects"));
        assert!(!obj.contains_key("window"));
        assert!(!obj["global"].as_object().unwrap().contains_key("projects"));
    }

    #[test]
    fn build_doctor_payload_respects_scope_and_bounded_window() {
        use crate::core::span::{SessionStart, Source, Span};
        use crate::core::subagent::SubagentRun;
        use crate::core::surface::{LoadMode, Scope, Surface};
        use crate::store::{IngestBatch, SessionMeta};

        let mut store = Store::in_memory().unwrap();
        store
            .replace_surfaces(&[Surface {
                kind: "skill".to_string(),
                id: "idle-skill".to_string(),
                scope: Scope::Global,
                config_path: "/tmp/skills/idle-skill/SKILL.md".to_string(),
                static_tokens: Some(500),
                startup_tokens: Some(100),
                load_mode: LoadMode::OnDemand,
                paths: vec![],
                description: Some("idle skill".to_string()),
            }])
            .unwrap();
        let start_ms = 1_700_000_000_000;
        let meta = SessionMeta {
            id: "s1".to_string(),
            project: "demo".to_string(),
            slug: "demo".to_string(),
            root: String::new(),
            source_path: "/tmp/s1.jsonl".to_string(),
            sub_tokens: 500,
            sub_agent_count: 1,
            start: Some(SessionStart {
                timestamp_ms: start_ms,
                ctx: 12_000,
            }),
        };
        let span = Span {
            skill: "used-skill".to_string(),
            source: Source::Slash,
            started_epoch_ms: start_ms + 100_000,
            duration_sec: 2.0,
            out_tokens: 300,
            ctx_growth: 5,
            ctx_start: 0,
            ctx_peak: 5,
            model: None,
            is_trailing: false,
            spawns: vec![],
            sub_tokens: 0,
            sub_agent_count: 0,
            sub_tokens_estimated: false,
        };
        store
            .ingest(
                IngestBatch::new(&meta, &[span], &[])
                    .tool_errors(&[(start_ms + 100_000, "timeout", "t", "Bash", "sleep 9")])
                    .subagent_runs(&[SubagentRun {
                        agent: Some("Explore".to_string()),
                        agent_id: "Explore-1".to_string(),
                        run_path: "/tmp/sub.jsonl".to_string(),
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
        let all_payload = build_doctor_payload(&store, &ScopeFilter::All, window).unwrap();
        assert!(all_payload.global.is_some());
        assert_eq!(all_payload.projects.len(), 1);
        assert_eq!(all_payload.projects[0].project, "demo");
        assert!(all_payload.window.is_some());

        let all_json = serde_json::to_value(&all_payload).unwrap();
        let findings = crate::cli::collect_findings(&store, window).unwrap();
        let mut expected_global = serde_json::to_value(&findings).unwrap();
        expected_global.as_object_mut().unwrap().remove("projects");
        assert_eq!(all_json["global"], expected_global);
        assert!(all_json["window"]["since"].is_string());
        assert!(all_json["window"]["until"].is_string());

        let project_only = build_doctor_payload(
            &store,
            &ScopeFilter::Project(Some("demo".to_string())),
            TimeRange::ALL,
        )
        .unwrap();
        assert!(project_only.global.is_none());
        assert_eq!(project_only.projects.len(), 1);
        let project_json = serde_json::to_value(&project_only).unwrap();
        assert_eq!(project_json["global"], serde_json::Value::Null);
        assert!(!project_json.as_object().unwrap().contains_key("window"));

        let global_only =
            build_doctor_payload(&store, &ScopeFilter::Global, TimeRange::ALL).unwrap();
        assert!(global_only.global.is_some());
        assert!(global_only.projects.is_empty());
    }
}
