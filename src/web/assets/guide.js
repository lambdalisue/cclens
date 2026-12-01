/**
 * Guided navigation: the pure mapping from what the page knows to the one
 * next step it recommends. No imports and no DOM, so the whole table is
 * testable from a page evaluation (the repo has no JS unit runner).
 *
 * Every next step names the workflow band step that hosts it (`step`) and how
 * it is offered (`kind`): `action` is a button the guide renders, `inline`
 * marks a control the current tab already shows (Generate plan on Optimize),
 * and `wait` is a status line with no button because nothing useful can be
 * clicked until the running job ends.
 */

const DEEP_DIVE_TABS = ["trend", "friction", "usage", "prompts", "sql"];

const ANALYZE_IDS = new Set(["run_analyze", "reanalyze"]);

const STEP_OF = {
  run_analyze: "prepare",
  reanalyze: "prepare",
  wait_analyze: "prepare",
  retry_analyze: "prepare",
  open_settings: "prepare",
  copy_cli: "prepare",
  switch_harness: "prepare",
  reload: "prepare",
  open_health: "read",
  open_dig: "dig",
  open_optimize: "optimize",
  generate_plan: "optimize",
  preview_briefing: "optimize",
  wait_plan: "optimize",
  review_plan: "optimize",
  apply_plan: "optimize",
};

const WAIT_IDS = new Set(["wait_analyze", "wait_plan"]);
const OPTIMIZE_INLINE_IDS = new Set(["generate_plan", "preview_briefing", "apply_plan"]);

/**
 * Fold the page's data into one app state:
 * `unknown | no_store | empty | running | failed | done | findings | healthy |
 * planning | planned`.
 *
 * A job in flight or just failed outranks the store, because the store still
 * shows the previous run. `done` means fresh results nobody has opened yet:
 * `freshResults` (an analyze finished on this page and its health check is
 * unread) outranks any plan, since that plan was built on the data the
 * analyze just replaced. Without it a plan still counts as the latest work.
 * Once the health check was opened the state splits on whether anything was
 * flagged.
 */
export function deriveAppStatus({
  meta,
  analyzePhase,
  freshResults,
  healthVisited,
  findings,
  planStatus,
  hasPlanResult,
} = {}) {
  if (analyzePhase === "running") return "running";
  if (analyzePhase === "failed") return "failed";
  if (!meta) return "unknown";
  if (!meta.store_exists) return "no_store";
  if (!(Number(meta.session_count) > 0)) return "empty";
  if (freshResults) return "done";
  if (planStatus === "running") return "planning";
  if (hasPlanResult) return "planned";
  if (!healthVisited) return "done";
  return Number(findings) > 0 ? "findings" : "healthy";
}

/** The way around an analyze the server will refuse, or null when it can run. */
function analyzeDetour(blocked) {
  if (blocked === "frozen") return "copy_cli";
  if (blocked === "harness_locked") return "switch_harness";
  return null;
}

/**
 * Before (re-)analyzing: a frozen server's terminal command comes first (its
 * Settings cannot save), then a broken `config.toml`, which Settings repairs
 * and which would otherwise fail the CLI route and leave profiles unread.
 */
function prepareStep(blocked, configError, fallback) {
  if (blocked === "frozen") return "copy_cli";
  if (configError) return "open_settings";
  return analyzeDetour(blocked) || fallback;
}

function planOnOptimize(blocked) {
  return blocked === "frozen" ? "preview_briefing" : "generate_plan";
}

function nextId({ status, blocked, configError, tab }) {
  switch (status) {
    case "no_store":
    case "empty":
      return prepareStep(blocked, configError, "run_analyze");
    case "running":
      return "wait_analyze";
    case "failed":
      return prepareStep(blocked, configError, "retry_analyze");
    case "done":
      return "open_health";
    case "findings":
      return tab === "optimize" ? planOnOptimize(blocked) : "open_optimize";
    case "healthy":
      // Nothing flagged: dig first, then optimize; once on Optimize the plan
      // run is the step, never a jump back to the dig tabs.
      if (tab === "optimize") return planOnOptimize(blocked);
      return DEEP_DIVE_TABS.includes(tab) ? "open_optimize" : "open_dig";
    case "planning":
      return "wait_plan";
    case "planned":
      return tab === "optimize" ? "apply_plan" : "review_plan";
    default:
      // Reloading re-derives every input, so it is safe from any state.
      return "reload";
  }
}

/**
 * The single next step for `{ status, blocked, configError, tab }`, where
 * `blocked` is `"frozen" | "harness_locked" | null` and `configError` says
 * `/api/meta` reported an unreadable `config.toml`. Every analyze failure
 * is retryable (its classified categories all are), so a failed run retries
 * unless the config needs fixing first.
 */
export function nextStep(input) {
  const ctx = input || {};
  const id = nextId(ctx);
  let kind = "action";
  if (WAIT_IDS.has(id)) kind = "wait";
  else if (OPTIMIZE_INLINE_IDS.has(id) && ctx.tab === "optimize") kind = "inline";
  return { id, step: STEP_OF[id], kind };
}

const EMPTY_KINDS_NEEDING_DATA = new Set([
  "no_sessions",
  "tab_empty",
  "failures",
  "stuck",
  "usage",
  "models",
  "sessions",
  "prompts",
]);

/**
 * The action that satisfies an empty view's prerequisite. `narrowed` says a
 * window or scope filter is active: data may exist outside it, so widening
 * comes before analyzing again.
 */
export function emptyStateAction(kind, { narrowed = false, blocked = null } = {}) {
  let id;
  if (kind === "no_store") id = "run_analyze";
  else if (EMPTY_KINDS_NEEDING_DATA.has(kind)) id = narrowed ? "widen_filters" : "reanalyze";
  else if (kind === "explorer_filtered") id = "clear_filters";
  else if (kind === "explain_unselected") id = "select_top";
  else id = "reload";
  return ANALYZE_IDS.has(id) ? analyzeDetour(blocked) || id : id;
}
