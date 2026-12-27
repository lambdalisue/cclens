# CLI Specification

The CLI is the user's surface onto the stages (`architecture.md`): `analyze`
populates the store, the **views** and `sql` read it, and `optimize` hands the
findings to an interactive `claude` session. This spec defines the command
contract and the reporting model; exact flag spellings live with the
implementation and stay in sync via `.claude/rules/spec-sync.md`.

## `analyze` — populate the store

```
cclens analyze [--projects <dir>] [--config-dir <dir>] [--map-path <from>=<to>]...
               [--db <path>]
```

Reads both Claude Code inputs — session transcripts (default
`~/.claude/projects/`) and live config (default `~/.claude/` plus the relevant
project `.claude/`) — and writes the SQLite store (`storage.md`). That
`~/.claude` root is `$CLAUDE_CONFIG_DIR` whenever that variable names a
non-empty path — an empty value carries no location and is treated as unset —
so cclens follows a config tree the user has relocated instead of reporting on
an empty default. Incremental and idempotent: unchanged transcripts are skipped,
changed ones replaced, the surface catalog rebuilt from current config
(`storage.md`). The verb is `analyze`, not `build` — it analyzes raw input into
facts.

`analyze` reads everything **read-only** and never copies input into the repo or
the store beyond the derived facts (`.claude/rules/session-data-privacy.md`).

A transcript line that is not valid UTF-8 does not abort the run: it is decoded
lossily (`session-format.md`), and the summary appends `N invalid UTF-8 line(s)
in M file(s) decoded lossily` — main and subagent transcripts alike — whenever
N > 0; the JSON summary always carries `invalid_utf8_lines`,
`invalid_utf8_files` and the paths, `invalid_utf8_paths`. A report that
refreshes the store itself appends the same clause to its `store: refreshed
just now (…)` line. Each such file is also named on stderr
(`decoded lossily: <path> (K invalid UTF-8 line(s))`, control characters
escaped) as soon as it is read — whatever the format, and before it is
fingerprinted — so it can be looked at: once fingerprinted, a later `analyze`
skips it and would never mention the repair, so a run that fails afterwards
must already have named it. Only an I/O failure reading a transcript is an
error.

### `--config-dir`, `--map-path` — inputs from somewhere else

The inputs need not be this machine's own: a copy of another machine's, a
backup, a container or WSL tree, transcripts from before a user rename. Where
they came from is not cclens's concern — copying files is a solved problem
(`rsync`, `scp`, Syncthing), and cclens stays a local analysis tool that never
connects anywhere. What it needs is told with two flags:

- `--config-dir <dir>` — the config root to read, the command-line form of
  `$CLAUDE_CONFIG_DIR`. The transcript root defaults to its `projects/`.
- `--map-path FROM=TO` — a recorded path under `FROM` is read from under `TO`
  here. Transcripts record absolute paths as the recording machine spelled
  them — a session's `cwd`, the files it loaded — and a `CLAUDE.md` there names
  its imports the same way. Repeatable; the longest matching `FROM` wins, on
  whole components. `FROM` may be `~`, the recording machine's home, for the
  `~/` imports its `CLAUDE.md` makes. `TO` must be a directory here.

The config root is read from `--config-dir`, but the transcripts name its files
at the recording machine's path (`/home/me/.claude/CLAUDE.md` loaded), so those
loads join only when a rule maps that path onto the same copy — simplest by
copying `.claude` inside the copied home, where the home's rule covers it.

With any rule given, **a recorded path no rule matches is absent** — never
looked up on this machine, where the same spelling names some unrelated file.
That one rule is the boundary: a project root, a loaded file, an absolute or
`~/` import, and a relative import or link that resolves outside every `TO`
and the config root are all treated as gone (`config-format.md`). Windows
paths are matched with separators, drive letter and case normalized, as
Windows itself treats them — the extended `\\?\` and `\\?\UNC\` spellings
included — and the rest of such a path finds the copy's entry whatever its
case, since a copy on a case-sensitive file system holds just one spelling;
POSIX paths as written. `.` and `..` fold before matching and never climb
above the root.

Both are recorded in the store's `meta`, each `TO` and the config root as
an absolute path — under rules the config root is recorded even when it came
from `$CLAUDE_CONFIG_DIR` — so a refresh (below) and a later `analyze` without
them, from whatever directory and environment it runs, read the same inputs: a
store built from a copy is never refreshed from this machine's `~/.claude`. Giving them again replaces
the record; a store whose rules changed re-ingests its transcripts once, since
the loads already stored were mapped by the old rules (`storage.md`). One store
holds one machine's inputs: analyzing another's into it would join that
machine's usage against this one's config, so a store per machine (`--db`)
is the way to compare them.

### `--db` — one store per user, not per directory

Shared by every command. The input is not scoped to the current directory —
`analyze` walks *every* project's transcripts under `~/.claude/projects` — so a
cwd-relative default would contradict the data it holds: it would build a
separate copy of the same cross-project store per directory cclens is invoked
from, and leave a database file inside unrelated Git working trees. The default
is therefore user-level, `${XDG_STATE_HOME:-~/.local/state}/cclens/cclens.db`
(`store_path` in `cli.rs`), with the directory created on demand by
`Store::open` — owner-only, like the store itself (`storage.md`). A non-absolute
`XDG_STATE_HOME` is invalid per the XDG spec and ignored — honoring one would
reintroduce exactly the cwd-relative store this default exists to avoid.

State and not cache (`$XDG_CACHE_HOME`) because the store is not regenerable.
It is built incrementally from the transcripts, but Claude Code prunes those on
its own retention schedule, and the rows already extracted are then the only
surviving record of those sessions — nothing on disk can rebuild them
(`storage.md`). A cache directory is by definition somewhere a cleaner may empty
without asking, which is the one thing this file cannot survive; that the store
migrates in place rather than being discarded on a schema change is the same
premise applied to upgrades. A project-local store stays available by asking for
it — `--db ./cclens.db`.

## Views — read the store

```
cclens <view> [--scope global|project[:<slug>]] [--by <bucket>] [--frozen]
              [--since <when>] [--until <when>]
              [--format table|markdown|json] [--db <path>]
```

Each view is its own top-level command; their queries only read the store, never
raw input. The set is deliberately curated — a view earns a command by carrying
logic a one-line query cannot (a classification, an algorithm, a suggestion). Any
*other* slice is a `sql` query (below), so thin "just count a column" views are
not commands.

### Freshness — reads auto-refresh

A stale store the user cannot notice was a real failure mode, so a read command
**runs the incremental `analyze` stage first by default** — the same composition
`optimize` always had (`architecture.md`). With `ingested_files` skipping
unchanged transcripts (`storage.md`), an up-to-date store costs one stat per
transcript. The refresh reuses the inputs recorded in `meta` (`projects_dir`,
and the `--config-dir` / `--map-path` it was analyzed with), and a missing db
is simply created — "absent db" is an error only for `sql`.
`--frozen` suppresses the refresh and reads the store as-is.

Every read prints a **one-line freshness header on stderr** (stdout stays clean
for pipes): what was refreshed, or — under `--frozen` / `sql` — how old the
store is, with a re-analyze hint once it is older than a day.

### Scope — route each finding to the config layer that owns the fix

"Optimize my global setup" and "optimize this project" are different tasks, and
mixing them lets one busy project drown the global picture. Every finding is
routed (`core::scope`):

- **Config wedges** route by the surface's own scope column (`storage.md`).
- **Friction categories** route by concentration: a strict-majority project owns
  the category (fix in that project's config); a spread category is global (a
  cross-project habit).
- **Thrash** — file bursts and failing-check loops alike — routes to the
  project it happened in — carried on the episode itself, since an episode is
  scoped to one session and therefore to one project (`events.md`); **cd% /
  prompting / token totals** are behavioral, hence global.
- **Unsandboxed retries** route by concentration, like a friction category:
  the fix is a sandbox allowlist entry, which lives in the settings of whichever
  layer the retries concentrate in (a project's `.claude/settings.json`, or the
  global one when they spread).

`--scope` narrows a report to one layer: `global`, `project` (all projects), or
`project:<slug>` (one). `doctor`, the optimize briefing, and (by default) the
scoped views show **both layers split into sections** rather than a merged
ranking.

### Time window — measure one period

After a config change the question is what the sessions *since* it still suffer,
and an all-time report buries that under the history the change was meant to fix.
`effect` does not answer it: it compares friction rates around each surface's own
last change, not one period across every report. So `doctor`, `failures`, `stuck`,
`waste`, `usage`, `cache`, `hooks`, `rules` and `prompts` take `--since <when>`
and `--until <when>`. The store is not re-analyzed; the window selects from the
rows it already holds (`storage.md` "Reading a time window").

A window selects **sessions, by when each started** (`sessions.started_at`), and
a selected session counts whole — the attribution time buckets use, too. With
`usage --by day`, a session that began just before `--until` can therefore show
work in a bucket after it. A session with no recorded start cannot be placed in
time, so it is in no window.

`<when>` is one of (`core::window`):

- a date, `2026-01-31` — the **whole day**, at either end: `--since` starts with
  it and `--until` includes it, so one date given to both selects that day;
- a datetime, `2026-01-31T09:00[:00]`, exact at either end: `--since` includes a
  session that started on it, `--until` does not;
- an age, `14d`, `12h` or `2w`, counted back from now.

A date, and a datetime without a zone, are in the presentation timezone (JST, as
for time bucketing below), so `--since 2026-01-31` begins where the
`--by day` bucket `2026-01-31` does. `Z` or an offset names another zone. There
is no minute or month age, because `m` would read as either, and no fraction of a
second, because the window is held in whole seconds. A value that cannot
be read, or a `--since` not earlier than `--until`, is an error before anything
is refreshed.

A windowed report always says so: a stderr line gives the span and how many of
the store's sessions it covers, `doctor` repeats the span in its heading and the
flags in every follow-up command it names, and JSON carries a `window` object
(`since`, `until`, `sessions`, `total_sessions`, `undated_sessions`). Without the
flags the output is unchanged and has no `window` key.

What a window does **not** move is the catalog: installed config, its weights and
the hooks' matchers are today's, whatever period is asked for. The one weight that
does move is an MCP server's: it is not in the config but measured from sessions
(`config-format.md`), so under a window it is the latest measurement in it, and
unknown when no session there recorded one. Config that no
session in the window could have loaded is left out of `waste` and of `doctor`'s
pruning section, and both name the projects that affects
(`projects_without_sessions` in JSON); `doctor` then does not call an empty list
"looking good" — see `surfaces.md` "Wedges under a time
window".

| View | Answers |
| --- | --- |
| `doctor` | The entry point: a one-screen health check **written for someone who has never seen cclens's vocabulary** — every item says what happened, why it costs, and what to do. Sections: `WHAT TO FIX FIRST` (recurring problems as a prioritized to-do list, each routed to the owning config layer with the follow-up command — including a surface that broke the prompt cache in several sessions, weighed by the tokens it re-wrote rather than its break count, since one break re-pays a whole prompt), `COST` (the session-start context and output totals in plain words, humanized units, naming the agent types behind the subagent figure — and, when the named rows cover only part of that figure, saying so first; see *Reporting honesty*; and one prompt-cache line — hit rate and the tokens rebuilt by breaks, naming the leading cause), `CONFIG WORTH PRUNING` (dead or heavy config per owner), `LOOKS HEALTHY` (what explicitly needs no action). `--scope` narrows to one layer; the text form leads with actions, never a stats dump. |
| `inventory` | The catalog×usage join per surface **row** (scope and owning project shown; usage attributed under per-project shadowing — `surfaces.md`): startup cost, static cost, load mode, usage. `--scope` filters to one layer; orphaned usage (no scope to filter on) appears in the unfiltered view only. |
| `usage` | Skill event rollups: per skill, or per time bucket (`--by`) — frequency, tokens, `ctx_growth`, duration. Leads with a token-destination line (main-thread skill output vs subagent total) so the reader sees where tokens actually go before the table, then splits the subagent half **per agent type** (runs and output tokens, costliest first) — the aggregate is usually the larger number and the split is the part that can be acted on. JSON carries the split's coverage as `agent_split` in every state. In text, a partial split prints its covered and uncovered figures between the total and the table, an unavailable split (no rows at all) is warned on stderr, and rows that cover the total need no note (see *Reporting honesty*). A section with no rows is omitted rather than rendered as bare headers. |
| `waste` | Just the flagged opportunities (unused, costly+rare, always-on heavy, never-fires rule, effectively always-on rule, …) with their evidence and owning scope; `--scope` filters to one layer. |
| `rules` | Every catalogued rule (and `CLAUDE.md`) with its load history (`surfaces.md` "Rule loads"): load mode, loads, sessions loaded in **out of the observed sessions** it is measured against, tokens paid (static weight × loads), last loaded, and a status — `NEVER LOADED`, `ALWAYS LOADED` (a conditional rule paid in nearly every session), or `unmeasured` when too few observed sessions back a verdict. Conditional rules sort first, since only they can be flagged. The observed-session count is printed on every row because it is the gate: a store whose transcripts predate load records shows every rule unmeasured, never unloaded. `--scope` filters to one layer. |
| `overhead` | Reconcile the empirical always-on floor (the leanest observed **session start**, not the context a skill happened to run at — `surfaces.md`) against the readable always-on config; the residual is the system prompt + built-in tools + MCP schemas. Where the latest session recorded its request shape, the residual is **decomposed** (`surfaces.md` "Decomposing the residual"): system prompt, built-in tools, MCP eager tools, deferred tool listing, MCP instructions, then a per-MCP-server table of measured startup cost and calls, and the eager↔deferred wedges (defer candidates, eager candidates) with their session and call/load evidence. Without a recorded shape the decomposition is reported as unavailable, not as zeros. The per-project table carries the session count behind each floor, because the floor is a minimum over observations and a project with few sessions may never have caught a fresh one. Reports the metric as unavailable when no session start was observed at all. JSON adds `decomposition`, `mcp_servers` and `tool_wedges`. |
| `prompts` | How the user steers the session: the mix of steer / correct / question / instruct prompts (`core::prompt`, lexical heuristics), with a verdict — heavy steering suggests more autonomy, frequent correction suggests clearer upfront specs. This is a behavioral signal, not a config metric; embeddings showed prompt *topics* do not map to reusable skills, so the value is in *how* you prompt, not *what about*. |
| `failures` | Where the work stumbles: recurring tool failures by category (`core::friction` — edit-precondition, path-not-found, blocked-by-hook, …), ranked, each with what it suggests fixing and the originating-tool split. This analyses the *work*, not the config — where the real cost is. The classifier separates fixable friction from non-actionable noise (cancelled, transient). `--scope` follows the routing above: `global` = spread categories, `project` = each project's majority-owned categories, `project:<slug>` = everything in that one project (this subsumes the old `--project` flag). Denials are categorised from the transcript's own denial marker, a network refusal from the harness's `<sandbox_violations>` block (`sandbox-network`); everything else by lexical heuristics — including `sandbox-write`, read from the OS's `EPERM` wording and so labelled lower-confidence. Below the table, the **unsandboxed retries** in scope — Bash runs repeated with the sandbox disabled right after a sandboxed failure (`events.md`) — with the subset that followed a sandbox-classified failure, the part an allowlist entry removes; JSON carries both as `unsandboxed_retries`. |
| `cache` | How well the prompt cache held (`core::cache`, `events.md`): the hit rate over main-thread requests, the 1h share of cache writes, and the tokens rebuilt after the cache broke — then the breaks **by cause** and **by surface** (the MCP servers and tools whose arrival mid-session changed the tool list, with how many sessions each broke). `--by session \| project \| year \| month \| week \| day \| hour` (default `project`) picks the rows of the main table. Money is shown only as Claude Code reported it (`session_costs`): the reported total over the sessions that carry one, with that session count beside it — never a figure derived from a price table, and never zero for a session that reported nothing. |
| `hooks` | What each configured hook costs and catches (`core::hook`, `events.md` "Hook runs"): its uses (the triggers its matcher selected — an estimate against today's config, `surfaces.md`), blocks and block rate, its own errors, the measured wall-clock tax (total / p50 / p95, with how many runs measured one), the context it injected — a prompt- or session-start hook's injection is labelled per prompt / per session as the standing cost it is — and what its blocks cost (mean retry calls until the same tool passed, and how many were never resolved; a heuristic, labelled so). A hook whose matcher never matched is flagged `NEVER MATCHED`, and a prompt- or session-start hook that injected context `STANDING CONTEXT`. Traces no single catalogued hook claims are listed apart: `UNATTRIBUTED` when Claude Code recorded no command and several of the user's hooks qualify, `ORPHANED` when none does (`surfaces.md`). This is not `failures`' `blocked-by-hook`, which counts the agent's blocked calls by category: `hooks` is per hook, and includes the hooks that never block. `--scope` filters catalogued rows as `inventory` does. |
| `stuck` | Where Claude got stuck and kept retrying, from two sides (`core::thrash`). **Files**: bursts of rapid re-edits to one file by one session (N+ edits within a few minutes) — isolated from healthy spread-out editing, an algorithmic signal a flat edit count cannot give; observed: a file edited 25× in under 8 minutes. **Checks**: one test/build/lint check still failing after 3+ fix rounds in one session (4+ failing runs, edits in between) (`events.md`), with whether it was resolved — the point the "three rounds, then ask" rule says to stop. Each table carries the project; `--format json` adds the session id and full path (`episodes`) or check key and run counts (`checks`), which is what makes an episode investigable. A section with no episodes is omitted. |
| `effect` | Did a config change reduce the friction it was written for? Per surface (rules by default; `--kind <kind>` or `all`), the friction-category rates in the sessions before vs after its last change (`core::effect`, `surfaces.md` "Before / after a config change"): counts, sessions, per-session and per-100-tool-call rates, and a verdict (`improved` / `unclear` / `no-improvement` / `no-signal` / `too-few`). A surface that declares `cclens-targets:` shows only those categories, and a `no-improvement` on one is flagged — as a candidate to replace the rule with a hook, or, for `blocked-by-hook`, as a rule that is not preventing what its hook already blocks; an undeclared one shows every actionable category that occurred and is never flagged. Each block states the windows compared, where the date came from (`git` / `uncommitted` / `mtime`), and the confounders it can see — the window session counts and the other surfaces changed inside the same span — and the footnote says plainly that before/after is not causation. `--window <days>` (default 28) sets the longest span per side. |

### Output formats — human vs machine

Every command has both a human form and a machine form, strictly separated:

- **Human** (default `table`, plus `--format markdown` for pasting into
  notes/PRs; `doctor` and `analyze` have their own text layouts instead of
  markdown). The output must explain itself: every table opens with a dimmed
  **framing block** saying what the view shows and how to read it (table
  format only — markdown stays a bare table), headers are words rather than
  abbreviations, and interpretation notes are dimmed footnotes. ANSI styling —
  headings, dimmed context, highlighted counts and staleness warnings — turns
  on only when stdout (stderr for the freshness line) is a terminal,
  `NO_COLOR` is unset, and `TERM` is not `dumb`; pipes and captures always get
  plain bytes. Styling is applied after column padding so it never skews table
  alignment.
- **Machine** (`--format json`, on every command): a typed JSON document alone
  on stdout — SQLite integers/reals/NULLs stay JSON numbers/null
  (`Store::query_json`), `doctor` emits the routed findings structure
  (`core::optimize::Findings`, `projects` filtered by `--scope`), and each view
  emits its rows as named objects. All freshness/refresh chatter goes to
  **stderr** (see above), so `cclens <cmd> --format json | jq` needs no
  filtering. Human-only footnotes (row counts, heuristic caveats) are either
  folded into the JSON (`total`, …) or dropped, never mixed into it.

Slices not covered here — the Bash command mix, the most-edited files, an error
category broken down any way — are a `sql` one-liner; those once had thin
`commands`/`hotspots` views, dropped once `sql` existed.

## Time bucketing

`--by` groups by `year | month | week | day | hour`. Because the store keeps UTC
(`storage.md`), bucketing converts to `--tz` first (**default JST**) so day/hour
buckets mean the user's local day/hour — bucketing UTC would smear a local day
across two buckets.

A span is assigned **whole to its start-time bucket**; its cost is not split
across boundaries. This is correct for coarse buckets (year/month) and for
counting, but **distorts fine buckets** for long spans: a `loop` span lasting
hours (observed ~10,000s) lands entirely in one hour even though its work spanned
many. So at `--by hour` / `--by day`, the report **flags long and trailing spans**
(`events.is_trailing`, and a duration threshold) rather than letting them build a
silent spike. Duration-weighted distribution is a later option; v1 assigns to the
start bucket and is honest about the limitation.

## Reporting honesty

The report never hides an approximation; it labels it (these mirror the metric
caveats in `events.md` / `surfaces.md`):

- `sub_tokens_estimated` rows are marked so estimated subagent cost is not read
  as exact.
- Trailing spans (closed only by session end) are marked; their duration is a
  lower bound.
- Surfaces with unknown `static_tokens` (e.g. `mcp_tool` without an available
  schema) are marked unknown, never reported as zero cost.
- A surface's startup cost and its on-demand body cost are shown as two figures,
  never one (`surfaces.md`): a skill's body is what invoking it costs, so
  printing it alone under a "what to trim" heading reads as a startup saving the
  deletion never delivers.
- "Unused" always carries the window it was evaluated over, so it is not mistaken
  for "never installed" — with `--since` / `--until`, "unused", "never loaded" and
  `NEVER MATCHED` all mean *in that window*.
- "Never loaded" always carries its observed-session count, and is not printed
  at all below the minimum — the load signal is younger than many stores, and a
  rule whose sessions could not have recorded a load is unmeasured, not idle.
- A subagent run whose agent type was never recorded is shown as `(unknown)`,
  never merged into a named type and never dropped — the per-agent rows must
  keep summing to the subagent total the same report prints above them, for
  every run that could be extracted (the two cases below cover the runs that
  could not).
- When they *cannot* sum to it — a store predating the per-agent split, read
  with `--frozen` so the refresh that would fill it never ran — the report says
  so on stderr instead of letting an absent breakdown pass for a zero one
  (`storage.md`'s report-the-gap contract). It rides with the freshness line
  rather than in the table, so piped stdout and `--format json` stay clean.
- When they sum to only *part* of it — sessions analyzed before runs were
  extracted keep their totals (`storage.md`: the store outlives its inputs), but
  once Claude Code has pruned their transcripts no refresh can ever produce their
  rows — the rows are labeled a **partial split** in-band, beside the numbers
  they qualify, because this is a property of the data and not a staleness a
  refresh could cure: `usage` prints the covered and uncovered figures between
  the total and the table, `doctor` states the gap before naming any agent, the
  briefing does the same under its subagent line, and JSON carries the
  reconciliation as `agent_split` (`core::subagent::SplitCoverage`). `doctor`
  introduces its top rows as "most of" the subagent output only when they
  exceed half of the total — a long tail, or a partial split, gets a wording
  that claims no more than the rows show.

Meta-skills are not nested (`events.md`): a driver and the skills it ran are
each their own span, so a child's cost lands on the child and no figure is
silently double-counted.

When **several caveats apply to one row** — e.g. a long `loop` span that is
trailing, holds equally-split subagent tokens, and is bucketed whole into one
hour — the row is marked **low-confidence overall**, not merely tagged three
times. Stacked approximations compound into exactly the kind of time-concentrated
spike a reader over-trusts; one combined flag says "read this number loosely".

## `sql` — query the store directly

```
cclens sql [<query>] [--format table|markdown|json] [--db <path>]
```

`sql` is the one read that never auto-refreshes — it opens the store strictly
read-only, so an ad-hoc query is reproducible and can never mutate anything.
It prints the freshness header (store age) on stderr instead, so a stale read
is at least visible.

The store's own query surface: run an arbitrary read query and print the result.
The query is the argument, or — when omitted — read from **stdin**, so both
`cclens sql "SELECT …"` and `echo "SELECT …" | cclens sql` work (stdin
sidesteps shell quoting for complex queries). This exists because the tool is a
*session-analysis* tool: anyone wanting a slice the fixed views do not cover —
notably the `optimize` session chasing a root cause — should query the analyzed
store, not re-parse the raw transcripts. The store is opened **read-only** so an
ad-hoc query can never mutate the derived data, and an absent db is an error
(run `analyze` first), not a silently-created empty one. One invocation runs
**one statement**: text holding a second one is an error, not a result for the
first alone.

A `tool_errors` view (`storage.md`) names the friction columns that are
otherwise overloaded onto generic event columns (`category`, `excerpt`, `tool`,
`target`, `project`), so a friction query reads cleanly without knowing the
encoding — e.g. `SELECT target, COUNT(*) FROM tool_errors WHERE
category='edit-precondition' GROUP BY target` answers "which files keep failing
to edit", which the error text alone cannot. `SELECT sql FROM sqlite_master`
lists the full schema.

## `optimize` — act on the findings with an interactive `claude` session

```
cclens optimize [--projects <dir>] [--db <path>] [--scope global|project[:<slug>]]
                [--frozen] [--print]
```

The AI-proposal consumer (`architecture.md`): rather than emit static
"recommendations" the tool cannot safely act on, `optimize` analyzes (unless
`--frozen`, the same flag the views use), composes the findings with a prescribed advisor prompt, and
launches `claude` seeded with it — so the user optimizes *interactively*, with an
agent that can read their config and apply edits on agreement. The prompt makes
the session **investigate autonomously to a conclusion**: it pins down each root
cause and proposes a concrete fix, rather than handing the analysis back with a
"which area do you want to start with?". It prioritises work friction over config
size, verifies before recommending removal (an "unused" skill may be invoked by
subagents) by inspecting rather than asking, and pauses for exactly one thing —
approval of the concrete fix-plan before any file is edited. A store
analyzed through `--map-path` rules is refused, even `--frozen` (the store's
record alone decides, so a frozen run resolves no inputs): its findings are about another
machine's config, and the session would propose edits to this one's. This "drive to a
plan, gate only on applying it" shape is the design; if it changes, update
`INSTRUCTIONS` in `core::optimize` and this paragraph together.

Crucially the briefing is the **complete** analysis, not a headline — every
project's friction breakdown, the full Bash/hotspot/thrash detail (failing-check
loops and unsandboxed retries included), and the actual
unused / always-on-heavy surface lists with startup-vs-body token costs — **routed the same way
the views are** (see "Scope"): global sections first, then one section per
project, so the session fixes each finding in the layer that owns it. `--scope`
restricts the briefing to one layer and prepends an explicit scope statement
(`core::optimize::scope_statement`), turning the session into "optimize my
global setup" or "optimize this project" specifically. Each friction category
also carries its **split across the originating tools** (`path-not-found` →
`Bash 33, Read 29, Edit 9, playwright 7`) and a few **concrete example excerpts**
— the actual failing paths/files behind the count (`events.md`: `tool_error`
keeps the tool name and a short error-text excerpt) — so the fix is obvious from
the briefing and the session need not re-mine the transcripts to attribute or
locate the failures. The tool split also separates true file friction from a
browser-automation miss that merely reads as "not found". The briefing is the
*headline*; for any deeper slice (the full failing-path list, a worktree split,
arbitrary groupings) the prompt directs the session to **query the store with
`cclens sql`** rather than re-parse the raw transcripts in Python — the
store is exactly the analysis surface cclens exists to provide. It still
spends its effort on the evidence the store cannot hold (the real CLAUDE.md,
rules, hooks). Embedding the headline plus pointing at the queryable store is
what stops the seeded session from re-deriving what `analyze` already computed.

**The briefing is never passed on argv.** It holds concrete paths and error
excerpts that may be sensitive, and a process argument is world-visible (`ps`).
So the launch writes the briefing to a private temp file and passes `claude`
only a data-free pointer prompt (the prescribed instructions plus "read this
file"); the file is removed the instant the session ends, whatever the outcome.
Private means **created exclusively** first and `0600` second: the temp dir is
shared, so a same-user process that pre-creates the path as a symlink would
capture the briefing no matter what mode was set afterwards. Where there is no
mode to set (Windows), the per-user temp directory carries the guarantee
instead. `--print` is the exception — it writes the full prompt (briefing inline)
to stdout for piping / inspection, where the user has opted into seeing it.

The split mirrors the rest of the tool: prompt composition is a pure transform
(`core::optimize` — `render_briefing` for the Markdown report with empty sections
omitted and long lists capped, `INSTRUCTIONS` for the role, `launch_prompt` for
the argv pointer), and only the temp-file write and process launch are I/O.
