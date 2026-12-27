# Events Specification

An **event** is one timestamped occurrence the tool extracts from a transcript,
carrying a runtime cost and pointing at the configuration surface it exercises.
Events are the usage half of the catalog×usage model (`architecture.md`). This
spec defines the event kinds, how a *span* (an event with a duration window) is
bounded, how each cost metric is computed, and how two hard cases — context
compaction and meta-skills that drive other skills — are handled. All of it is
**pure** logic over the domain model the adapter produces; it is the tool's
primary test surface (`.claude/rules/tdd.md`).

## Event kinds

Every event has a `kind` and, where applicable, a `surface_kind` / `surface_id`
identifying the configuration surface it exercises (the join key into
`surfaces.md`).

| `kind` | Surface exercised | Span? |
| --- | --- | --- |
| `skill_invocation` | `skill` | yes — work window until the skill's activity ends |
| `agent_spawn` | `agent` | no — point event; its cost is carried by the run it started (below) |
| `tool_use` | `mcp_tool` / `mcp_server` / built-in tool | point event |
| `prompt` | — (user input; raw material for skill extraction) | point event; text referenced, not stored |
| `tool_error` | — (a failed `tool_result`) | point event; friction category in `surface_id`, a short error-text excerpt in `source`, the originating tool name in `model`, the call's target (file_path / command) in `target` |
| `file_edit` | — (an Edit/Write target) | point event; the file's **basename** in `surface_id`, its **full path** in `target` |
| `bash_cmd` | — (a Bash invocation) | point event; the command's leading word in `surface_id`, its **check key** (below) in `target` when it runs a test/build/lint check, the run's outcome in `source` (`ok`, or the friction category it failed with; NULL when no result was seen), what the check itself said in `check_outcome` (same vocabulary; NULL when the run says nothing about the check), `unsandboxed` in `model` when it ran with the sandbox disabled |
| `compaction` | — (a `compact_boundary`) | point marker, used by the context metric |
| `permission_prompt` | `permission` | point event (friction signal) — partly heuristic source |
| `tool_call` | — (any tool call, built-in or MCP, main thread or subagent) | point event; the tool name in `surface_id`, its result (`ok` / `failed` / `denied` — refused before it ran / `pending` — no result recorded yet) in `source`. The trigger a tool-event hook's matcher is counted against (`surfaces.md`) |
| `context_load` | `rule` / `claude_md`, joined by path (below) | point event; the loaded file's **canonical path** in `target`, the file class (`rule` / `claude_md` / `memory`) in `surface_id`, when it loaded (`startup` / `on_demand`) in `source`, the Claude Code version that wrote the record in `model` |

Hook activity is recorded beside the spine, in `hook_runs` (below and
`storage.md`), not as `events` rows.

New kinds are added additively as the adapter learns to recognise new signals
(`session-format.md`); the schema's loose `kind` / `surface_*` columns
(`storage.md`) absorb them without migration.

Two kinds carry caveats that downstream reports must honour:

- **`prompt`** stores a pointer `(source_path, source_line)` to the raw record,
  not the prompt text — the text is recovered on demand by the future
  skill-extraction layer, keeping personal data out of the store (`storage.md`,
  `.claude/rules/session-data-privacy.md`). This reserves the
  prompt-clustering capability now so it survives transcript rotation.
- **`permission_prompt`** is counted from the denial marker a denying entry
  carries, falling back to denial text where there is none (`session-format.md`).
  The marked half is as structural as any other kind; the fallback half is not,
  so the friction wedge built on it (`surfaces.md`) stays labelled
  lower-confidence — a transcript written before the marker existed is still
  counted by an English phrase alone.
- **`tool_error`** keeps a short, bounded **excerpt** of the error text — unlike
  `prompt`, which stores only a pointer. The asymmetry is deliberate: prompt text
  is large and wholesale-sensitive and is needed in full only by a later layer,
  so a pointer defers the cost; an error excerpt is small and its *value is the
  concrete instance* (the actual failing path), which a report shows directly.
  It lives only in the local store (gitignored, never committed), so the privacy
  rule — no real data in the repo — still holds.

- **`file_edit`** stores the basename *and* the full path because the two answer
  different questions. A hotspot ranking wants the basename — it is the name a
  human recognises, and collapsing every `route.ts` into one row is the point.
  The name is taken on **either separator** (`core::path::basename`): a
  transcript spells paths the way the machine that wrote it does, and the same
  file arrives both ways within one session. Cutting on `/` alone left a
  backslash path standing in for the name and let one file compete against
  itself for a hotspot slot, so the list ranked spellings rather than files.
  Thrash detection wants the opposite: an episode claims *one agent kept retrying
  this one file*, so it must distinguish two same-named files, and two sessions
  editing one file in parallel. Keeping only the basename made those
  indistinguishable and let `stuck` report parallel work as an agent stuck in a
  loop. Detection therefore groups on `(session_id, path)` — the session implies
  the project, and the path is unique within it (`core::thrash`). The deliberate
  cost: thrash continuing across a resume or `/clear` splits into one episode per
  session. A split under-reports a real burst; a merge invents one that never
  happened, and the merge is what makes the report untrustworthy.

- **`context_load`** is one config file entering the context: every file a
  session starts with, and every `paths:`-conditional rule or subdirectory
  `CLAUDE.md` loaded later because a matching file was touched
  (`session-format.md`). Its identity is the **path**, not a `(kind, id)`: the
  transcript names a file, and only the catalog knows which surface that file
  is. So `surface_kind` stays NULL and the join resolves `target` against the
  catalog's canonical path at read time (`storage.md` `context_loads` view) —
  a rule that is renamed, moved between scopes or deleted keeps its load
  history under the path it had, instead of an id frozen at ingest that the
  catalog may no longer contain. Loads read from a subagent's transcript are
  the parent session's events: the rule fired inside that session's work, and
  some rules only ever fire inside a subagent. A file loaded inside a worktree
  checkout of the session's repository — the one it started in, or one it entered
  later — is recorded as the same file in the parent checkout, the
  way the session itself is folded onto the parent project (`storage.md`
  "Project normalization"): the catalog is scanned at the parent's root, so an
  unfolded path would miss it while the session still counted as observed,
  and the rule would read as never firing. A file loaded again in the same
  session (after a compaction) is a second event, because its tokens are paid
  again.

  What a load costs is the file's static weight, once per load — the catalog
  figure (`config-format.md`), not a measurement; no record reports the tokens
  an injection added.

- **`bash_cmd`** carries three details beyond the leading word, each answering
  a question the leading word cannot. The **check key** names *which check* a
  command ran, so two runs of one check compare equal however they were
  spelled; the **outcome** says whether the run failed and the **check
  outcome** whether the check did — two facts, because a run the sandbox
  refused failed while the check it carried never reported, and the retry
  count needs the first while the loop detector needs the second; the
  **sandbox flag** says it ran outside the sandbox, so a retry can be told
  from a first attempt. The full command is not stored — the key is all either
  detector needs, and the failing command of a broken run is already in its
  `tool_error` row's `target`.

A `hook` emits no event row of its own — it is counted from the `tool_call`
(or prompt / session) rows its trigger selects, and its runs live in
`hook_runs` — and `rule` / `claude_md` emitted none before Claude Code wrote
load records. That is expected, not missing data; `surfaces.md` classifies them
so an absence of events is never read as disuse.

## Hook runs

A **hook run** is one trace Claude Code left of a hook doing something: a block,
a failure, a recorded success, or context it injected (`session-format.md`). It
carries the hook's event, the value its matcher was tested against (`subject` —
the tool name for a tool event), the command when recorded, an **outcome**
(`blocked` / `error` / `ok` / `context`), and whatever the trace measured: exit
code, `duration_ms`, and `context_tokens` (the injected text weighed like config
text, `config-format.md`).

Runs are **not** a fire count — a silent pass leaves none — so they never stand
in for uses; the trigger does (`surfaces.md`). Per hook the core rolls them up
(`core::hook::rollup`):

| Metric | Definition |
| --- | --- |
| `triggers` | Occurrences its matcher selects in the window — the uses figure; unknown for an event with no countable trigger |
| `blocks` / block rate | `blocked` runs, and blocks over triggers (no rate without a known trigger) |
| `errors` | `error` runs — the hook itself failed (non-blocking) |
| duration total / p50 / p95 | Over runs that recorded `duration_ms`. Only failures, recorded successes and stop-hook summaries carry one, so this is the wall-clock tax of the runs that were *seen*, labelled with how many measured |
| context tokens | Sum of `context_tokens`, with the injection count |

**Always-on context.** A `UserPromptSubmit` or `SessionStart` hook that injects
context does so on every prompt or every session — the same kind of cost as an
always-on rule, only paid per turn. Its rollup reports the mean tokens per
injection and the share of triggers that injected, so a hook adding a few
hundred tokens to every prompt is read as the standing tax it is.

### What a block costs

A blocked call is not the end of the work: the agent rewrites it and tries
again. Its cost is measured per block as **retry calls** — the tool calls issued
after the block was seen (a call sent alongside the blocked one, in the same
response, was already on its way and is no retry) up to and including the first later call of the *same tool* that
succeeded (`core::hook::retry_calls`), within the transcript — main thread or
subagent — the block happened in. The search gives up at the next human turn
(the user took over, or the intent changed), at the end of the transcript, and
at a same-tool call with no result yet (a session analyzed mid-call), which
would otherwise pass for a success; such a block is **unresolved** and carries
no figure rather than a guess.

This is a heuristic, labelled so: "the same tool succeeded" stands in for "the
same intent passed", which the transcript cannot express. It over-counts when
the agent detours through unrelated calls before retrying, and under-counts
when the next same-tool call does something else entirely. It ranks which
guards the agent keeps tripping over and how much each trip costs; it does not
bill.

### A check that keeps failing is thrash too

File thrash catches an agent re-editing one file; it misses the same struggle
seen from the other side — one check (`cargo test`, `just check`) run, failing,
an edit, run again, failing again. The user's own rule caps that at three fix
rounds before asking, so a check still failing after three fix attempts — four
failing runs with edits between them — is the signal (`core::thrash`).

The **check key** is the command normalised to the runner and its subcommand
(`cargo test`, `just check`, `npm run lint`): each `&&` / `;` / `|` segment has
its directory changes, environment assignments, redirections and wrappers
(`timeout`, `env`, `nix develop -c`) stripped — separators inside quotes or
escaped do not split, so a message that merely mentions a check
(`jj describe -m "fix; cargo test passes"`) is not read as running it, and a
heredoc body is data, not commands — and every segment that invokes a
**known check runner** contributes its key; a compound command keys on all of
them in order. Flags and targets are dropped (`cargo test -p a` and
`cargo test --lib` are one check) because a loop that narrows its target while
still failing is the same loop. The runner list is curated and therefore a
heuristic: a command not on it never forms a loop, which keeps `rg` exiting 1
on no match — a non-failure that edits naturally surround — out of the signal.
An unrecognised runner is an under-report, never a false loop.

An **episode** is grouped per `(session, check key)`, for the same reason file
thrash groups per session: parallel sessions running one check must not merge
into one agent looping. In transcript order, a failing run opens an episode —
it is the problem, not a fix attempt, so it is no round however much was edited
before it; each later failing run is a **round** when at least one file was edited since
the previous failing run, and a bare re-run otherwise (counted in `failures`,
not in `rounds` — re-running unchanged code is not a fix attempt). A passing
run of that check closes the episode as **resolved**; the end of the session
closes it **unresolved**. A run whose outcome was never seen is skipped rather
than read as either.

A check's outcome is not always its exit status. Agents routinely run checks as
`cargo test 2>&1 | tail -20`, and a pipeline's status is its last command's, so
the transcript records success while the output shows the runner failing — in
the observed data about a quarter of piped check runs. Taken at face value those
runs close every loop they belong to, which hides exactly the episodes this
signal exists for. So for a check run whose exit was clean, the runner's own
summary line decides (`core::friction::masked_failure` — `test result: FAILED`,
a non-zero `N fail`, `error[E…]`, `error TS…`, a failed `just` recipe), and
that overriding outcome is what `bash_cmd.check_outcome` stores. The converse holds
too: a recorded failure is the check's only when the check is the command's
last segment. After `| grep FAILED` or `&& rg …` the status is that command's —
`grep` exits 1 precisely when a passing run printed nothing to match — so the
failure is taken from the runner's output alone, and is unknown without it. So
is a failure the check could not have produced — a missing path, a sandbox
refusal, a hook block, a stop: `cd /missing && cargo test` ran no tests
(`ErrorCategory::is_check_failure`). Separators inside a redirection
(`2>&1`, `&>`) separate nothing, and a comment runs nothing. Likewise only
directory changes and environment setup may precede the check: after
`false && cargo test` the status may be `false`'s, with no test run. An or-list
(`cargo test || true`) decouples the status from the check in both directions,
so only the runner's output can speak for it, and so does a job sent to the
background with a lone `&`, whose status the command never waits for. It is a lexical
heuristic over runner output, asked only of check runs, never of arbitrary
commands, and a failure it misses errs towards closing a loop, not inventing
one.

Episodes of at least `MIN_CHECK_ROUNDS` (3) rounds are kept; the threshold is a
parameter of the detector so tests pin it.

### An unsandboxed retry is the cost of a sandbox refusal

The sandbox's friction does not end at the failure: the agent's usual answer is
to run the command again with the sandbox disabled, which costs a turn and runs
the command unprotected. A Bash run is an **unsandboxed retry** when it ran with
the sandbox disabled and the previous Bash run *in the same session* ran inside
it and failed (`core::thrash::count_unsandboxed_retries`). The flag is
structural; the causal link — that the failure prompted the retry — is
inferred from adjacency, so the count is an upper bound on retries the sandbox
actually caused. The subset whose preceding failure was itself classified as a
sandbox denial is reported beside it, and that is the figure an allowlist entry
would remove.

A **span** is an event with a duration window — currently `skill_invocation`.
The rest of this spec is mostly about spans, since that is where boundary and
attribution subtlety lives. Point events carry only an instant and their own
cost.

## Span boundaries

A span starts at its invocation. It ends at the **earliest** of:

1. the next **human turn** in the session;
2. the next **sibling** invocation (an invocation that is not a child of this
   span — see meta-skills below);
3. a record following an **idle gap** longer than `IDLE_GAP` from the previous
   record (active work has ended);
4. the **end of the session**.

Rules 2–4 exist because rule 1 alone is insufficient. The naive definition
(end = next human turn only) let a span run to the end of the session whenever no
human turn followed, sweeping in unrelated tokens — observed: a `doc-check` span
absorbing ~580k output tokens of later, unrelated work. Rules 2 and 3 close the
span at the next real boundary; rule 4 bounds the trailing case. A span closed
only by rule 4 has a `duration_sec` that is a lower bound (the session may have
ended mid-work), so reports flag trailing spans rather than trusting their
wall-clock.

`IDLE_GAP` is a tuning constant injected into the core (not hard-wired), so
tests pin it.

## Meta-skills and nesting — intentionally flat

Some skills drive other skills (`loop` repeatedly invokes `git-commit`,
`code-review`, …). It is tempting to treat those inner calls as **children** of
the driver and nest them under a `parent_id`. We deliberately do **not**, because
the transcript gives no signal to do it correctly.

Empirically, a meta-skill's "children" are recorded exactly like sequential
top-level commands: each appears as its own `slash` invocation with its **own
distinct `promptId`** — not the driver's, not a tool-path call, not a sidechain.
There is no structural marker (`source`, `promptId`, nesting depth) that
distinguishes "a skill `loop` ran" from "a skill the user ran next". Inferring
nesting would require a fragile time-window or a hard-coded list of meta-skills.

So the model stays flat: each invocation is its own span, and the boundary rules
(next human turn / next skill / idle gap) apply uniformly. This is not a loss of
accuracy — a child's cost is correctly attributed to the child (`git-commit`'s
tokens land on `git-commit`); the driver's own small span reflects that it is an
orchestrator, not the place the work happened. Reports therefore never
double-count, and need no parent-inclusive/exclusive distinction.

The one thing that *is* attributable across the boundary is subagent cost, which
carries a real join key — see below.

## Metrics

Each metric is computed from the records strictly within the event/span.

| Metric | Definition |
| --- | --- |
| `out_tokens` | Sum of `out_tokens` over the span's `assistant` records. Each record carries only the output it is the first to report, so the sum counts every API response once however many records it was written as; see "One message, several records" below. |
| `ctx_growth` | **Compaction-safe** context consumption: the sum of *positive* differences in prompt size between consecutive `assistant` records. Decreases (compaction, cache eviction) are clipped to zero. |
| `ctx_start` | Prompt size at the span's first `assistant` record — *where this skill ran*, not where the session began. See "The session-start context is its own event" below. |
| `ctx_peak` | Maximum prompt size across the span's `assistant` records. |
| `duration_sec` | Last minus first record `timestamp` within the span. Zero when fewer than two timestamped records. |
| `sub_tokens` | Tokens from subagents attributed to this span (below). |
| `sub_agent_count` | Number of subagents attributed. |
| `sub_tokens_estimated` | True when any attributed subagent was equally split (below). |
| `model` | Representative model: the first `assistant` record whose model is **not** `<synthetic>`. NULL if none qualifies. |

### One message, several records

An `assistant` record is one transcript line, and one API response is written
as several lines whose usage objects repeat or accumulate the same output
(`session-format.md`). Summed naively, a response is charged once per line —
and the factor varies by skill (how often the model thinks before it acts), so
the error reorders skill rankings rather than merely inflating every figure.

The core does not see this. The adapter reconciles the lines of a response as
it parses, so each record's `out_tokens` is only the output that record is the
first to report; the core sums records exactly as the definition above says
and every response lands once. This keeps the layout knowledge where the
format-isolation rule wants it, and it also settles the boundary case: when a
span closes between two lines of one response (the response thought inside
one skill and then invoked the next), the output is charged to the span that
saw it first, never to both. Every line still yields a record, so
`ctx_growth`, `ctx_start`, `ctx_peak` and `duration_sec` see the same
timestamps and prompt sizes they always did.

### Why `ctx_growth`, not max-minus-start

The intuitive "context consumed" is `ctx_peak − ctx_start`, but prompt size is
not monotonic: when a session compacts (observed ~1,000,000 → ~49,000 within one
file, marked by a `compact_boundary` record — `session-format.md`), `ctx_peak`
keeps crediting the pre-compaction peak long after that context was released, and
a span opening just after a peak can show a near-zero or negative figure. Summing
only the positive step-to-step increments counts what the span actually *added*
to the running context and is robust to mid-span compaction. `ctx_start` and
`ctx_peak` are stored alongside so the raw shape stays inspectable and
`ctx_growth` is auditable rather than opaque. The `compact_boundary` markers may
additionally be used to split or annotate a span; at minimum the metric must not
assume monotonic prompt size.

### The session-start context is its own event

A span's `ctx_start` answers "how much context was loaded when this skill ran",
which is a *span* property. The always-on floor (`surfaces.md`) needs a different
question answered — "how much context did this session begin with" — and the two
diverge sharply: a session that only invokes a skill after a long conversation
has a span `ctx_start` in the hundreds of thousands while having started lean.
Minimising span `ctx_start` therefore does not converge on the floor; it converges
on whichever session happened to invoke a skill early.

So the session start is extracted separately, as one `session_start` event per
session carrying the prompt size of the session's **first** `assistant` record
(`core::span::session_start_ctx`). A transcript with no `assistant` record yields
no event — the session contributes no observation rather than a zero that would
sink every minimum it entered.

This remains a *lower bound* per observation: a resumed session's first record
already carries the restored context, so its start overstates a fresh one. Taking
the minimum across a project's sessions is what filters those out, which is why
the session count travels with the floor in reports — one observation cannot be
distinguished from one resumed session.

## Subagent runs

A **run** is one execution of one agent type, extracted from its own transcript
plus the sidecar beside it (`session-format.md`). It is a first-class persisted
row (`storage.md`), not an intermediate, because the session-level total answers
only *how much* subagent work cost — never *whose*. Two agents with similar
spawn counts can differ by an order of magnitude in output, and the spawn count
alone cannot tell them apart; without runs, the largest figure in the report is
the one nothing can be done about.

A run carries the agent type, its own output tokens and prompt tokens, the model
it **ran on** and the model it was **asked for**, its depth in the spawn tree,
and the ids that link it back: its own `tool_use_id`, its parent run, and the
**root** `tool_use_id` its tree started at (`core::subagent`).

- **Ran on vs asked for are two facts.** The sidecar records the model the
  spawning call named (an alias such as `opus`, or `inherit`, or nothing); the
  run's own transcript records the model that actually answered. Only the second
  says what the tokens cost; only the first says whether anyone chose it.
  Collapsing them would hide exactly the case worth seeing — a run that nobody
  pinned and that silently ran on the main loop's model.
- **Prompt tokens are summed once per response.** A run's `prompt_tokens` is the
  sum, over its API responses, of the full prompt each one was sent (uncached,
  cache-read and cache-written input together). Output alone undersells a
  subagent: most of what it costs is re-reading its own growing context, and
  that is where a cheaper model tier pays off.

- **Every run counts once, at its own cost, whatever its depth.** A nested run
  is the agent that wrote those tokens; folding it into its parent's type would
  bill an agent that only delegated. So the per-agent rows sum exactly to the
  session-level total — for every session whose runs could be extracted. A
  session analyzed before runs were extracted keeps its total, but once Claude
  Code has pruned its transcripts its runs are gone for good, so a store can
  hold rows for only part of its total; reports reconcile the two and label
  the rows a partial split (`core::subagent::SplitCoverage`, `cli.md`'s
  reporting-honesty rules).
- **A run whose agent type is unknown** (no sidecar) is kept, grouped under
  "unknown". Dropping it would silently break that sum; guessing a type would
  be worse.
- **The root link is what crosses the boundary.** A nested run's own
  `tool_use_id` names a call inside its *parent's* transcript, which no
  main-thread span contains. Walking `parent_agent_id` to the tree's root gives
  the one call the main thread actually made, so a subtree's cost lands on the
  main-thread work that caused it. A broken chain (missing parent, or a cycle in
  malformed input) leaves the run unrooted and unattributed rather than charged
  to an arbitrary spawn.

## Subagent attribution

A span's `sub_tokens` is the cost of the runs it spawned. The join is tried at
two precisions, and falls back only when it must:

1. **By spawn call.** A run rooted at a known `Agent` call is attributed to the
   one span whose window contains that call. Spans do not overlap, so this
   claims at most one span: the attribution is exact and is **never** flagged
   estimated.
2. **By turn.** Used **only when the run carries no call id at all** — an older
   transcript with no sidecar. Then only `promptId` is left, and it identifies
   the turn rather than the spawn: the run is claimed by every span that spawned
   anything in that turn, and when more than one competes they **split its tokens
   equally** and are each marked `sub_tokens_estimated`. A single claimant is not
   flagged: the flag means *this figure was split*, which is what the metrics
   table above defines it as.

The precisions are selected by what the run *knows*, never by whether the exact
join happened to hit. Once a run carries a call id the turn join is never used
for it, in either failing case:

- **Its rooted call sits in no span.** The root already says which call spawned
  it, so no span containing that call means it was spawned outside every span.
- **Its parent chain is broken** (a missing parent, or a cycle in malformed
  input), so it has no root. The call id still shows it was spawned by another
  subagent rather than from the main thread.

Retrying by turn in either case would charge the run to whichever unrelated span
happened to spawn something in the same turn — the exact error the call id
exists to prevent.

A run matching no span (spawned outside any skill, or unrooted) is not
attributed per-span; it still counts in the session-level total, which is exact
and needs no join.

Equal-split is a deliberate approximation — this tool ranks, it does not bill
(`architecture.md`) — and its worst-case error is bounded by the spread of the
competing runs' sizes. The flag, not false precision, is the mitigation, and it
now marks only the runs that genuinely could not be resolved.

### The spawn event carries the run's cost

An `agent_spawn` event and a run describe one subagent from opposite sides: the
event is what the main thread *did*, the run is what it *cost*. They are joined
by the spawn call's id, so the event's `out_tokens` is the run's own output and
its `sub_tokens` the output of everything that run spawned in turn. A spawn
whose run is missing keeps zeros rather than borrowing another's figures.

This is why the spawn stays a point event rather than growing a window: its cost
is measured in the subagent's transcript, not inferred from main-thread records
inside a guessed boundary.

### Model choice at spawn

Every subagent runs on *some* model; the question a configuration can act on is
**who chose it**. An `agent_spawn` event therefore keeps two models of its own:
the one its call **requested** (the `Agent` input's model, as the caller wrote
it — absent when the call named none) and the **caller's** model, the
main-loop model of the turn that made the call. Joined to its run's model and to
the `model` its agent's definition pins (the catalog's agent attributes,
`surfaces.md`), each spawn is classified (`core::subagent::ModelChoice`):

| Choice | When |
| --- | --- |
| `explicit` | The call named a model. |
| `agent_default` | The call named none and the agent's definition pins one — or, with no pin on record, the run ran on a model other than the caller's, so a built-in default picked it. |
| `inherited` | The call named none (or asked to `inherit`), no definition pins one, and the run ran on the caller's model — the main loop's tier was spent on the subagent by default. |
| `unknown` | The call named none, nothing pins one, and there is nothing to compare — no run is left to say what it ran on, or the caller's model is unknown. |

The pin is consulted before the model comparison because the comparison alone
cannot tell a definition that pins the main loop's own tier from no pin at all:
both run on the caller's model. The pin is read from today's definition (the
effective one for the spawn's project) — the catalog keeps no history, so a pin
added later reclassifies earlier spawns.

`inherited` is the share that matters: it is main-loop spend nobody decided on,
and the place a per-task tier (an explicit `model`, or one pinned in the agent's
definition — `surfaces.md`) would cut cost. The classification compares full
model ids, never tier names, so it holds for any model family. The requested
model is kept as written — not the run's sidecar — because the call is what the
caller controls; a hook that rewrites the input before launch shows up as a run
whose sidecar names a model the call did not.

Only main-thread calls are classified: a nested spawn's call lives in its
parent's transcript, outside the events spine. Nested runs still appear in the
per-agent × model cost rollup, which is built from runs.

### Per-span attribution is window-bounded, not authoritative

Attribution joins a subagent to the span whose window contains its `Agent`
spawn. Under the flat-span model a span's window can stretch past the skill's
own work (until the next human turn / skill / idle gap), so it can absorb
subagents spawned by *later, same-window* activity. Observed in real data: a
`git-commit` span — `git-commit` spawns no agents — picked up several agents
that ran after the commit in the same turn. There is no transcript marker for
"the skill returned", so this cannot be tightened structurally.

Joining by the spawn call instead of the turn does not fix this: the call is
inside the window either way, so the window is still the thing being trusted.
What it fixes is the *other* half — a span that spawned nothing in that turn no
longer takes a share.

Therefore `events.sub_tokens` is recorded per span (queryable, and exact for
skills that genuinely spawn their own agents) but is **not rolled up into the
per-skill report**, where it would over-count. The authoritative subagent figure
is the **session-level total** (`sessions.sub_tokens`), which is exact — every
subagent run counted once, no window guess involved — and the per-agent split of
that total (`subagent_runs`) is exact for the same reason wherever it exists.
The two are recorded separately, so the split can cover only part of the total
in a store that outlived the transcripts behind it; see the runs section above.

## Prompt cache

Every request re-sends the whole prompt, and what it costs depends on how much
of that prompt the API could **read** from its cache rather than **write** into
it again or take **uncached**. A context-size figure cannot see this: a session
whose cache keeps breaking pays for the same tokens over and over at the write
rate while its prompt size looks unremarkable. So the cache is measured on its
own, per **main-thread API request** (`core::cache`).

A request is one API response, not one transcript line: the adapter keeps the
first line of each response id and drops the repeats (the "one message, several
records" rule above — every line of a response carries the same cache figures,
so a later line adds nothing). Locally generated turns are not requests and are
dropped. Subagent transcripts are not read here: each subagent builds its own
cache from its own prompt, so mixing its requests into the main thread's
sequence would make every spawn look like a break.

Each request carries `cache_read`, `cache_write_5m`, `cache_write_1h` and
`uncached` tokens, the cache lifetime it asked for, and the identity of its
request shape (the tool definitions and system blocks it was sent with).

| Metric | Definition |
| --- | --- |
| hit rate | `cache_read / (cache_read + cache_write + uncached)` summed over the requests in scope — a share of prompt tokens, not of requests, because one break of a large prompt matters more than many small hits. |
| 1h write share | `cache_write_1h / cache_write`. A 1-hour write costs more than a 5-minute one, so a high share is only worth it when idle gaps actually exceed five minutes. |
| rebuilt tokens | For a **break** (below): the tokens the previous request had cached that this one had to write again — `min(prev(cache_read + cache_write) − cache_read, cache_write)`. This is the cost of the break, separate from the new tokens the turn would have written anyway. The cap matters after a compaction: the prompt shrank, so most of the old prefix was dropped rather than re-paid, and counting all of it would rank compaction by tokens nobody wrote. |
| re-cached after idle | Rebuilt tokens of breaks whose cause is `idle_expired`. |

### When the cache broke

A request **breaks** the cache when it reads less than `MIN_REUSE` (a tuning
constant, half) of what the previous request had cached. Real sessions are
sharply bimodal — a request reuses all of the previous prefix or almost none of
it — so the threshold only has to separate the two modes, and a request that
trims a little (thinking cleared from history) is not a break. The first request
of a session has nothing to compare against and is never a break; its writes
are the session's cold start.

A break is given the **one** most likely cause, checked in this order, because
several can coincide and the first one alone would have broken the cache:

1. `idle_expired` — the gap since the previous request exceeds that request's
   cache lifetime (the one it asked for; else the one it wrote with; else, for
   a pure hit that shows neither, the last lifetime seen in the session; else
   five minutes). A pure hit inherits rather than defaulting, or every hit would
   look like a switch to five minutes and the next write like a switch back. Nothing else needs explaining: an expired cache is
   gone whatever else changed.
2. `model_switch` — the model differs from the previous request's; caches are
   per model.
3. `ttl_changed` — the request's cache lifetime differs from the previous
   request's. Observed: a session's early requests written with the 5-minute
   lifetime, then a switch to 1-hour that read nothing back. This is the
   likeliest explanation the transcript offers, not a documented rule, which is
   why it ranks below the two causes that certainly discard the cache.
4. `compaction` — a compaction happened between the two requests and rewrote
   the history.
5. `tools_changed` — the request shape changed and its tool list differs.
6. `system_changed` — the request shape changed and only the system blocks
   differ.
7. `shape_changed` — the shape id changed but the shapes themselves were not
   recorded, so what changed is unknown.
8. `unknown` — none of the above was observed.

Idle comes first even when a compaction coincides, because upstream compacts an
idle session on purpose once its cache has expired: the compaction is the
consequence, the idle gap the cause.

### Which surfaces break it

The per-session cause is what `/cost` already shows; the cross-session question
is *which configuration keeps breaking the cache*. A `tools_changed` break names
the tools added, removed or redefined (same name, different definition) between
the two shapes, each mapped to a surface: an
MCP tool to its `mcp_server`, any other tool to `tool` (a built-in or deferred
tool loaded mid-session). An MCP server that connects late, or a deferred tool
loaded on demand, changes the tool list and therefore the cached prefix; ranking
those surfaces across sessions is what turns a per-session miss into a config
fix. A break with several changed surfaces credits its rebuilt tokens to each, so
per-surface figures rank surfaces and are not summed.

Shape changes are attributed only on breaks. Most shape changes in real data do
not break the cache (a deferred tool can be appended after the cached prefix),
so counting every change would blame surfaces for costs they did not cause.
Announcements that a tool or an MCP server's instructions became available are
not a cause on their own either: they are appended as messages, after the
cached prefix, and when they do bring a new tool definition into the request the
shape diff above sees it.

## Determinism

The core takes the session's records plus tuning constants (`IDLE_GAP`, `MIN_REUSE`) and
returns events with no hidden inputs — no clock reads, no randomness. Identical
records in always produce identical events out, so every rule above is pinned by
a fixture test.
