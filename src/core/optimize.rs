//! Compose the optimization briefing: turn the analysis findings into the
//! prompt that seeds an interactive `claude` session. This is the AI-proposal
//! layer's pure half — it knows nothing about the store or the process launch,
//! only how to render findings into a prompt. Keeping it pure makes both the
//! prescribed instructions and the briefing format directly testable.

use crate::core::friction::ErrorCategory;
use crate::core::scope::ScopeFilter;
use crate::core::subagent::SplitCoverage;

/// The complete analysis the briefing renders — every view's detail as owned
/// data, so the seeded session has the full picture in hand and need not re-run
/// the tool. Findings are pre-routed to the config layer that owns each fix
/// (`core::scope`): the flat fields are the **global** picture, `projects`
/// holds each project's own findings. The renderer stays pure and testable.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Findings {
    pub main_out: i64,
    pub sub_tokens: i64,
    pub sub_agents: i64,
    /// The subagent total broken out per agent type, costliest first — which
    /// agent configurations that total actually paid for.
    pub agents: Vec<AgentCost>,
    /// How much of `sub_tokens` / `sub_agents` the `agents` rows account for.
    /// Sessions whose transcripts were pruned before their runs were extracted
    /// keep their totals but never get rows, so the rows can be a partial
    /// breakdown — and must be labeled as one wherever they are shown.
    pub agent_split: SplitCoverage,
    /// Empirical always-on floor; 0 means unknown (section omitted).
    pub floor: i64,
    /// Global always-on config tokens (project config is per-project).
    pub config_tokens: i64,
    /// Friction no single project owns (spread across projects) — a
    /// cross-project habit whose fix belongs in global config.
    pub friction_global: Vec<FrictionCat>,
    /// Unsandboxed retries no single project owns; `None` when there are none.
    pub unsandboxed_retries: Option<RetryLine>,
    /// `cd` as a percentage of Bash calls, if any Bash calls were seen.
    pub cd_pct: Option<i64>,
    /// Top Bash leading words by frequency.
    pub top_commands: Vec<(String, i64)>,
    /// Most-edited files (hotspots) by edit count.
    pub hotspots: Vec<(String, i64)>,
    /// Global-scope surfaces installed but never used in the window.
    pub unused: Vec<SurfaceRef>,
    /// Global-scope always-on surfaces heavy enough to be worth slimming.
    pub always_on_heavy: Vec<SurfaceRef>,
    /// Prompt-mix shares, if any prompts were classified.
    pub steer_pct: Option<i64>,
    pub correct_pct: Option<i64>,
    /// Per-project findings, busiest first.
    pub projects: Vec<ProjectFindings>,
}

/// One project's own findings: the friction it owns (strict-majority routing,
/// `core::scope`), where the work got stuck, and its project-scoped config
/// wedges — everything whose fix belongs in that project's config.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ProjectFindings {
    pub project: String,
    /// The project's real root directory (empty when no session recorded one)
    /// — far more readable than the folded slug, and what the fix session
    /// actually opens.
    pub root: String,
    pub friction: Vec<FrictionCat>,
    pub thrash: Vec<ThrashLine>,
    pub check_loops: Vec<CheckLoopLine>,
    /// Retries this project owns (strict-majority routing); `None` otherwise.
    pub unsandboxed_retries: Option<RetryLine>,
    pub unused: Vec<SurfaceRef>,
    pub always_on_heavy: Vec<SurfaceRef>,
}

impl ProjectFindings {
    pub fn total_friction(&self) -> i64 {
        self.friction.iter().map(|c| c.count).sum()
    }
}

/// One failure category: its count, how many projects it spreads across (1 for
/// a project-owned category), the split across the tools that produced it (so
/// file friction is told apart from, say, a Playwright locator miss), and a few
/// concrete example excerpts (the actual failing paths/files) — enough that the
/// fix is obvious from the briefing alone.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FrictionCat {
    pub label: String,
    pub count: i64,
    /// How many projects the count spreads across (1 when project-owned).
    pub projects: usize,
    pub by_tool: Vec<(String, i64)>,
    pub examples: Vec<String>,
}

/// One agent type's share of the subagent bill: how often it ran and what its
/// runs wrote. `agent` is the type's name, or `None` for runs whose type the
/// transcript did not record.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AgentCost {
    pub agent: Option<String>,
    pub runs: i64,
    pub out_tokens: i64,
}

impl AgentCost {
    /// The name to print — never a blank cell for an unrecorded type.
    pub fn label(&self) -> &str {
        self.agent.as_deref().unwrap_or("(unknown)")
    }
}

/// A configuration surface referenced in the config sections. The two costs are
/// kept apart because they answer different questions: `startup_tokens` is what
/// removing the surface actually reclaims from every session, `on_demand_tokens`
/// is what its body costs when it is invoked. Collapsing them into one figure
/// made an unused skill's body read as a startup saving (`docs/specs/surfaces.md`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SurfaceRef {
    pub kind: String,
    pub id: String,
    /// Tokens added to every session's startup context; `None` when unknown
    /// (an MCP server's tool schema, weighable only at runtime).
    pub startup_tokens: Option<i64>,
    /// Tokens paid when the body is loaded; `None` for a surface with no body
    /// beyond what startup already pays.
    pub on_demand_tokens: Option<i64>,
}

/// A thrash burst — a file re-edited many times in a short window.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ThrashLine {
    pub file: String,
    pub edits: u32,
    pub span_secs: i64,
}

/// One check that kept failing fix round after fix round in one session.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CheckLoopLine {
    pub check: String,
    pub rounds: u32,
    pub failures: u32,
    pub resolved: bool,
}

/// Bash runs retried with the sandbox disabled right after a sandboxed
/// failure, and how many of those followed a sandbox refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct RetryLine {
    pub total: i64,
    pub after_sandbox_denial: i64,
}

impl RetryLine {
    fn render(self) -> String {
        format!(
            "- {} Bash runs retried with the sandbox disabled after a sandboxed failure \
             ({} after a sandbox refusal)\n",
            self.total, self.after_sandbox_denial
        )
    }
}

/// The prescribed instructions prepended to every briefing. This is the role
/// and method the seeded `claude` session adopts: an optimization advisor that
/// investigates the findings to a conclusion *on its own* — drilling in with the
/// tool and reading the actual config — rather than handing the analysis back to
/// the user, and pauses only to get the concrete fix-plan approved before editing.
pub const INSTRUCTIONS: &str = "\
You are acting as a Claude Code optimization advisor. The user ran `cclens`, \
a tool that analyzed their Claude Code session transcripts and configuration to find \
where time, tokens, and effort are wasted. Its headline findings are below. Your job is \
to investigate them to a conclusion and propose concrete fixes — not to hand the analysis \
back to the user.

Reading the data — caveats:
- The briefing routes every finding to the config layer that owns the fix: the global \
sections are cross-project signals (fix them in ~/.claude), and each per-project section \
is that project's own (fix it in that project's .claude / CLAUDE.md, never globally).
- Counts are usage signals for ranking, not a billing ledger. Token figures are \
output-token sums and estimates; static config costs are token estimates, not measured \
runtime cost.
- \"Fixable friction\" is recurring tool failures during the actual work. This is usually \
where the real cost is — far more than the size of the config.
- \"Always-on context\" is what every session loads before any work starts. Most of it \
(the system prompt, built-in tools, MCP schemas) cannot be trimmed from files; only the \
\"your config\" portion is yours to slim.

Investigate autonomously — this is your work, not the user's:
- Do NOT ask the user which area to start with, and do NOT ask them to run commands or \
gather data. Drive the investigation yourself, end to end.
- The briefing below is the headline analysis. For ANY deeper slice — the full list of \
failing paths, a worktree-vs-main split, counts grouped however you like — query the \
analyzed store with `cclens sql`. cclens has already extracted every session \
into a SQLite store; querying it is the tool's job, so do NOT re-parse the raw \
~/.claude/projects transcripts in Python — that reinvents what cclens is. Examples:
    cclens sql \"SELECT category, tool, COUNT(*) n FROM tool_errors GROUP BY 1,2 ORDER BY n DESC\"
    cclens sql \"SELECT target, COUNT(*) n FROM tool_errors WHERE category='edit-precondition' AND target<>'' GROUP BY target ORDER BY n DESC\"
    echo \"SELECT excerpt FROM tool_errors WHERE category='path-not-found'\" | cclens sql
  If `cclens` is not on your PATH — e.g. this session was started via \
`nix run github:lambdalisue/cclens` — run it through Nix wherever these instructions say \
`cclens`, with the same subcommands and flags: \
`nix run github:lambdalisue/cclens -- sql --db <path> \"SELECT …\"`.
  Re-running `cclens analyze` is unnecessary — the store is already current. Schema crib:
    - tool_errors(session_id, project, category, excerpt, tool, target, started_epoch): one row \
per failed tool call. `category` = friction class, `excerpt` = the actual error text (carries \
the failing path/file — including any worktree segment like `/.wt/` or \
`/.claude/worktrees/`, so a worktree-vs-main split is a `WHERE excerpt LIKE …` away), `tool` = the tool that produced it, `target` = the \
file_path it edited or command it ran (use this when the error text omits the path, e.g. \
edit-precondition's \"File has not been read yet\"). `project` = the session's cwd slug.
    - subagent_runs(session_id, agent, spawn_depth, model, out_tokens, run_path, …): one row per \
subagent execution. `agent` = the agent type that ran (NULL when the transcript did not record \
it), `out_tokens` = what that run wrote, `spawn_depth` = 1 for a main-thread spawn and 2+ for an \
agent spawned by an agent. Group by `agent` to see which agent configurations the subagent bill \
paid for. To reach the main-thread spawn a run came from, join \
`events.target = subagent_runs.root_tool_use_id` — that works at every depth, because a nested \
run's own `tool_use_id` names a call inside its parent subagent's transcript, which has no \
`events` row at all (only main transcripts produce events). Joining on `tool_use_id` therefore \
silently drops every nested run.
    - sessions(id, project, slug, source_path, started_at, …) and events(session_id, kind, \
surface_id, source, model, started_epoch, …) hold everything else (run `cclens sql \
\"SELECT sql FROM sqlite_master\"` to see all of it). Confirm an encoding by sampling the \
data before relying on it.
- The store cannot hold the config itself, so still open the actual CLAUDE.md, rules, hooks, \
skills, and settings to pin down each root cause. Keep going until you can name the cause and \
the fix — never stop at \"this category is high.\"

Reach concrete conclusions:
1. Prioritize fixing work friction over shrinking config — stopping a recurring failure \
(e.g. adding a file map to a project's CLAUDE.md to end path-not-found errors) saves more \
than deleting an unused skill.
2. Respect the briefing's routing: a project section's finding is fixed in that project's \
config, a global section's in ~/.claude — do not promote a one-project fix to global.
3. Before proposing to delete or disable anything, verify it by inspecting — an \"unused\" \
skill may still be invoked by subagents, or be a deliberate safety net. Confirm it yourself; \
do not punt the check to the user.
4. For each top opportunity, conclude with a specific fix: which file, what change, and the \
effect you expect.
5. Be honest about what the data cannot tell you. If a step is genuinely blocked on a \
judgement only the user can make (a preference, a secret, an external fact), name that one \
decision specifically and keep going on everything else — do not hand the whole analysis back.

Deliver a concrete, prioritized action plan with the specific edits you propose, having done \
the investigation yourself. Apply file changes only after the user approves the plan — that \
approval is the one and only thing you pause for, never direction on what to investigate.";

/// Render the findings as a complete Markdown briefing, restricted to the
/// requested scope: the global picture, each project's own findings, or both
/// (the default). Any section with no data is omitted so the prompt never
/// carries an empty heading.
pub fn render_briefing(f: &Findings, filter: &ScopeFilter) -> String {
    let mut out = String::from("# cclens analysis\n");

    if filter.includes_global() {
        out.push_str("\n## Where tokens go\n");
        out.push_str(&format!("- Main-thread skill output: {}\n", f.main_out));
        out.push_str(&format!(
            "- Subagents: {} ({} agents)\n",
            f.sub_tokens, f.sub_agents
        ));
        // Rows that fall short of the total are labeled before they are listed:
        // read as the whole breakdown, they would pin the entire subagent bill
        // on whichever types happened to be extracted.
        if let Some(note) = f.agent_split.partial_note() {
            out.push_str(&format!("  - {note}\n"));
        }
        // Which agent types that total paid for — the split two agents with
        // similar spawn counts and very different output can only show here.
        for agent in &f.agents {
            out.push_str(&format!(
                "  - {}: {} over {} run(s)\n",
                agent.label(),
                agent.out_tokens,
                agent.runs
            ));
        }

        if f.floor > 0 {
            let residual = (f.floor - f.config_tokens).max(0);
            out.push_str("\n## Always-on context per session\n");
            out.push_str(&format!(
                "~{} tokens — your global config {}; the remaining {} is system + tools + MCP \
                 (not trimmable from files).\n",
                f.floor, f.config_tokens, residual
            ));
        }

        if !f.friction_global.is_empty() {
            out.push_str(
                "\n## Global friction — spread across projects\n\
                 Recurring tool failures no single project owns: a cross-project habit, \
                 so the fix belongs in global config (~/.claude). Counts exclude \
                 non-actionable noise (user stops, infra blips).\n",
            );
            for cat in &f.friction_global {
                render_friction_cat(&mut out, cat, true);
            }
        }

        if let Some(retries) = f.unsandboxed_retries {
            out.push_str(UNSANDBOXED_HEADING);
            out.push_str(&retries.render());
        }

        let has_workflow =
            f.cd_pct.is_some() || !f.top_commands.is_empty() || !f.hotspots.is_empty();
        if has_workflow {
            out.push_str("\n## Workflow\n");
            if let Some(pct) = f.cd_pct {
                out.push_str(&format!("- cd is {pct}% of Bash calls\n"));
            }
            if !f.top_commands.is_empty() {
                out.push_str("\n### Bash command mix (top)\n");
                for (cmd, n) in &f.top_commands {
                    out.push_str(&format!("- {cmd}: {n}\n"));
                }
            }
            if !f.hotspots.is_empty() {
                out.push_str("\n### Most-edited files\n");
                for (file, n) in &f.hotspots {
                    out.push_str(&format!("- {file}: {n}\n"));
                }
            }
        }

        render_config_to_trim(
            &mut out,
            "Global config to trim",
            &f.unused,
            &f.always_on_heavy,
        );

        if let (Some(steer), Some(correct)) = (f.steer_pct, f.correct_pct) {
            out.push_str("\n## Prompting\n");
            out.push_str(&format!("- {steer}% steering, {correct}% corrections\n"));
        }
    }

    for p in &f.projects {
        if !filter.includes_project(&p.project) {
            continue;
        }
        let root = if p.root.is_empty() {
            String::new()
        } else {
            format!(" (root: {})", p.root)
        };
        out.push_str(&format!(
            "\n## Project `{}`{root} — {} failures it owns\n\
             Fix these in this project's own config (.claude/, CLAUDE.md), not globally.\n",
            p.project,
            p.total_friction()
        ));
        for cat in &p.friction {
            render_friction_cat(&mut out, cat, false);
        }
        if !p.thrash.is_empty() {
            out.push_str("\n### Thrash episodes (rapid re-edits to one file)\n");
            for t in &p.thrash {
                out.push_str(&format!(
                    "- {} edited {}x within {}m{}s\n",
                    t.file,
                    t.edits,
                    t.span_secs / 60,
                    t.span_secs % 60
                ));
            }
        }
        if !p.check_loops.is_empty() {
            out.push_str(
                "\n### Checks that kept failing (3+ failed fix rounds after the first failure)\n",
            );
            for c in &p.check_loops {
                out.push_str(&format!(
                    "- `{}` failed {} fix rounds ({} failed runs), {}\n",
                    c.check,
                    c.rounds,
                    c.failures,
                    if c.resolved {
                        "then passed"
                    } else {
                        "never resolved"
                    }
                ));
            }
        }
        if let Some(retries) = p.unsandboxed_retries {
            out.push_str(UNSANDBOXED_HEADING);
            out.push_str(&retries.render());
        }
        render_config_to_trim(
            &mut out,
            "Project config to trim",
            &p.unused,
            &p.always_on_heavy,
        );
    }

    out
}

const UNSANDBOXED_HEADING: &str = "\n### Unsandboxed retries\n\
     The usual workaround for a sandbox refusal; the ones after a refusal are what a \
     sandbox allowlist entry (settings.json `sandbox`) would remove.\n";

fn render_friction_cat(out: &mut String, cat: &FrictionCat, show_spread: bool) {
    let suggestion = ErrorCategory::from_label(&cat.label).suggestion();
    let spread = if show_spread {
        format!(" (across {} projects)", cat.projects)
    } else {
        String::new()
    };
    out.push_str(&format!(
        "- {} × {}{spread} — {}\n",
        cat.count, cat.label, suggestion
    ));
    if !cat.by_tool.is_empty() {
        let split = cat
            .by_tool
            .iter()
            .map(|(tool, n)| format!("{tool} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("    by tool: {split}\n"));
    }
    for example in &cat.examples {
        out.push_str(&format!("    e.g. {example}\n"));
    }
}

fn render_config_to_trim(
    out: &mut String,
    heading: &str,
    unused: &[SurfaceRef],
    always_on_heavy: &[SurfaceRef],
) {
    if unused.is_empty() && always_on_heavy.is_empty() {
        return;
    }
    out.push_str(&format!("\n## {heading}\n"));
    if !unused.is_empty() {
        out.push_str(&format!(
            "\n### Unused surfaces ({}) — installed but never used in the window\n\
             Each line gives what the surface costs at every session start — the only part \
             removing it reclaims — and, where it has a body, what that body costs when \
             invoked, which an unused surface has never paid.\n",
            unused.len()
        ));
        for s in unused {
            out.push_str(&format!("- {}\n", render_surface(s)));
        }
    }
    if !always_on_heavy.is_empty() {
        out.push_str(&format!(
            "\n### Always-on heavy ({}) — loaded every session; slim or make on-demand\n",
            always_on_heavy.len()
        ));
        for s in always_on_heavy {
            out.push_str(&format!("- {}\n", render_surface(s)));
        }
    }
}

/// Render one surface with its cost split, so a body figure can never be read as
/// a startup saving.
fn render_surface(s: &SurfaceRef) -> String {
    let cost = match (s.startup_tokens, s.on_demand_tokens) {
        (Some(startup), Some(body)) => {
            format!("~{startup} tok at startup / {body} tok when invoked")
        }
        (Some(startup), None) => format!("{startup} tok every session"),
        (None, Some(body)) => format!("{body} tok when invoked; startup cost unknown"),
        (None, None) => "loaded every session, size unknown".to_string(),
    };
    format!("{}/{} ({cost})", s.kind, s.id)
}

/// How to reach the analyzed store for `cclens sql` — appended so the
/// `--db` the agent should query is the one this run actually built.
fn store_pointer(db_path: &str) -> String {
    format!(
        "The analyzed store is at `{db_path}`; pass `--db {db_path}` to `cclens sql` \
         (the default store path is used when `--db` is omitted)."
    )
}

/// The task statement a `--scope` run prepends: it pins the session to one
/// config layer so the other's findings are context, not work items.
fn scope_statement(filter: &ScopeFilter) -> Option<String> {
    match filter {
        ScopeFilter::All => None,
        ScopeFilter::Global => Some(
            "THIS RUN'S SCOPE: optimize the GLOBAL configuration (~/.claude) only. \
             The briefing is restricted to global findings; every fix you propose \
             must land in global config."
                .to_string(),
        ),
        ScopeFilter::Project(None) => Some(
            "THIS RUN'S SCOPE: optimize project-local configuration only. Every fix \
             you propose must land in a project's own config (.claude/, CLAUDE.md), \
             never in ~/.claude."
                .to_string(),
        ),
        ScopeFilter::Project(Some(project)) => Some(format!(
            "THIS RUN'S SCOPE: optimize project `{project}`'s configuration only. \
             Every fix you propose must land in that project's own config \
             (.claude/, CLAUDE.md), never in ~/.claude."
        )),
    }
}

fn preamble(db_path: &str, filter: &ScopeFilter) -> String {
    match scope_statement(filter) {
        Some(statement) => format!(
            "{INSTRUCTIONS}\n\n{statement}\n\n{}",
            store_pointer(db_path)
        ),
        None => format!("{INSTRUCTIONS}\n\n{}", store_pointer(db_path)),
    }
}

/// The full prompt with the briefing inline — used for `--print` (so the reader
/// sees everything in one stream) and for tests.
pub fn compose_prompt(f: &Findings, db_path: &str, filter: &ScopeFilter) -> String {
    format!(
        "{}\n\n{}",
        preamble(db_path, filter),
        render_briefing(f, filter)
    )
}

/// The argv prompt for launching `claude`: the prescribed instructions, where to
/// query the store, and a pointer to the briefing file. The briefing — which
/// carries concrete paths and error excerpts that may be sensitive — is written
/// to that file rather than passed on argv (where `ps` would expose it); only
/// this generic, data-free prompt reaches the process table.
pub fn launch_prompt(briefing_path: &str, db_path: &str, filter: &ScopeFilter) -> String {
    format!(
        "{}\n\nThe briefing — the complete analysis — is in the file \
         `{briefing_path}`. Read that file in full before doing anything else, then proceed.",
        preamble(db_path, filter)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn findings() -> Findings {
        Findings {
            main_out: 8_000_000,
            sub_tokens: 1_800_000,
            sub_agents: 300,
            agents: vec![
                AgentCost {
                    agent: Some("general-purpose".to_string()),
                    runs: 220,
                    out_tokens: 1_500_000,
                },
                AgentCost {
                    agent: None,
                    runs: 80,
                    out_tokens: 300_000,
                },
            ],
            agent_split: SplitCoverage::new(1_800_000, 300, [(220, 1_500_000), (80, 300_000)]),
            floor: 35_000,
            config_tokens: 2_000,
            friction_global: vec![FrictionCat {
                label: "blocked-by-hook".to_string(),
                count: 40,
                projects: 5,
                by_tool: vec![("Bash".to_string(), 40)],
                examples: vec!["blocked by enforce-perl.sh".to_string()],
            }],
            unsandboxed_retries: None,
            cd_pct: Some(53),
            top_commands: vec![("cd".to_string(), 200), ("cargo".to_string(), 80)],
            hotspots: vec![("lib.rs".to_string(), 40)],
            unused: vec![
                SurfaceRef {
                    kind: "skill".to_string(),
                    id: "code-review".to_string(),
                    startup_tokens: Some(9),
                    on_demand_tokens: Some(1345),
                },
                SurfaceRef {
                    kind: "mcp_server".to_string(),
                    id: "playwright".to_string(),
                    startup_tokens: None,
                    on_demand_tokens: None,
                },
            ],
            always_on_heavy: vec![SurfaceRef {
                kind: "rule".to_string(),
                id: "git/safety".to_string(),
                startup_tokens: Some(922),
                on_demand_tokens: None,
            }],
            steer_pct: Some(13),
            correct_pct: Some(6),
            projects: vec![ProjectFindings {
                project: "alpha".to_string(),
                root: "/tmp/example/alpha".to_string(),
                friction: vec![
                    FrictionCat {
                        label: "path-not-found".to_string(),
                        count: 92,
                        projects: 1,
                        by_tool: vec![("Read".to_string(), 60), ("Bash".to_string(), 32)],
                        examples: vec!["File does not exist: src/components/Foo.tsx".to_string()],
                    },
                    FrictionCat {
                        label: "timeout".to_string(),
                        count: 12,
                        projects: 1,
                        by_tool: vec![],
                        examples: vec![],
                    },
                ],
                thrash: vec![ThrashLine {
                    file: "SKILL.md".to_string(),
                    edits: 25,
                    span_secs: 460,
                }],
                check_loops: vec![CheckLoopLine {
                    check: "cargo test".to_string(),
                    rounds: 6,
                    failures: 7,
                    resolved: false,
                }],
                unsandboxed_retries: Some(RetryLine {
                    total: 9,
                    after_sandbox_denial: 4,
                }),
                unused: vec![SurfaceRef {
                    kind: "skill".to_string(),
                    id: "deploy".to_string(),
                    startup_tokens: Some(5),
                    on_demand_tokens: Some(500),
                }],
                always_on_heavy: vec![],
            }],
        }
    }

    #[test]
    fn findings_serialize_for_the_json_format() {
        // `summary --format json` emits the routed findings as-is; the shape is
        // the machine contract, so key names must be stable and typed.
        let json = serde_json::to_value(findings()).unwrap();
        assert_eq!(json["main_out"], 8_000_000);
        assert_eq!(json["friction_global"][0]["label"], "blocked-by-hook");
        assert_eq!(json["friction_global"][0]["projects"], 5);
        assert_eq!(json["projects"][0]["project"], "alpha");
        assert_eq!(json["projects"][0]["friction"][0]["count"], 92);
        assert_eq!(json["projects"][0]["thrash"][0]["edits"], 25);
        assert_eq!(json["unused"][0]["startup_tokens"], 9);
        assert_eq!(json["unused"][0]["on_demand_tokens"], 1345);
    }

    #[test]
    fn compose_prepends_instructions_to_the_briefing() {
        let prompt = compose_prompt(&findings(), "/tmp/cc.db", &ScopeFilter::All);
        // The advisor role, the autonomy mandate (investigate without handing
        // the analysis back), the store pointer, and the briefing must all reach
        // the session.
        assert!(prompt.contains("Claude Code optimization advisor"));
        assert!(prompt.contains("Do NOT ask the user which area"));
        assert!(prompt.contains("Apply file changes only after the user approves"));
        assert!(prompt.contains("cclens sql"));
        assert!(prompt.contains("--db /tmp/cc.db"));
        assert!(prompt.contains("# cclens analysis"));
        // The session may have been launched via `nix run` (cclens not on PATH),
        // so the prompt must document the Nix invocation as a substitution rule.
        assert!(prompt.contains("nix run github:lambdalisue/cclens"));
    }

    #[test]
    fn briefing_routes_friction_to_its_owning_layer() {
        let brief = render_briefing(&findings(), &ScopeFilter::All);
        // The spread category is a global finding with its spread named...
        assert!(brief.contains("## Global friction"));
        assert!(brief.contains("40 × blocked-by-hook (across 5 projects)"));
        // ...and the project-owned categories live under the project's heading,
        // which names the real root the fix session will open.
        assert!(
            brief.contains("## Project `alpha` (root: /tmp/example/alpha) — 104 failures it owns")
        );
        assert!(brief.contains("92 × path-not-found"));
        assert!(brief.contains("12 × timeout"));
    }

    #[test]
    fn a_global_scope_briefing_omits_project_sections() {
        let brief = render_briefing(&findings(), &ScopeFilter::Global);
        assert!(brief.contains("## Global friction"));
        assert!(!brief.contains("## Project `alpha`"));
        assert!(!brief.contains("skill/deploy"));
    }

    #[test]
    fn a_project_scope_briefing_carries_only_that_project() {
        let filter = ScopeFilter::Project(Some("alpha".to_string()));
        let brief = render_briefing(&findings(), &filter);
        assert!(brief.contains("## Project `alpha`"));
        // No global sections — the session is pinned to the project layer.
        assert!(!brief.contains("## Global friction"));
        assert!(!brief.contains("## Prompting"));
    }

    #[test]
    fn a_scoped_prompt_states_the_run_scope() {
        let filter = ScopeFilter::Global;
        let prompt = compose_prompt(&findings(), "/tmp/cc.db", &filter);
        assert!(prompt.contains("THIS RUN'S SCOPE: optimize the GLOBAL configuration"));
        let unscoped = compose_prompt(&findings(), "/tmp/cc.db", &ScopeFilter::All);
        assert!(!unscoped.contains("THIS RUN'S SCOPE"));
    }

    #[test]
    fn launch_prompt_points_at_the_file_and_carries_no_briefing_data() {
        let prompt = launch_prompt(
            "/tmp/cclens-briefing-123.md",
            "/tmp/cc.db",
            &ScopeFilter::All,
        );
        // The instructions, the store pointer, and the file pointer must be present...
        assert!(prompt.contains("Claude Code optimization advisor"));
        assert!(prompt.contains("--db /tmp/cc.db"));
        assert!(prompt.contains("/tmp/cclens-briefing-123.md"));
        assert!(prompt.contains("Read that file in full"));
        assert!(prompt.contains("nix run github:lambdalisue/cclens"));
        // ...but none of the analysis (which goes to the file) leaks onto argv.
        assert!(!prompt.contains("# cclens analysis"));
    }

    #[test]
    fn briefing_shows_concrete_error_examples_under_a_category() {
        let brief = render_briefing(&findings(), &ScopeFilter::All);
        // The actual failing path must appear, so the fix is obvious without
        // re-mining the transcripts.
        assert!(brief.contains("e.g. File does not exist: src/components/Foo.tsx"));
    }

    #[test]
    fn briefing_splits_a_category_by_originating_tool() {
        let brief = render_briefing(&findings(), &ScopeFilter::All);
        // The per-tool attribution the agent otherwise re-derives from the raw
        // transcripts must be present.
        assert!(brief.contains("by tool: Read 60, Bash 32"));
    }

    #[test]
    fn briefing_lists_concrete_config_surfaces_not_just_counts() {
        let brief = render_briefing(&findings(), &ScopeFilter::All);
        // An unused skill's body is what it costs *when invoked*; deleting it
        // reclaims only the description. Reporting the body as the trim figure
        // would promise ~1345 tokens of startup context that removal never frees.
        assert!(brief.contains("skill/code-review (~9 tok at startup / 1345 tok when invoked)"));
        // An MCP server's schema is real every-session cost the catalog cannot weigh.
        assert!(brief.contains("mcp_server/playwright (loaded every session, size unknown)"));
        // An always-on file is paid in full at startup, so one figure says it all.
        assert!(brief.contains("rule/git/safety (922 tok every session)"));
        // The project's own wedge sits in the project section.
        assert!(brief.contains("skill/deploy (~5 tok at startup / 500 tok when invoked)"));
    }

    #[test]
    fn the_unused_section_says_what_removal_actually_saves() {
        let brief = render_briefing(&findings(), &ScopeFilter::All);
        assert!(brief.contains("the only part removing it reclaims"));
        // The same list holds an MCP server whose schema *is* loaded every
        // session, so the section must not claim an unused surface is free.
        assert!(brief.contains("mcp_server/playwright (loaded every session"));
        assert!(!brief.contains("already costs nothing"));
    }

    #[test]
    fn briefing_includes_command_mix_and_thrash_detail() {
        let brief = render_briefing(&findings(), &ScopeFilter::All);
        assert!(brief.contains("cd is 53% of Bash calls"));
        assert!(brief.contains("cargo: 80"));
        assert!(brief.contains("SKILL.md edited 25x within 7m40s"));
    }

    #[test]
    fn briefing_names_a_failing_check_loop_and_the_unsandboxed_retries() {
        let brief = render_briefing(&findings(), &ScopeFilter::All);
        assert!(
            brief.contains("- `cargo test` failed 6 fix rounds (7 failed runs), never resolved")
        );
        assert!(brief.contains(
            "- 9 Bash runs retried with the sandbox disabled after a sandboxed failure \
             (4 after a sandbox refusal)"
        ));
    }

    #[test]
    fn briefing_splits_the_subagent_total_by_agent_type() {
        let brief = render_briefing(&findings(), &ScopeFilter::All);
        assert!(brief.contains("- Subagents: 1800000 (300 agents)"));
        assert!(brief.contains("  - general-purpose: 1500000 over 220 run(s)"));
        // A run whose agent type was never recorded is shown as unknown, not
        // dropped — the per-agent rows must still sum to the total.
        assert!(brief.contains("  - (unknown): 300000 over 80 run(s)"));
        // Rows that sum to the total need no coverage caveat.
        assert!(!brief.contains("per-agent split covers"));
    }

    #[test]
    fn briefing_labels_a_partial_agent_split_as_partial() {
        // Sessions analyzed before runs were extracted keep their totals, but
        // their pruned transcripts can never yield rows — so the rows shown
        // explain only a fraction of the total, and the briefing must say so
        // before the advisor blames the listed agent types for all of it.
        let mut f = findings();
        f.sub_tokens = 3_093_466;
        f.sub_agents = 375;
        f.agents = vec![AgentCost {
            agent: Some("general-purpose".to_string()),
            runs: 25,
            out_tokens: 377_730,
        }];
        f.agent_split = SplitCoverage::new(3_093_466, 375, [(25, 377_730)]);
        let brief = render_briefing(&f, &ScopeFilter::All);
        assert!(brief.contains("- Subagents: 3093466 (375 agents)"));
        assert!(brief.contains(
            "  - per-agent split covers 377730 tokens over 25 run(s); the other \
             2715736 tokens over 350 run(s) have no split"
        ));
    }

    #[test]
    fn unknown_floor_omits_the_always_on_section() {
        let mut f = findings();
        f.floor = 0;
        let brief = render_briefing(&f, &ScopeFilter::All);
        assert!(!brief.contains("Always-on context"));
    }

    #[test]
    fn no_workflow_signals_omits_the_workflow_section() {
        let mut f = findings();
        f.cd_pct = None;
        f.top_commands.clear();
        f.hotspots.clear();
        let brief = render_briefing(&f, &ScopeFilter::All);
        assert!(!brief.contains("## Workflow"));
    }
}
