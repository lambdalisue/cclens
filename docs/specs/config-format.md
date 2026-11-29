# Config Format Specification

This spec catalogues what the **adapter layer** knows about Claude Code **config
files** ― the catalog half of the catalog×usage model (`architecture.md`). Its
sibling `session-format.md` covers the usage half. Reading config answers *what
is installed and what does it cost to have installed*; the transcript answers
*what was actually used*. Only the adapter uses the paths and shapes below
(`.claude/rules/format-isolation.md`). Like `session-format.md`, this is a spec
that tracks an upstream format and will drift.

> Observed against a real `~/.claude/` tree on 2026-06-14, Claude Code `2.1.x`.

## Where config lives

Config exists at two scopes; project overrides or extends global. The adapter
scans both and records the scope on each surface: `Scope::Project` carries the
owning project's normalized slug, since many projects coexist in one catalog
(`storage.md`).

Which project roots get scanned is driven by the *sessions*. `analyze` collects
the distinct real session roots (`session-format.md`: the records' `cwd`,
worktree folded onto the parent checkout) and hands them to the one traversal,
`catalog_surfaces(harness, roots)` (`adapter::harness`), which builds each
scope, owns the symlink-dedup set, and skips a root deleted since its sessions
ran. What a harness scans is its **site rows** (`Site`: a path plus a loader,
listed per harness as `global_sites` / `project_sites`), so a new surface kind is
a row and a loader, never an edit to that traversal. `read_project_surfaces` in
`adapter/config.rs` remains the direct single-root entry point the tests drive.

`~/.claude` throughout this document means `$CLAUDE_CONFIG_DIR` when that
variable names a non-empty path, because Claude Code relocates the whole tree
under it (`claude_config_dir` in `adapter/config.rs`); an empty value is treated
as unset.

| Surface kind | Global | Project-local |
| --- | --- | --- |
| `skill` | `~/.claude/skills/<name>/SKILL.md` (+ plugin skills) | `<project>/.claude/skills/<name>/SKILL.md` |
| `rule` | `~/.claude/rules/**/*.md` | `<project>/.claude/rules/**/*.md` |
| `agent` | `~/.claude/agents/<name>.md` | `<project>/.claude/agents/<name>.md` |
| `claude_md` | `~/.claude/CLAUDE.md` | `<project>/CLAUDE.md`, `AGENTS.md`, nested |
| `hook`, `permission` | `~/.claude/settings.json` | `<project>/.claude/settings.json`, `settings.local.json` |
| `mcp_server` | `~/.claude/mcp.json` (top-level `mcpServers`) | `<project>/.mcp.json` |
| `mcp_tool` | the MCP server's advertised tool schemas (dynamic ― see below) | ― |

`CLAUDE.md` and `AGENTS.md` are two names for the same always-on context. A repo
serving both agent conventions typically ships `AGENTS.md` as a symlink to
`CLAUDE.md`, and Claude Code injects that content once, so the adapter weighs it
once: `read_claude_md_surfaces` resolves each candidate and keeps the first
surface per resolved file, which reports the pair under `CLAUDE.md`. The
deduplication key is the resolved path, not the content: two independently
maintained files are two real always-on surfaces even when their text coincides.
Getting this wrong doubles the project's `startup_full` total, which the
always-on floor is reconciled against (`surfaces.md`).

**Imports.** A `CLAUDE.md` can pull other files in with `@path`, and Claude Code
injects the imported text every session just like the file's own. Weighing only
the importing file would book a config made of import lines as nearly free and
push the real always-on cost into the unattributed residual, inverting the
"always-on heavy" wedge. So `read_claude_md_surfaces` follows the imports and
records **each imported file as its own `claude_md` surface** (`startup_full`,
id `@<path>`, relative to the importing top-level file's directory when inside
it): the cost lands on the file that carries it, and each can be pruned on its
own. The rules mirror Claude Code's documented behavior:

- An import is an `@` opening a whitespace-separated word (an e-mail address is
  not one), ignored inside code spans and fenced blocks.
- It resolves relative to the importing file, `~/` to the home directory, or as
  an absolute path. Recursion stops after five hops, and an import naming no
  readable file is skipped.
- Every import is confined to the importing top-level file's directory: a target
  canonicalizing outside it (`..` escapes, absolute paths, `~/`, symlink hops)
  is skipped with a warning, so a cloned repo cannot pull host files outside its
  root into the catalog.
- Resolved-path deduplication applies across the whole import graph: a file
  imported twice, imported in a cycle, or imported *and* read as a top-level
  `AGENTS.md` is weighed once, with the top-level name winning.

`settings.json` carries two surface kinds at once: `permissions` (allow/deny) and
`hooks` (matcher → command); the adapter splits one file into several surfaces.
Each hook entry becomes a `hook` surface named `Event:Matcher` (bare event when
no matcher is declared) ― the same name the transcript stamps on a firing
(`hookName`), so firings join their surface. Firing is measured per window;
a hook with no firings reads unused, which is exactly the dead-hook signal
(`docs/specs/surfaces.md`).
MCP servers are **not** in `settings.json` ― they live in a separate `mcp.json`
(verified: `~/.claude/settings.json` has no `mcpServers` key; `~/.claude/mcp.json`
holds them). If a future Claude Code version also accepts inline `mcpServers` in
`settings.json`, the adapter reads both ― but `mcp.json` is the source of record.

## Static cost

A surface's **static cost** is the token weight of the text it injects into the
model's context. It is computed by the adapter from the file content; it is an
**approximation** (a ranking signal, not a billing figure ― `architecture.md`),
so a tokenizer that is *close* and *consistent* is sufficient. The exact
tokenizer is a tuning choice (see open question) injected into the weighing
function, not hard-wired.

A surface is weighed **twice**, because one number cannot answer both questions
a reader has. `static_tokens` is the whole definition ― for a skill or agent,
what its body costs *when invoked*. `startup_tokens` is the part every session
pays for merely having it installed: the whole text for an always-on file, the
frontmatter `description` alone for a skill or agent, nothing for a body that
waits (a path-conditional rule), and *unknown* for an MCP server. Only the second
is what deleting the surface reclaims, and reporting the first as if it were the
saving is a promise the deletion cannot keep (`surfaces.md`, "Ranking by what
removal actually saves"). Only the description text is weighed for the startup
half ― the listing scaffolding Claude Code wraps it in is upstream's, not the
config's, so counting it would be inventing a figure.

**Static cost is a config-side estimate, not a measured runtime component.** The
transcript exposes only a *total* prompt size, never a per-surface breakdown
(`session-format.md`), so `static_tokens` is never validated, on its own, as the
exact number of tokens that surface contributes at runtime. Two things are
therefore inherently uncertain and must not be presented as fact: the tool's
tokenizer differs from Claude Code's, and whether the text is actually injected
(and when) depends on `load_mode`, which is itself an assumption (below). The one
honest empirical check the tool *can* make is reconciliation against observed
context ― see `surfaces.md` "always-on reconciliation". Reports present
`static_tokens` as an estimate, labelled as such.

### Load mode is an assumption table, versioned against the release

`load_mode` is **not read from anything** ― it is the adapter's model of how
Claude Code loads each surface kind, maintained as a table pinned to the observed
release (`2.1.x`). It drives the most consequential wedge ("always-on heavy") and
its suggested moves, so when the table is wrong every wedge built on it is wrong.
It belongs in the "will drift" caveat alongside field names: a release that, say,
lazy-loads `CLAUDE.md` invalidates the `startup_full` assumption silently. The
stored enum uses underscores (`startup_full`, `path_conditional`, …); the prose
labels below use hyphens for readability ― same values.

What counts as "the injected text" differs by surface and is the crucial
distinction for optimization, because **always-on cost is the expensive kind**:

| Load mode | Surfaces | Cost character |
| --- | --- | --- |
| **startup-full** | `CLAUDE.md` / `AGENTS.md`, memory index | Paid every session, unconditionally. The heaviest tax. |
| **startup-description** | `skill`, `agent` | Only the frontmatter `description` is loaded at startup; the body is on-demand. Cheap to keep, unless many accumulate. |
| **path-conditional** | `rule` with `paths:` frontmatter | Loaded only when a matching file is in play; full body when it fires. |
| **on-demand** | `skill` / `agent` body, when invoked | Paid per use ― this is what `events` measures at runtime. |
| **tool-schema** | `mcp_tool`, built-in tools | The tool definition injected into the system/tool context. MCP schemas can be very large (the deferred-tool catalog). |

So a surface records its **full static cost** (whole definition), its
**startup cost** (the slice of that text the load mode actually injects at
session start, per the table above), and its **load mode**, and the report
distinguishes "always-on" tax from "per-use" cost. A skill whose body is huge but
is invoked daily is a *body-trim* candidate; a `CLAUDE.md` that is huge is an
*always-on* candidate; a rule that never fires is a *delete* candidate.

## The MCP tool-schema hard case

`mcp_tool` static cost is the one surface whose definition is not a file on disk
― the schema is advertised by the running MCP server. Reading it statically
requires either connecting to the server or finding a cached schema. The adapter
treats this as best-effort: when a schema source is available it is weighed like
any other surface; when it is not, the surface is recorded with an unknown
static cost and the report flags it rather than reporting a false zero. The
runtime side is unaffected ― MCP `tool_use` still shows up in `events`.

**Investigated and found unmeasurable from local data (the honest limit).** None
of the would-be sources exist: `mcp.json` holds only launch config
(`command`/`args`), no schema; there is no on-disk cache of advertised tool
definitions (`mcp-needs-auth-cache.json` is auth state only); the transcript
exposes only the tools that were *used*, so a server's full tool count is unknown
and an *unused* server ― exactly the one worth flagging ― yields no signal at
all. A differential (baseline with vs without a server) is also unavailable
because every project shares the global `mcp.json`. A "tool count × average
schema size" estimate would therefore be a fabrication for the cases that matter,
so the tool does **not** invent one. The honest substitutes it does provide:
per-server **call frequency** (`inventory` / `waste` ― a used vs dead-weight
signal), and the **residual** in `overhead` (an upper bound on system + built-in
tools + all MCP schemas combined). Isolating one server's cost would need runtime
schema access this tool does not have.

## Frontmatter the adapter reads

- `skill`: `name`, `description` (the startup-loaded text ― its weight *is*
  `startup_tokens`), `argument-hint`, `allowed-tools`. Body length feeds the
  on-demand cost. The description is read defensively: a plain or quoted scalar,
  or a block scalar folded from its indented continuation lines; a skill
  declaring none simply costs nothing at startup.
- `rule`: `paths:` (the load condition) and, when present, `description:`.
  Presence of `paths:` sets the load mode to path-conditional; its absence means
  the rule is always loaded. `description:` is frequently absent on real rules ―
  read it defensively, do not rely on it.
- `agent`: `name`, `description` (weighed like a skill's), `tools`, `model`.

Parsing is defensive: unknown frontmatter keys are ignored, missing optional
keys tolerated. A surface the adapter cannot fully parse is still catalogued
(with what it could read) rather than dropped ― an unparseable surface is itself
worth surfacing.

## Identity and the join

Each surface has a stable `(kind, id)` ― e.g. `(skill, git-commit)`,
`(mcp_server, playwright)`, `(rule, spec-sync)`. The same identity is what
`events` carries in `surface_kind` / `surface_id`, so the catalog×usage join
(`surfaces.md`) is a key match. The adapter is responsible for deriving the same
id from both sides: the `skill` surface id from the directory/`name`, and the
matching event id from the invoked skill name in the transcript.

A surface can exist at both global and project scope under one `(kind, id)`. The
catalog stores both rows (keyed with `scope`), but the join resolves to the
**effective surface** ― project shadows global, mirroring Claude Code's own
override ― so one event never matches two surface rows. The full contract is in
`storage.md` "Surface identity, scope, and the effective join".

## The tool's own `config.toml` ― save integrity

This section is about saniwalens's **own** config file (`config_file.rs`), not
the analyzed surfaces above: the same save helpers serve the guided TUI and
`saniwalens web`, so their contract is pinned once, here (PBI
2026-11-30-17).

**Line endings.** The line-based upsert preserves the file's majority line
ending and its trailing-newline presence: re-saving an unchanged value is
byte-identical for a CRLF or newline-less config, not just an LF one. The
documented boundary is a mixed file: it normalizes to its majority side, and a
tie falls to LF (the tool's own convention). Unchanged saves of uniform files
are the byte-for-byte guarantee; a mixed file is normalized, never silently
half-rewritten.

**Permissions.** The web save path (`write_config_file_atomically`) creates its
sibling temp file exclusively (`create_new`) at `0600`, chmods it to the
existing file's mode before the rename, and never widens or narrows what the
user had. A first creation ― no file yet to inherit from ― is fixed at `0600`
by convention. This matches every other private-write path (`src/cli/deliver.rs`,
the apply backups); the adapter repeats the few lines rather than reach above
its layer. The temp file's exclusive creation also means a path pre-planted
under the temp name fails the save instead of capturing the write.

**Symlinks.** A symlink sitting at the config path itself refuses the save
with a message naming the next step (remove the link, keeping the real file,
then save again, or edit by hand). The rename would otherwise replace the
link with a plain file; a planted link must not capture the write. A
symlinked *parent directory* is not refused: it is not the rename's
replacement target.

**Concurrent saves.** In-process saves serialize on one lock, so two
overlapping saves never interleave their temp-write and rename. A save whose
disk content differs from what this process last saved (or last observed while
refusing) fails with an explicit conflict instead of silently dropping the
other writer's edit, and the refusal adopts the observed bytes as the new
baseline: the caller's retry, whose own fresh read includes the external
change, merges and succeeds. The accepted gaps, both spec'd: a first save by
this process has no baseline and cannot detect an edit that predates it, and
an in-process save whose render was read before another in-process save's
write still wins (the web handler is the only in-process writer and re-reads
per request). A file deleted since the last save is recreated, not refused:
there is nothing on disk to clobber. Kill safety is unchanged (atomic rename
until the end); power-loss guarantees (fsync) remain out of scope.
