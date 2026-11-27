---
paths:
  - "src/**/*.rs"
  - "docs/specs/**/*.md"
---

# Spec Sync ― Update `docs/specs/` Together With Code

The specs under `docs/specs/` capture **design intent** (the *why* and the
contract). When code drifts and the spec is not updated in the same change, the
spec turns into misinformation that future you (or a coding agent) will rely on.
Treat the spec as part of the source ― not as documentation that "someone will
fix later."

## Code → Spec Map

The mapping is convention-based, by **concern**, not by an enumerated module
list (the module layout is still emerging ― do not pin it down here
prematurely). A change to code maps to the spec that owns its concern:

| Concern in code | Owning spec |
| --- | --- |
| Raw transcript parsing (record types, field names, file layout) | `docs/specs/session-format.md` |
| Config parsing (skills, rules, `settings.json`, MCP schemas, `CLAUDE.md`) and static-cost weighing | `docs/specs/config-format.md` |
| Harness dispatch (`Harness::analyze`), per-harness input routes, and analyzer-version keys (the analyze seam) | `docs/specs/harness.md` |
| Event extraction, metric computation, span/nesting, subagent attribution (the pure core) | `docs/specs/events.md` |
| The configuration-surface catalog and the cost×usage join (optimization wedges) | `docs/specs/surfaces.md` |
| Pure shaping of fetched rows (the trend two-window joins: pairing, ordering, deltas; position owned by `.claude/rules/pure-join-placement.md` and `docs/specs/architecture.md`) | `docs/specs/cli.md` |
| SQLite schema, incremental ingest, idempotency (the store layer) | `docs/specs/storage.md` |
| CLI commands, flags, time bucketing, output formats | `docs/specs/cli.md` |
| Web GUI (`saniwalens web`, HTTP adapter, auth/security, API endpoints, embedded UI assets) | `docs/specs/web.md` |
| Layer boundaries, two-stage flow, resilience to upstream format changes (cross-cutting) | `docs/specs/architecture.md` |

If a change spans concerns, update each owning spec. If you can't find an owning
spec, list `docs/specs/` and pick the closest topic before assuming none fits.

## When the spec MUST change in the same task

A code edit requires a spec edit when it changes anything the spec already
documents:

- **Public surface**: CLI commands/flags, the SQLite schema (table/column names
  and types), public function/type/enum names the spec refers to by name.
- **Analysis semantics**: event/span start-end rules, how a metric is computed
  (`out_tokens`, `ctx_growth`, `duration_sec`, `sub_tokens`, `sub_agent_count`,
  surface `static_tokens`), subagent attribution, surface detection and the
  cost×usage join, time bucketing, timezone.
- **Architecture**: the layer split, what crosses a layer boundary, the
  two-stage flow.
- **Diagrams**: any Mermaid node that names a function, type, table, or file
  you just renamed or removed.
- **Prose references**: renaming or moving a file dangles every prose path
  that named it, in src doc comments, `docs/specs/`, `.claude/rules/`, README,
  and AGENTS. The gate (`tests/prose_reference_gate.rs`) scans the current
  prose only ― `docs/specs/*.md`, `.claude/rules/*.md`, `README.md`, and
  `AGENTS.md` ― and its scan-list test classifies every scanned file from
  root-relative path components, so a checkout path that spells `pbi` or
  `docs/pr`, a separator, or a lookalike name (`docs/privacy.md`,
  `pbi-notes.md`, `docs/specs-history/`) cannot move a file between current
  prose and history. `docs/pr`, `docs/exploration`, `pbi/`, and `CHANGELOG.md`
  are history and out of scope. Backticked `.rs` anchors in the current prose
  fail the gate mechanically; doc comments and non-path prose are invisible to
  it and still need the grep.

## When the spec does NOT need to change

Spec-clean edits: bug fixes preserving the documented contract, internal
refactors invisible from outside the module, test additions, comment/formatting,
performance work with no behavior or surface change. If unsure, default to
updating ― a small unnecessary edit costs far less than stale docs.

## How to update the spec

Edit the relevant existing section in place; do not append a new section at the
end. Lead with **why** ― for "what" details, link into the source
(`see {file}.rs`). When a documented name is renamed or removed, grep
`docs/specs/` for the old name before finishing ― Mermaid diagrams embed names
as plain strings and slip past `cargo check`; backticked `.rs` paths are
prose, not symbols, so the reference gate (`tests/prose_reference_gate.rs`)
is the guarantee that catches the dangling ones.

## Anti-patterns

- No "being updated, see #1234" stubs. Either update the spec or revert the code.
- No TODO comments parked in the spec ― spec TODOs become permanent.
- Don't duplicate a doc comment verbatim; the spec adds the context the comment
  cannot (why this design beat alternatives, what it deliberately omits).
