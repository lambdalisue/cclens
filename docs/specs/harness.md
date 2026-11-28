# Harness Specification

saniwalens analyzes sessions from more than one agent harness (Claude Code,
opencode, kilocode). This spec owns the **harness contract**:
how the CLI selects a harness, where each harness's input and store live, and
what each harness can and cannot report in v1. The per-harness *formats* live
in their own specs (`session-format.md`, `session-format-opencode.md`); the
*analysis semantics* stay shared (`events.md`, `surfaces.md`).

## One store per harness

Stores are **never shared** across harnesses. Each harness gets its own SQLite
file holding a single harness's sessions, so the Claude Code path ― behavior,
defaults, and existing stores ― is untouched by every later harness:

| Harness | Default store (`--db`) |
| --- | --- |
| `claude` | `${XDG_STATE_HOME:-~/.local/state}/saniwalens/saniwalens.db` (unchanged) |
| `opencode` | same state dir, `saniwalens-opencode.db` |
| `kilocode` | same state dir, `saniwalens-kilocode.db` |

An explicit `--db` always wins, exactly as before. The schema is identical in
every store (`storage.md`); only the rows' origin differs, which is why no
`harness` column exists ― a file holding one harness needs no per-row label,
and a shared file is what this design refuses to create. No cross-harness
aggregation exists in v1.

Every store records its harness in `meta` (`harness = claude | opencode |
kilocode`).
A command reading a store built by another harness **refuses with a hint**
naming the expected `--harness` (or a matching `--db`), rather than reporting
one harness's rows as another's. `sql` enforces the same guard: it resolves
its default `--db` through `--harness`, so `saniwalens --harness opencode sql`
lands on the opencode store without flags.

## `--harness`

A global flag, default `claude`:

```
saniwalens [--harness claude|opencode|kilocode] <command>
```

- The default keeps every existing invocation byte-identical in behavior ―
  this is what keeps the change upstream-mergeable.
- There is deliberately **no `auto`**: detection order across harnesses would
  be ambiguous (several harnesses installed, several stores present), and an
  ambiguous default misattributes rows silently. Explicitness is the whole
  point of separate stores.
- Unknown values fail with the valid list.

`--projects` keeps its meaning ("input root") but resolves per harness:
a directory for Claude Code (`$CLAUDE_CONFIG_DIR/projects`), the opencode
database file for opencode (default `~/.local/share/opencode/opencode.db`),
and the kilocode tasks directory for kilocode ― default the **first existing
editor globalStorage candidate** (`kilocode_tasks_candidates`), since the
path varies with the editor install (Code / Cursor / VSCodium) and the
platform, so the candidate list, not one hardcoded path, is the contract.
The resolved root is recorded in `meta` (`projects_dir`) and reused by the
read commands' auto-refresh, unchanged plumbing carrying a new value.

## opencode analyze (v1 capability)

`--harness opencode analyze` reads the opencode database **read-only** and
ingests it into the opencode store. The mapping itself is
`adapter::opencode` (`session-format-opencode.md`); this section is the shell
contract:

- **Sessions** come from the `session` table in `time_created` order.
  `project` is the session's `directory` verbatim (real paths need no slug
  recovery), `root` is the same directory, `slug` is opencode's own slug,
  and the ingest delete-key (`source_path`) is `opencode:<session-id>`.
- **Incremental ingest is per session**, keyed `opencode:<session-id>` with
  `(mtime = session.time_updated, size = message count)`. A whole-file
  fingerprint would re-ingest every session on each run (opencode appends
  constantly); per-session keys skip what did not move. Replace semantics
  make re-ingest idempotent, as for Claude Code transcripts.
- **Invalidation has its own version key.** The shared `ANALYZER_VERSION`
  would force Claude Code users through a full re-analyze on every
  opencode-only extraction change, so opencode rows stamp
  `meta.opencode_analyzer_version` instead
  (`adapter::opencode::OPENCODE_ANALYZER_VERSION`). Bump it under the same
  rule: whenever opencode extraction changes what an unchanged database
  yields.
- **Subagent runs are not ingested.** opencode has no subagent-side
  transcripts, so `sub_tokens`/`sub_agent_count` stay zero and the per-agent
  split is empty. `SplitCoverage::is_unavailable` requires a positive total,
  so no misleading "run analyze to fill it" warning fires ― zero subagent
  activity reads as zero, which is what it is.
- **Prompts are not ingested in v1.** The store's prompt pointer is a
  `(source_path, source_line)` file coordinate (`storage.md`); opencode text
  lives in database rows, so the pointer needs a new encoding. Until then the
  `prompts` view is empty under opencode ― reported as empty, never
  fabricated.
- **Permission denials count zero.** No runtime denial marker was found in
  the opencode format, and no heuristic stands in for one.
- **The surface catalog covers commands, agents, and `AGENTS.md**. Global
  `command/` and `agent/` come from the opencode config root; each known
  project root contributes its `.opencode/` pair plus `AGENTS.md` (with
  `@import`s). Skills, MCP servers, and permissions stay out until their
  definition sites and usage joins are both observed
  (`config-format-opencode.md`); live `Skill` usage meanwhile shows as
  orphaned rows in `inventory`, which is the honest signal that a catalog
  site is missing.
- `meta.config_dir` is recorded empty: no config was scanned. (An empty
  value, not a missing key, so readers can distinguish "nothing scanned"
  from "unknown".)

## kilocode analyze (v1 capability)

`--harness kilocode analyze` reads each task directory's two JSON files
**read-only** and ingests it into the kilocode store. The mapping itself is
`adapter::kilocode` (`session-format-kilocode.md`); this section is the shell
contract:

- **Sessions come from the task directories** under the resolved input root,
  sorted for a deterministic order. A directory without both
  `api_conversation_history.json` and `ui_messages.json` is not a session and
  is skipped. One task directory is one saniwalens session; the task uuid is both
  the session id and the slug.
- **The project root is a stated heuristic** (`estimate_root`): the common
  parent directory of the **leading** tool paths, since kilocode stamps no
  `cwd` anywhere. A task whose tools name no absolute path stays unrooted ―
  empty, never guessed.
- **Per-task ingest keys.** `kilocode:<task-uuid>` keys each task, with
  (mtime = the later of the two files', size = their summed length) as the
  fingerprint ― either file moves on activity, and the directory stat would
  re-ingest every task on each run (checkpoints move too). Replace semantics
  make re-ingest idempotent, as for the other harnesses.
- **Invalidation has its own version key**, `meta.kilocode_analyzer_version`
  (`adapter::kilocode::KILOCODE_ANALYZER_VERSION`), for the same reason the
  opencode rows carry theirs: a kilocode-only extraction change must never
  force other harnesses through a full re-analyze.
- **Subagent runs, prompts, and permission denials are not ingested.** No
  spawn marker, no usable prompt pointer (the store's `(source_path,
  source_line)` coordinate has no line meaning in JSON), and no denial marker
  was measured in the kilocode format ― the counts stay zero and the views
  read as empty, which is what they are.
- **The surface catalog is empty.** The global `~/.config/kilo` sites are
  measured (commands, skills, `kilo.json`) but not cataloged yet ― the config
  half is a separate spec and change. `inventory` says so instead of showing
  a table that looks like an empty config, and `meta.config_dir` is recorded
  empty (nothing scanned, distinguishable from unknown).

## `optimize` per harness

The briefing composes from the store under every harness, so `--print` works
everywhere. Launching runs the harness's own agent on a data-free pointer prompt
(the briefing travels via a private temp file; `cli.md`):

| Harness | Launch | Mode |
| --- | --- | --- |
| `claude` | `claude <prompt>` | interactive |
| `opencode` | `opencode run --format json --title 'saniwalens optimize' <prompt>` | headless |
| `kilocode` | `kilo --prompt <prompt>` | interactive |

- **opencode (headless).** No user is present for the approval gate, so the
  headless instructions (`run_instructions`) make the printed plan the final
  output and forbid edits. The terminal stays quiet: saniwalens reads the JSON
  event stream line by line and surfaces only what the agent says (text parts on
  stdout, one-line tool markers on stderr), while every raw line and the child's
  stderr go to a private (`0600`) log. The log's lifecycle, `--timeout`, and
  `--verbose` are as in `cli.md`. Rendering is lenient because the upstream
  event shapes are unversioned: a line with no recognizable text stays in the
  log, and a run that renders nothing readable says so instead of leaving
  silence. Every exit path stops the heartbeat and reaps the child
  (`cli/headless.rs`). A grandchild that outlives the direct child can keep the
  pipe open; on timeout the reader is detached so the command still returns
  promptly, and the residual process is a known limitation.
- **kilocode (interactive).** The user is present to approve the briefing read
  (kilo gates every tool call where opencode does not, so a headless run would
  need `--auto`), steer the investigation, and apply the fixes. A bare
  `kilo <text>` positional is treated as a file to open (measured), not a
  prompt; `--prompt` is the TUI's message surface.

**Launch and rendering are seam data.** `Harness::launch_command`
(`adapter::harness`) returns the binary, the leading argv, and the run mode
beside the harness's other facts (`input_unit`, `db_file_name`).
`Harness::run_line_renderer` returns the adapter fn that turns one raw line into
a `RunEvent`, and the delivery plan carries it to `run_headless`. A new harness
lands as one arm each, and neither `cli/mod.rs` nor the `cli/headless.rs` loop
names a harness: the same contract the analyze seam keeps
(`Harness::analyze`). Claude's launch is interactive, so it has no headless
renderer; kilo is an OpenCode fork and shares the event stream, so a headless
kilo run is the same arm, still gated on `--auto` by its launch shape.

**Heartbeat.** The quiet-stretch logic lives in one place (`heartbeat`,
`cli/heartbeat.rs`), so the due decision is a pure function and the tests'
beat model drives the same decision as the spawn.

- `CADENCE` (30 s) is the minimum spacing between beats; `POLL` (500 ms) is how
  often the thread wakes to re-check `stop` and the deadline.
- A beat fires when elapsed time reaches its deadline, and the next deadline
  counts one cadence from that observation, not from the old deadline. Slots a
  stall swallowed (a process freeze, a blocked stderr) are dropped rather than
  replayed, so the resume shows one beat instead of a burst.
- A beat carries the count it reads when it fires (0 before any event streams).
  After `stop` flips, the thread exits and the receiver disconnects.
- `Beat` rejects a zero cadence or zero poll at construction, so the test seam
  cannot turn into a tight loop. The tests pin the sample sequence and the stop;
  the pure decision's spacing is pinned by `cli::heartbeat` unit tests, and
  wall-clock spacing between emitted beats is not observed.

## Report copy names the harness

Copy that attributes rows to a harness uses `Harness` display helpers, so
opencode output never claims to be Claude Code's:

- `display_name` in the `doctor` heading, the always-on residual line, and
  the `prompts` framing; the `stuck`/`thrash` lines say "the agent" (neutral
  for both harnesses).
- `instruction_file` / `project_config_ref` / `global_config_ref` wherever a
  finding routes to the config layer owning the fix (`doctor`, `failures`,
  `inventory` framing, `overhead` breakdown, friction suggestions).
- The `optimize` briefing and advisor instructions render from a
  `HarnessCopy` (`core::optimize`), plain data the shell assembles from the
  harness ― the core never names a harness.
- Freshness lines count the harness's own unit (`transcript(s)` vs
  `session(s)`).

Static `--help` texts still describe the Claude Code defaults; per-harness
help generation is out of scope.

## The analyze seam ― `Harness::analyze`

`analyze` is dispatched exactly once, on the harness:

- `Harness::analyze` (`adapter::harness`) is the only dispatch. Each arm calls
  the matching adapter module's `analyze` (`adapter::claude`,
  `adapter::opencode`, `adapter::kilocode`), which owns input discovery,
  fingerprint skipping, extraction wiring, and the store hand-off for that
  harness. The shell guards the store against a cross-harness write and then
  calls the seam ― `run_analyze` (`cli/mod.rs`) invokes `guard_harness`
  (`session.rs`) first ― and names no harness, carrying no dispatch arm.
- The input-route defaults resolve inside that module: the projects directory
  (Claude Code), the opencode database file, the kilocode tasks directory.
  `--projects` still overrides whatever the harness resolves (the top of this
  spec), and the resolved root is recorded in `meta.projects_dir` unchanged.
- Each harness's analyzer-version key sits beside its mapping ―
  `adapter::transcript::CLAUDE_ANALYZER_META_KEY` / `CLAUDE_ANALYZER_VERSION`,
  `OPENCODE_ANALYZER_*`, `KILOCODE_ANALYZER_*`. The store's invalidation check
  takes the `(key, version)` it is given, so no harness's key lives in
  `store/mod.rs` and a new harness adds its own without touching the store.
- The surface catalog rides the same seam: `catalog_surfaces(harness, roots)`
  (`adapter::harness`) is the single traversal ― it resolves that harness's
  config root, builds each `Scope`, owns the symlink-dedup `seen` set, and
  gates roots on disk. Each harness contributes only its **site rows**
  (`global_sites` / `project_sites`: a path plus a loader), so a new config
  site or surface kind is data, not a traversal edit
  (`config-format.md`).

## Forward compatibility

A new harness adds: a `Harness` variant, its default input root and store
name here, its format spec, and an adapter module carrying its analyze routine
behind `Harness::analyze` ― input route, fingerprinting, and its
analyzer-version key included. Its launch shape rides the same seam:
`Harness::launch_command` (`adapter::harness`) holds the binary, the leading
argv, and the run mode beside the other data arms, and its headless run-line
renderer beside them (`Harness::run_line_renderer`), so `cli/mod.rs` gains no
dispatch arm on the analyze side, the launch side, or the headless loop. The
shell's only harness-dispatched step is the cross-harness write guard
(`guard_harness` in `session.rs`, invoked from `run_analyze`), and a new
harness passes it unchanged; every other per-harness fact reaches the shell
as seam data. Nothing in the Claude Code path moves ― that immobility is the
contract this spec protects.

The full touchpoint set for a new variant, measured in `adapter/harness.rs`
and enforced by exhaustive matches (a forgotten arm fails to compile): the
`HarnessFacts` aggregate (`facts()` — label, display copy, config references,
and input-unit strings) covers eleven one-arm static-copy methods, so adding a
variant is one `facts()` arm plus the data it carries. Six methods
intentionally stay as per-harness matches because they carry behavior, paths,
or structured capability flags rather than static copy: `capabilities`
(returning `HarnessCapabilities` — measured v1 telemetry support and
`gap_notes` surfaced by `GET /api/meta`), `launch_command`,
`interactive_launch_command`, `run_line_renderer`, `inventory_preamble`, and
`db_file_name` (plus `analyze`, `catalog_surfaces`, and `copy`, which are
data/dispatch arms). `HarnessFacts` is adapter-local: the shell consumes the
existing accessors unchanged.

## Non-goals

DSH (DeepSeek harness app) and any fourth harness are not supported: no
`Harness` variant, no input route, no store name, no format spec. DSH is the
next candidate, tracked as a contribution, not a committed release item. See
`CONTRIBUTING.md` for what a new-harness proposal must bring (observable
transcript and config formats, OSS-reproducible fixtures).
