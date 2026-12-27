# Storage Specification

The store is the SQLite database `analyze` writes and every consumer reads
(`architecture.md`). It holds the tables that mirror the catalog×usage model —
a shared `sessions` dimension, the `surfaces` catalog, the `events` spine, and
`subagent_runs` for work that happened in its own transcript — plus
`cache_requests` and `session_costs` for what the API traffic cost, and
`ingested_files` for incremental rebuilds. This spec defines the schema and the
ingest contract; the *meaning* of the columns lives in the specs that own them
(`events.md`, `surfaces.md`, `config-format.md`).

## Schema

```sql
-- Shared dimension. One row per analyzed transcript.
CREATE TABLE sessions (
    id              TEXT PRIMARY KEY,   -- sessionId
    project         TEXT NOT NULL,      -- normalized (worktree folded; see below)
    slug            TEXT NOT NULL,      -- raw cwd-slug
    root            TEXT NOT NULL,      -- real start directory (records' cwd, worktree folded); '' when unknown
    source_path     TEXT NOT NULL,      -- the main transcript file
    started_at      TEXT NOT NULL,      -- RFC3339 UTC
    sub_tokens      INTEGER NOT NULL,   -- the session's exact subagent output total (events.md)
    sub_agent_count INTEGER NOT NULL,   -- subagent runs the session spawned, nested included
    hook_scanned    INTEGER NOT NULL,   -- 1 once hook activity (hook_runs, tool_call) was extracted; hook triggers count only these sessions
    tool_calls      INTEGER,            -- main-thread tool calls (the friction denominator); NULL when analysed before it was recorded
    version         TEXT                -- Claude Code version, when present
);

-- Catalog: everything installed, with its static cost. Read from live config.
CREATE TABLE surfaces (
    kind          TEXT NOT NULL,    -- skill | rule | mcp_server | mcp_tool | hook | claude_md | permission | agent
    id            TEXT NOT NULL,    -- stable identity within the kind
    scope         TEXT NOT NULL,    -- global | project
    project       TEXT NOT NULL,    -- owning project's normalized slug; '' for global rows
    config_path   TEXT,
    resolved_path TEXT,             -- config_path with symlinks resolved (NULL if it cannot be); context_load events join on it
    static_tokens INTEGER,          -- token weight of the whole definition (a skill's body = its invocation cost); NULL if unknown (e.g. mcp_tool)
    startup_tokens INTEGER,         -- weight of the slice loaded into every session (description for a skill/agent); NULL if unknown
    load_mode     TEXT NOT NULL,    -- startup_full | startup_description | path_conditional | on_demand | tool_schema
    attrs_json    TEXT,             -- kind-specific extras (paths glob, hook matcher, …)
    PRIMARY KEY (kind, id, scope, project)
);

-- When each file-backed surface last changed, and what friction it says it
-- targets. Rebuilt with the catalog on every analyze (config-format.md
-- "Change dates"); read by the before/after comparison (surfaces.md).
CREATE TABLE surface_changes (
    kind             TEXT NOT NULL,
    id               TEXT NOT NULL,
    scope            TEXT NOT NULL,
    project          TEXT NOT NULL,
    changed_epoch    INTEGER NOT NULL, -- UTC unix seconds of the last change
    introduced_epoch INTEGER NOT NULL, -- UTC unix seconds of the first commit (= changed_epoch without history)
    date_source      TEXT NOT NULL,    -- git | uncommitted | mtime
    targets          TEXT NOT NULL,    -- comma-separated friction categories the surface declares; '' when none
    always_on        INTEGER NOT NULL, -- 1 when every session loads it (startup_full); 0 for a paths: rule or a skill
    PRIMARY KEY (kind, id, scope, project)
);

-- Usage spine. One row per extracted event; a skill span is one kind.
CREATE TABLE events (
    id                   INTEGER PRIMARY KEY,
    session_id           TEXT NOT NULL REFERENCES sessions(id),
    source_path          TEXT NOT NULL,   -- file this event came from (ingest delete key)
    source_line          INTEGER,         -- 0-based line index in source_path; recovers the raw record (prompt text for goal-3 clustering) without storing it
    kind                 TEXT NOT NULL,   -- skill_invocation | session_start | tool_use | tool_call | agent_spawn | prompt | tool_error | compaction | permission_prompt | …
    surface_kind         TEXT,            -- join key into surfaces (NULL for surfaceless kinds)
    surface_id           TEXT,            -- for tool_error: the friction category (no surface join, surface_kind NULL); for file_edit: the basename hotspots group on (the full path is in target)
    source               TEXT,            -- kind-specific detail string: slash|tool (skill path); behavior class (prompt); a short error-text excerpt (tool_error); the model the call requested (agent_spawn); the call result ok|failed|denied|pending (tool_call); ok or the failure category (bash_cmd); NULL otherwise
    started_at           TEXT NOT NULL,   -- RFC3339 UTC
    started_epoch        INTEGER NOT NULL,-- UTC unix seconds (bucketing)
    duration_sec         REAL NOT NULL,
    is_trailing          INTEGER NOT NULL,-- 1 when closed only by session end (duration is a lower bound)
    out_tokens           INTEGER NOT NULL,
    ctx_growth           INTEGER NOT NULL,
    ctx_start            INTEGER NOT NULL,-- for session_start: the context the session began with (the always-on floor)
    ctx_peak             INTEGER NOT NULL,
    sub_tokens           INTEGER NOT NULL,
    sub_agent_count      INTEGER NOT NULL,
    sub_tokens_estimated INTEGER NOT NULL,
    model                TEXT,            -- representative model (skill_invocation); the originating tool name (tool_error); the calling turn's model (agent_spawn); the writing Claude Code version (context_load); 'unsandboxed' when the sandbox was disabled (bash_cmd)
    target               TEXT,            -- the failed call's subject: file_path edited / command run (tool_error); the edited file's full path (file_edit); the Agent call's id (agent_spawn), joining subagent_runs; the check key (bash_cmd, NULL when not a check)
    check_outcome        TEXT,            -- what a check run's check said (bash_cmd with a check key): ok, a failure category, or NULL when unknown — apart from source, which is what the run did
    attrs_json           TEXT
);

CREATE INDEX events_by_surface ON events(surface_kind, surface_id);

-- One row per subagent execution, from the subagent's own transcript and its
-- sidecar (events.md). This is where "which agent types consumed those tokens?"
-- is answered; the session total answers only "how many".
CREATE TABLE subagent_runs (
    id               INTEGER PRIMARY KEY,
    session_id       TEXT NOT NULL REFERENCES sessions(id),
    source_path      TEXT NOT NULL,   -- the parent session's transcript (ingest delete key)
    run_path         TEXT NOT NULL,   -- the subagent's own transcript
    agent            TEXT,            -- the agent type; NULL when no sidecar recorded it
    agent_id         TEXT NOT NULL,
    tool_use_id      TEXT,            -- the Agent call that spawned this run; joins events.target
    root_tool_use_id TEXT,            -- the main-thread call its spawn tree started at
    parent_agent_id  TEXT,            -- the run that spawned it, for a nested run
    spawn_depth      INTEGER NOT NULL,-- 1 main-thread, 2+ nested
    model            TEXT,            -- the model the run ran on (its transcript's representative model)
    requested_model  TEXT,            -- the model the spawning call asked for (sidecar); NULL when it named none. A store from before this column held that alias in `model`; migration moves it here and leaves `model` NULL, since no ran-on model was recorded
    prompt_id        TEXT,            -- the spawning turn (the fallback join key)
    out_tokens       INTEGER NOT NULL,
    prompt_tokens    INTEGER,         -- full prompt size summed once per API response (events.md); NULL for a run stored before it was measured
    started_at       TEXT NOT NULL,   -- RFC3339 UTC
    started_epoch    INTEGER NOT NULL
);

CREATE INDEX subagent_runs_by_agent  ON subagent_runs(agent);
CREATE INDEX subagent_runs_by_source ON subagent_runs(source_path);

-- One row per hook trace (events.md "Hook runs"). Not a fire count: a hook
-- that passes silently leaves no row, so uses come from the trigger instead.
CREATE TABLE hook_runs (
    id             INTEGER PRIMARY KEY,
    session_id     TEXT NOT NULL REFERENCES sessions(id),
    source_path    TEXT NOT NULL,   -- ingest delete key
    started_at     TEXT NOT NULL,   -- RFC3339 UTC
    started_epoch  INTEGER NOT NULL,
    event          TEXT NOT NULL,   -- PreToolUse | PostToolUse | UserPromptSubmit | SessionStart | Stop | …
    subject        TEXT,            -- what the matcher was tested against (tool name, session source); NULL when none
    command        TEXT,            -- the hook command as recorded; NULL when Claude Code wrote an anonymous placeholder
    outcome        TEXT NOT NULL,   -- blocked | error | ok | context
    exit_code      INTEGER,
    duration_ms    INTEGER,         -- NULL when the trace measured none
    context_tokens INTEGER NOT NULL DEFAULT 0,  -- injected text, weighed like config text
    retry_calls    INTEGER          -- blocked only: tool calls until the same tool passed; NULL when unresolved (events.md)
);

CREATE INDEX hook_runs_by_source ON hook_runs(source_path);

-- Request shapes, content-addressed by the transcript's own shape hash: the
-- token weights of what a main-loop request carries besides the conversation
-- (session-format.md "The request shape"). Weights, counts and tool names only
-- — never the text. A hash is the same shape wherever it appears, so these rows
-- are inserted once and never deleted by a re-ingest.
CREATE TABLE request_shapes (
    hash          TEXT PRIMARY KEY,
    system_tokens INTEGER NOT NULL,   -- the system prompt's blocks, summed
    system_blocks INTEGER NOT NULL
);
CREATE TABLE request_shape_tools (
    hash     TEXT NOT NULL,           -- request_shapes.hash
    name     TEXT NOT NULL,           -- the tool's name
    server   TEXT,                    -- MCP server id (as in surfaces.id); NULL for a built-in tool
    deferred INTEGER NOT NULL,        -- 1 when sent as a defer-loading stub (not in context until loaded)
    tokens   INTEGER NOT NULL,        -- weight of the whole definition
    PRIMARY KEY (hash, name)
);

-- Which main-loop shapes a session sent, when each first appeared, and how many
-- requests used it. The earliest row is the session's startup shape; a later
-- row is a shape change (a tool loaded, a server connected).
CREATE TABLE session_shapes (
    session_id    TEXT NOT NULL REFERENCES sessions(id),
    source_path   TEXT NOT NULL,      -- ingest delete key
    hash          TEXT NOT NULL,      -- request_shapes.hash
    first_epoch   INTEGER NOT NULL,   -- UTC unix seconds
    requests      INTEGER NOT NULL
);
CREATE INDEX session_shapes_by_session ON session_shapes(session_id, first_epoch);

-- One row per tool a session had, eager or deferred, or merely called.
CREATE TABLE session_tools (
    session_id     TEXT NOT NULL REFERENCES sessions(id),
    source_path    TEXT NOT NULL,     -- ingest delete key
    name           TEXT NOT NULL,
    server         TEXT,              -- MCP server id; NULL for a built-in tool
    eager_tokens   INTEGER,           -- definition weight when eager in the startup shape; NULL otherwise
    listing_tokens INTEGER,           -- its deferred-listing line's weight when deferred; NULL otherwise
    loaded         INTEGER NOT NULL,  -- 1 when a ToolSearch load named it
    calls          INTEGER NOT NULL   -- tool_use blocks naming it
);

-- Each MCP server's instructions block, weighed once per session.
CREATE TABLE session_mcp_instructions (
    session_id  TEXT NOT NULL REFERENCES sessions(id),
    source_path TEXT NOT NULL,        -- ingest delete key
    server      TEXT NOT NULL,        -- MCP server id (the display name sanitized as tool names are)
    tokens      INTEGER NOT NULL
);

-- One row per main-thread API request: how its prompt split between cache
-- read, cache write and uncached input, and — on a request that broke the
-- cache — why, and which surfaces the break implicates (events.md).
CREATE TABLE cache_requests (
    id              INTEGER PRIMARY KEY,
    session_id      TEXT NOT NULL REFERENCES sessions(id),
    source_path     TEXT NOT NULL,   -- ingest delete key
    started_epoch   INTEGER NOT NULL,-- UTC unix seconds the request was sent
    model           TEXT NOT NULL,
    uncached        INTEGER NOT NULL,
    cache_read      INTEGER NOT NULL,
    cache_write_5m  INTEGER NOT NULL,
    cache_write_1h  INTEGER NOT NULL,
    gap_sec         REAL,            -- since the previous request; NULL on the first
    ttl_sec         INTEGER NOT NULL,-- the cache lifetime the gap is judged against
    break_cause     TEXT,            -- idle_expired | model_switch | ttl_changed | compaction | tools_changed | system_changed | shape_changed | unknown; NULL when the cache held
    rebuilt_tokens  INTEGER NOT NULL,-- previously cached tokens this request had to write again (0 unless a break)
    break_surfaces  TEXT             -- JSON array of "kind:id" the break implicates; NULL when none
);

CREATE INDEX cache_requests_by_source ON cache_requests(source_path);

-- The session cost Claude Code itself reported (session-format.md: cost-state).
-- A session absent here has no reported cost — unknown, not free.
CREATE TABLE session_costs (
    session_id     TEXT PRIMARY KEY REFERENCES sessions(id),
    source_path    TEXT NOT NULL,
    total_cost_usd REAL NOT NULL
);

-- Incremental-ingest fingerprints.
CREATE TABLE ingested_files (
    path  TEXT PRIMARY KEY,
    mtime INTEGER NOT NULL,
    size  INTEGER NOT NULL
);

-- Analyze-run metadata: analyzed_at (RFC3339 UTC), projects_dir, config_dir,
-- input_config_dir and input_path_map (the --config-dir and the --map-path
-- rules analyze was given, empty for the defaults; under rules the config root
-- read is recorded however it was chosen), analyzer_version.
-- Freshness reporting reads analyzed_at; auto-analyze on read commands re-runs
-- the analysis against the same recorded inputs (cli.md); analyzer_version and
-- a change of input_path_map invalidate the incremental skip (below). A run
-- that rebuilds clears analyzer_version first and stamps it only on success,
-- as the run's last write, after the inputs above: a run that stops anywhere
-- before it leaves nothing for the next one to skip.
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- A clean read view over tool_error events for ad-hoc SQL (the `sql` command).
-- The friction signal is overloaded onto generic event columns; the view names
-- it and joins the project so a query need not know the encoding.
CREATE VIEW tool_errors AS
SELECT e.session_id, s.project,
       e.surface_id AS category, e.source AS excerpt, e.model AS tool,
       e.target, e.started_epoch
FROM events e JOIN sessions s ON e.session_id = s.id
WHERE e.kind = 'tool_error';

-- The same for agent_spawn events: the requested model rides in `source` and the
-- caller's (main-loop) model in `model`; the view names both and joins the run
-- the spawn started, so "which spawns inherited the main loop's model" is one
-- query (events.md "Model choice at spawn").
CREATE VIEW agent_spawns AS
SELECT e.session_id, s.project, e.surface_id AS agent,
       e.source AS requested_model, e.model AS caller_model,
       r.model AS run_model, e.target AS tool_use_id, e.started_epoch
FROM events e JOIN sessions s ON e.session_id = s.id
LEFT JOIN subagent_runs r ON r.source_path = e.source_path AND r.tool_use_id = e.target
WHERE e.kind = 'agent_spawn';

-- Every config-file load, resolved against the catalog by canonical path
-- (events.md context_load), one row per load. A file under several catalog
-- rows is attributed to one: the loading session's own project row, else the
-- global row. An unmatched load (a file since deleted, or one in a root no
-- longer catalogued) keeps NULL surface columns rather than being dropped.
CREATE VIEW context_loads AS
SELECT event_id, session_id, project,
       path, file_class, load_trigger, cc_version,  -- events.target / surface_id / source / model
       surface_kind, surface_id, surface_scope, surface_project,
       load_mode, static_tokens, started_epoch
FROM events e JOIN sessions s ON e.session_id = s.id
LEFT JOIN surfaces f ON f.resolved_path = e.target   -- ranked per load, first row kept
WHERE e.kind = 'context_load';

-- The same for bash_cmd events: the check key, outcome and sandbox flag the
-- retry-loop and unsandboxed-retry detectors read (events.md).
CREATE VIEW bash_commands AS
SELECT e.session_id, s.project,
       e.surface_id AS command, e.target AS check_key, e.source AS outcome, e.check_outcome,
       e.model IS 'unsandboxed' AS unsandboxed, e.started_epoch
FROM events e JOIN sessions s ON e.session_id = s.id
WHERE e.kind = 'bash_cmd';
```

The `REFERENCES` annotations above record which column joins which table; they
are **not declared constraints**. SQLite does not enforce foreign keys unless
`PRAGMA foreign_keys` is on, and turning it on would constrain the order a
delete-then-insert re-ingest may touch the tables in, for no integrity this
single-writer store does not already have — so the schema states the
relationship and the ingest code maintains it (per `source_path`, below).

The store is also a **read surface for arbitrary queries** (`cli.md`: `sql`).
Because it is plain SQLite holding already-extracted facts, the session-analysis
slices a consumer might want — the `optimize` agent chasing a root cause, say —
are a `SELECT` away, which is cheaper and less error-prone than re-parsing the
raw transcripts. `sql` opens the db **read-only** (`Store::open_readonly`) so an
ad-hoc query cannot mutate the derived store; views like `tool_errors` and `bash_commands` keep those
queries clean despite the column overloading.

`attrs_json` is the additive escape hatch: a new event kind or surface attribute
lands there without a migration, and graduates to a column only if reports query
it often. This is what keeps "add a new surface" a non-migrating change.

### Prompt text is referenced, never copied

A `prompt` event stores `(source_path, source_line)`, not the prompt string. The
future skill-extraction layer (clustering recurring prompts into candidate
skills — `architecture.md`) recovers the text by re-reading that line on demand.
This keeps personal data out of the store (`.claude/rules/session-data-privacy.md`)
while reserving the capability now, so it survives transcript rotation: the
pointer is cheap to keep and the alternative — discovering later that the text is
gone — is unrecoverable. (If the source file is rotated away, the pointer simply
resolves to nothing; the event's counts remain.)

### The store file is owner-only

What survives ingestion is still sensitive: file paths, tool-error excerpts,
project names, and pointers back into the raw transcripts. Since the default
store is a single well-known user-level path shared by every project
(`cli.md`), the umask default — commonly a group/world-readable `0755`
directory and `0644` file — would expose that aggregate to other local
accounts. `Store::open` therefore creates the directory `0700` and the store
`0600`, matching how the `optimize` briefing (carrying the same class of data)
is written.

The store file is created by `Store::open` itself rather than chmod'ed after
SQLite creates it, which is what keeps the guarantee airtight: the schema write
would otherwise land in a file still carrying the umask mode, and SQLite copies
the database's mode onto the rollback journal it writes beside it, so the
journal inherits `0600` for free. An **existing** store is narrowed as well —
a store an older cclens created under the umask is the case that actually
exists, and a permanently exposed one would mean this protection never reaches
anyone who already ran the tool. Only a regular file is re-moded, so a `--db`
pointing at a directory still fails at SQLite rather than being silently
re-moded, and a store owned by another account is left as it is — re-moding it
is not this process's call, and refusing to run over it would break a store
legitimately created under another user.

## Surface identity, scope, and the effective join

`surfaces` is keyed `(kind, id, scope, project)` because the same logical
surface can be installed globally and in **any number of projects** (e.g. a
`git-commit` skill in `~/.claude/skills/` and in two projects'
`.claude/skills/`). Events carry only `(surface_kind, surface_id)` — the
transcript does not reveal which copy was loaded — but they *do* join a session
whose `project` is known, and Claude Code's own resolution makes a project's
copy shadow the global one **inside that project only**.

So the catalog×usage join is defined per session project: an event from project
P joins P's project row for that `(kind, id)` when one exists, else the global
row. The join stays strictly 1:N-safe — one event never matches two surface
rows, and one project's usage never inflates another project's copy
(`Store::effective_catalog`). Scope and project are retained on every catalog
row so reports can route a finding to the config layer that owns the fix
(`cli.md` `--scope`). `surfaces.md` and `config-format.md` describe the same
contract.

Shadowing presumes a project row is a *different file* from the global one.
The adapter guarantees it: a project whose `.claude` is the global config root
(a session run from `$HOME`) contributes no project rows for that directory
(`config-format.md` "Where config lives"), so its events resolve to the global
rows like any other project's.

`context_load` events are the exception: they name a **file**, not a
`(kind, id)`, so they join on `surfaces.resolved_path` and need no shadowing —
a path is one file. When the same file is catalogued under several rows — a
worktree session can scan the main checkout, and a symlinked alias names one
file twice — each load goes to the loading
session's own project row, else the global row, so it is still counted once.
The resolution happens at read time, against the catalog that is rebuilt on
every analyze, so an incrementally skipped transcript's loads still land on
today's catalog rows.

## Timestamps are stored in UTC

`started_at` / `started_epoch` are UTC; the transcript gives UTC and the store
keeps it. Timezone is a **presentation** concern: the report converts to the
target zone (default JST) when bucketing and displaying (`cli.md`). Storing local
time would corrupt sorting and break portability across machines.

## Reading a time window

`--since` / `--until` (`cli.md`) limit a read to the sessions that started inside
a window. A report is many separate queries — counts, their denominators, the
attribution joins — and a condition added to each would be one omission away from
dividing a windowed count by an all-time total, which looks like an ordinary
number. So the limit sits **under** the queries (`Store::limit_to_window`): on the
reading connection, a temporary view shadows every table that carries a
`session_id`, plus `sessions` itself, and each declared view is re-created over
them. Queries keep their unqualified names and see only the window; the tables
are found from the store's shape, so one added later is covered without being
listed. Nothing is written to the file.

The contract is that a windowed read equals the same read of a store built from
those sessions alone, with one deliberate exception, reached through `main.`:
which Claude Code versions can record a rule load (`surfaces.md` "Rule loads") is
a fact about the versions, not the period. Taken from the window, a period in
which no conditional rule fired would leave every rule unmeasured — hiding
exactly the rules that stopped firing.

## Project normalization

A worktree directory has its own `cwd-slug`, so the same logical project is
otherwise scattered across slugs. Two layouts are recognized: `.wt/<name>` (a
`...--wt-feat-x` slug) and `.claude/worktrees/<name>`, where Claude Code makes its
own worktrees (`...--claude-worktrees-feat-x`). A worktree kept anywhere else has
nothing in its path that names its repository and stays a project of its own.
`sessions.project` is
the **normalized** project (worktree suffix folded to the parent); `sessions.slug`
keeps the raw slug. Reports group by `project` so a project's usage is not split,
while the raw slug stays available for drill-down. The exact folding rule is an
adapter concern documented where it is implemented, but it must preserve a
testable invariant: **one logical project maps to exactly one `project` value,
and folding is idempotent** (folding an already-folded value is a no-op). Getting
this wrong splits or merges a project's usage, which is a correctness bug for
every per-project wedge, not a presentation detail.

`sessions.root` folds by the same rule one level down, on the real path rather
than the slug. The two must agree: both know the same layouts, both cut at the
outermost one when worktrees nest, and the slug form keys on an infix and is
separator-free, so the path form accepts **either separator** — otherwise a
worktree recorded on Windows folds by `project` while `root` stays split, and
per-root config scanning (`config-format.md`) sees two roots where there is one
checkout. A slug is also lossy — `.claude-worktrees/x`, an ordinary directory,
reads the same as `.claude/worktrees/x` — so where the root is known, the project is the
slug **of the folded root**, and the infix decides only without one.

Recognizing another layout changes what an unchanged transcript yields, so it
bumps `analyzer_version` (below) — but a session whose transcript Claude Code has
pruned is never re-ingested. The first run under the new version therefore also
folds the **stored** rows in place (`Store::refold_worktrees`): `project` (again
from the raw `slug`), `root` and the paths of `context_load` events. All survive in the row, folding is
idempotent, and without this the pruned sessions would stay a separate project
beside the repository their successors fold onto.

## Schema evolution is non-destructive

The store outlives its inputs. Claude Code prunes transcripts on its own
retention schedule, and once a transcript is gone the rows extracted from it are
the only surviving record of that session — nothing on disk can rebuild them.
So an upgrade may never resolve schema drift by asking for the file to be
deleted; `Store::open` migrates in place instead (`migrate` in `store.rs`).

The declared schema is the single source of truth for the target shape: it is
applied to a scratch in-memory database and read back through
`PRAGMA table_info`, and the live store is reconciled against that. Adding a
column to the declaration is therefore the whole of a routine migration — there
is no parallel list of ALTER statements to keep in step, which is what made the
previous "detect a missing column, refuse the file" check drift into a
delete-and-lose-history instruction.

Drift is reconciled per object by what that object costs to lose:

- `sessions`, `events`, `subagent_runs`, `hook_runs`, `cache_requests`,
  `session_costs`, `ingested_files`, `meta` hold history, so a missing
  column is appended with `ALTER TABLE ADD COLUMN`. Existing rows take the
  column's default, which the "report the gap, never substitute" contract below
  already covers. A column that is already present is **compared, not skipped** —
  matching on name alone would pass silently over a retype or a changed default,
  leaving the store permanently diverged from the declaration it is meant to
  converge on.
- `surfaces` is a snapshot of live config rebuilt on every analyze, so a shape
  change drops and recreates it. The shape is compared first — an unchanged
  catalog must survive reopening, or a `--frozen` read would report an empty one.
  When it *is* rebuilt, `analyzed_at` is cleared, so a `--frozen` read is routed
  to the freshness warning instead of printing an ordinary header over an empty
  catalog.
- Indexes and views carry no data, so a drifted one is simply dropped and
  recreated. Only a *drifted* one: `CREATE INDEX / VIEW IF NOT EXISTS` would keep
  a stale definition — a reader would then silently query yesterday's column
  mapping — but reindexing `events` on every open is not free either, so the
  stored `CREATE` statement is compared against the declared one and matched
  objects are left untouched. Objects the declaration does not name are also left
  untouched: the store is meant to be explored with ad-hoc SQL, so a helper view
  someone saved into the file is theirs to keep.

Indexes and views are **declared apart from the tables**, in their own constants,
and applied only after column reconciliation. Declared alongside the table they
would be replayed by the same `execute_batch` that creates missing tables, before
any column was added — so an index over a column a future release introduces
would hit `no such column` on a legacy store and take the whole migration down,
which is the destructive refusal this design exists to remove. Deriving the names
to reconcile from the declaration is also what removes a hand-kept list: such a
list drifts, and a declared object missing from it would collide with its own
`CREATE` on the store's second open.

The whole migration runs in one transaction, as every other multi-statement write
here does: reconciliation can bail partway through, and a store left
half-migrated is the outcome in-place upgrading exists to avoid.

`PRAGMA user_version` carries `SCHEMA_VERSION`. Reconciliation only ever adds, so
routine additive changes do not bump it; it exists to catch what reconciliation
cannot express. A store stamped **newer** than this build is refused rather than
written to — this build's shape would overwrite changes it does not understand,
in a file the newer binary still reads correctly. The version is also the seam
for a change that reconciliation cannot cover (a column removed, retyped, or
given a new meaning). v2 is the first: `subagent_runs.model` went from the model
a spawn requested to the model its run ran on, so the v1→v2 step moves every
stored value into `requested_model` and leaves `model` NULL — discarding nothing,
since no ran-on model was ever recorded — and a v1 build refuses the store
rather than writing the old meaning back. Reconciliation now *fails* on such drift rather than
ignoring it, so the seam cannot be skipped by accident; the migration written to
fill it must state what it discards, because the answer is no longer "nothing".

`Store::open_readonly` (the `sql` command) cannot migrate. An ad-hoc query
against a store older than this build surfaces SQLite's own missing-column
error; any read command opens read-write and migrates first.

## Incremental ingest

Transcripts are append-only and **active sessions keep growing**, so re-running
`analyze` must be cheap and idempotent.

- Before ingesting a file, compare `(mtime, size)` against `ingested_files`.
  Unchanged → skip. Changed or new → re-ingest.
- Re-ingest is **replace, not append**: delete all `events` whose `source_path`
  equals this file, then re-extract from the whole file and insert. This is why
  `events.source_path` exists. Replacing avoids duplicate rows when a still-open
  session is analyzed twice (the second pass simply supersedes the first).
  `cache_requests` and `session_costs` replace on the same key, so a session
  that grew is re-measured from its first request — a break is only defined
  against the request before it, so the sequence is rebuilt whole.
  `subagent_runs` replaces on the same key — the parent transcript's path, not
  the subagent's — so one session's runs are rebuilt as a set, and a run whose
  own transcript vanished does not survive as an orphan. The subagent files
  themselves are deliberately **not** fingerprinted: a subagent's completion
  appends its `tool_result` to the *main* transcript, so the parent's own
  fingerprint already moves when a child finishes, and the next run re-reads the
  whole directory. Stat-ing every file under `subagents/` on every run would buy
  only the case of a session killed between the child finishing and that
  `tool_result` being written — where the session's data is incomplete anyway. Filling an
  `agent_spawn` row's cost from those runs is scoped to that same key: a call id
  is unique **within** a session, and nothing guarantees it across sessions
  (a resumed or copied transcript can carry one over), so an unscoped join would
  pick an arbitrary row and sum another session's runs on top.
  `hook_runs` replaces on the same key too.
- `surfaces` is rebuilt wholesale on each run from current config — the catalog
  is a snapshot of *now*, not an accumulation. (Usage is historical; catalog is
  current — `surfaces.md`.)

The fingerprint is keyed on the *file*, not on what cclens knew how to extract
from it. On its own that skip never expires: a session that has closed will never
change again, so its rows would stay pinned to whatever the cclens that first read
them understood — an event kind added later stays missing for that session, a
field added later stays NULL, and a classifier that learned a new pattern never
reaches it.

`meta.analyzer_version` is the invalidation. It names the **analysis semantics**
the stored rows were produced by; a run whose version differs from the store's
ignores the fingerprint skip, re-ingests every transcript once (replace, per
above, so this is safe to repeat), and stamps the new value. Bump it whenever
extraction or classification changes what an *unchanged* transcript yields. It is
deliberately not the crate version — a release that changes no analysis should not
cost every user a full re-analyze.

Invalidation only recovers what the transcript actually holds. Where a signal was
never recorded at all, the contract remains that a reader **reports the gap or
drops the row**, never substitutes something plausible:

- `overhead` reports the always-on floor as unavailable when no `session_start`
  was observed, rather than falling back to a skill span's `ctx_start`
  (`surfaces.md`).
- Thrash detection excludes `file_edit` rows with no `target`, rather than
  falling back to the basename in `surface_id` (`events.md`).

Both fallbacks would have looked like working output while silently restoring the
bug the field exists to prevent, which is worse than an empty report. Such a
result is a fact about the input: re-analyzing will not conjure a signal the
transcript never recorded, and the transcript it came from may be gone entirely.

`(mtime, size)` is a cheap change detector, not a content hash; a touch that
changes mtime without changing bytes triggers a harmless idempotent replace, and
any byte change moves size or mtime. A content hash is a later hardening option
if the cheap detector proves insufficient.

### Reading files that grow mid-run

Active sessions are appended to while `analyze` runs, so the reader must tolerate
a **torn read**: a partial final line is skipped (JSONL append is not atomic at
line granularity), never parsed as a broken record. The fingerprint stored in
`ingested_files` is captured **after** the read completes — recording the size
actually consumed. A file that grew during the read therefore shows a changed
`(mtime, size)` on the next run and is re-ingested, picking up the tail. Stamping
the fingerprint before the read would record the post-growth size against
pre-growth events and permanently skip the tail.

## Why a dimension + catalog + spine, not one span table

An earlier design had a single skill-centric `spans` table. It could not hold
rules, hooks, MCP, or prompts without contortion, and it conflated the catalog
(what is installed) with usage (what ran). Splitting into `sessions` (dimension)
+ `surfaces` (catalog) + `events` (usage) lets every configuration surface share
one usage spine and one catalog shape, and makes the optimization analysis a
join rather than a special case per surface — see `surfaces.md`.

`subagent_runs` sits beside the spine rather than in it because a run is not an
event *of the session* — it happened in another transcript, on another thread,
and its cost was measured there. Putting it in `events` with `surface_kind =
'agent'` would double-count every spawn in the catalog×usage join, which counts
rows per surface. The spine keeps the main thread's spawn; the run keeps the
cost; `events.target` joins them.

`hook_runs` sits beside it for the opposite reason: a hook trace is not a use.
Its uses are the triggers its matcher selects (`tool_call` events and the like,
`surfaces.md`), and a trace in `events` under `surface_kind = 'hook'` would be
counted as one by the very join that must not count it. Traces also carry no
catalog id — which catalogued hook a trace belongs to depends on the matchers
installed *now* — so they are resolved in the core at read time rather than
keyed at ingest, where the next config change would leave them stale.
