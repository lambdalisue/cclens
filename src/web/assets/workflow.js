/**
 * Workflow guidance for saniwalens web: the 4-step band at the top of
 * Overview, the one-line position marker under the nav on every other tab,
 * and the in-page analyze run (`POST /api/analyze` -> shared job SSE ->
 * auto re-fetch on completion).
 *
 * The band shows the order of work; vocabulary teaching stays with the
 * existing glossary `?` popovers and explanation panels, which the two
 * entries complement. Only step 1 carries a machine completion condition
 * (`/api/meta` `session_count > 0` — a filter-independent value); steps 2-4
 * show position only.
 *
 * The analyze job lives here as one module-level slot because this module
 * owns its whole lifecycle: reloading the page intentionally drops it (the
 * job registry is memory-only on the server), after which step 1 falls back
 * to what `/api/meta` says. Re-render on phase change swaps the band and
 * locator nodes in place, so no global render loop is coupled to the job.
 *
 * Security invariant (mirrors views.js): strictly `createElement` /
 * `textContent` / `setAttribute`; no HTML string is ever injected.
 */

import { ApiError, isConnectionLoss, postAnalyze } from "/assets/api.js";
import { deriveAppStatus, emptyStateAction, nextStep } from "/assets/guide.js";
import { failureCopy, formatAnalyzedTime, t } from "/assets/i18n.js";
import { copyWithToast, formatProgressDigest, subscribePlanEvents } from "/assets/optimize.js";

const STEP_NUMERALS = ["①", "②", "③", "④"];
const DEEP_DIVE_TABS = ["trend", "friction", "usage", "prompts", "sql"];

function el(tag, className = "", text = null) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== null && text !== undefined) {
    node.textContent = String(text);
  }
  return node;
}

/* ---- Pure state derivation ---- */

/**
 * Derive the four workflow steps from data the page already holds.
 *
 * Returns one entry per step: `{ id, state, status }` where `state` is
 * `"idle" | "here" | "done" | "blocked"` and `status` (step 1 only) is the
 * copy state: `"idle"` (never analyzed), `"empty"` (analyzed but 0 sessions),
 * `"running"`, `"failed"`, or `"done"`. `here`/`blocked` mark the current
 * position (`aria-current="step"`); at most one step can hold it because the
 * blocked branch only applies to step 1 while every later branch requires
 * step 1 to be done. On Overview the position follows the step hosting the
 * next-step CTA (`hereStep`), so reading the results moves it forward.
 */
export function deriveWorkflowSteps({ meta, tab, analyzeJob, hereStep = "read" }) {
  const phase = (analyzeJob && analyzeJob.phase) || null;
  const analyzed = Boolean(meta && meta.analyzed_at);
  const sessions = meta ? Number(meta.session_count ?? 0) : 0;
  const frozen = Boolean(meta && meta.frozen);
  let status;
  if (phase === "running") {
    status = "running";
  } else if (phase === "failed") {
    status = "failed";
  } else if (!analyzed) {
    status = "idle";
  } else if (sessions > 0) {
    status = "done";
  } else {
    status = "empty";
  }
  const onOverview = !tab || tab === "overview";
  return [
    {
      id: "prepare",
      status,
      state:
        status === "done"
          ? "done"
          : frozen
            ? "blocked"
            : onOverview
              ? "here"
              : "idle",
    },
    { id: "read", state: overviewHere("read") ? "here" : "idle" },
    { id: "dig", state: DEEP_DIVE_TABS.includes(tab) || overviewHere("dig") ? "here" : "idle" },
    { id: "optimize", state: tab === "optimize" || overviewHere("optimize") ? "here" : "idle" },
  ];

  function overviewHere(id) {
    return onOverview && status === "done" && hereStep === id;
  }
}

/* ---- Next step (one CTA per app state) ---- */

let healthVisited = false;
let freshResults = false; // a finished analyze whose health check is still unread

function analyzeBlocker(state) {
  const meta = state.meta;
  if (!meta) return null;
  if (meta.frozen) return "frozen";
  const harness = state.filter && state.filter.harness;
  if (meta.harness_switchable === false && harness && meta.harness && harness !== meta.harness) {
    return "harness_locked";
  }
  return null;
}

function filtersNarrowed(state) {
  const f = state.filter || {};
  if (f.scope) return true;
  if (f.windowPreset === "custom") return Boolean(f.since || f.until);
  return Boolean(f.windowPreset) && f.windowPreset !== "all";
}

/** The page's single next step: `{ id, step, kind, status }` (see guide.js). */
export function currentNextStep(state) {
  const opt = state.optimize || {};
  const waste = state.waste;
  const status = deriveAppStatus({
    meta: state.meta,
    analyzePhase: analyzeJob && analyzeJob.phase,
    freshResults,
    healthVisited,
    findings: waste && Array.isArray(waste.wedges) ? waste.wedges.length : 0,
    planStatus: opt.plan && opt.plan.status,
    hasPlanResult: Boolean(opt.result),
  });
  const step = nextStep({
    status,
    blocked: analyzeBlocker(state),
    configError: Boolean(state.meta && state.meta.config_error),
    tab: state.tab || "overview",
    selectedCount: (opt.selected || []).length,
  });
  return { ...step, status };
}

/**
 * A plan run is starting: it is built on the data now in the store, so an
 * unread re-analyze no longer outranks it (`deriveAppStatus`).
 */
export function clearFreshResults() {
  freshResults = false;
}

function openHealth(actions) {
  healthVisited = true;
  freshResults = false;
  actions.onNavChange("overview");
  // The re-render runs synchronously, so the section exists by the next frame.
  requestAnimationFrame(() => {
    const target = document.getElementById("health-section");
    if (target) target.scrollIntoView({ behavior: "smooth", block: "start" });
  });
}

/**
 * Destination of the `select_changes` CTA: the plan's change list, scrolled
 * into view and marked so its checkboxes have a visible target. The mark is
 * deliberately transient — every interaction rerenders the section, which
 * rebuilds it unmarked — because it only needs to answer "where do I select?".
 */
function selectChanges(state, actions) {
  if (state.tab !== "optimize") actions.onNavChange("optimize");
  // The re-render runs synchronously when the tab data is cached, so the
  // section exists by the next frame; while a fetch is still in flight there
  // is simply no list to mark yet.
  requestAnimationFrame(() => {
    const first = document.querySelector(".opt-change");
    if (!first) return;
    for (const card of document.querySelectorAll(".opt-change")) {
      card.classList.add("opt-change-here");
    }
    first.scrollIntoView({ behavior: "smooth", block: "start" });
  });
}

/**
 * Run one guide action. `local` supplies the view-owned ones (table filter
 * reset, explain selection) that only the rendering view can perform.
 */
function performNext(id, state, actions, local = {}) {
  if (typeof local[id] === "function") {
    local[id]();
    return;
  }
  switch (id) {
    case "run_analyze":
    case "reanalyze":
    case "retry_analyze":
      runAnalyze(state, actions);
      return;
    case "open_settings":
      if (!state.settingsOpen) actions.onSettingsToggle();
      return;
    case "copy_cli":
      copyWithToast(cliAnalyzeCommand(state), state.lang);
      return;
    case "switch_harness":
      actions.onHarnessChange(state.meta.harness);
      return;
    case "open_health":
      openHealth(actions);
      return;
    case "open_dig":
      actions.onNavChange("trend");
      return;
    case "open_optimize":
    case "review_plan":
      actions.onNavChange("optimize");
      return;
    case "select_changes":
      selectChanges(state, actions);
      return;
    case "apply_plan":
      actions.onOptimizeApplyPreview();
      return;
    case "generate_plan":
      actions.onOptimizePlan();
      return;
    case "preview_briefing":
      actions.onOptimizeBriefing();
      return;
    case "widen_filters":
      actions.onWidenFilters();
      return;
    default:
      actions.onReload();
  }
}

/** The emphasized button for the page's one next step. */
function ctaButton(next, state, actions) {
  const btn = el("button", "btn-primary workflow-cta", t(state.lang, `next.${next.id}`));
  btn.type = "button";
  btn.addEventListener("click", () => performNext(next.id, state, actions));
  return btn;
}

const ANALYZE_ACTIONS = new Set(["run_analyze", "reanalyze"]);

/**
 * The direct way out of an empty view: a quiet button for the action that
 * satisfies its prerequisite. Quiet on purpose, so the page keeps exactly
 * one emphasized next step (the band or locator CTA).
 */
export function renderEmptyAction(kind, state, actions, { className = "empty-action", local } = {}) {
  const id = emptyStateAction(kind, {
    narrowed: filtersNarrowed(state),
    blocked: analyzeBlocker(state),
  });
  const btn = el("button", `btn-secondary ${className}`, t(state.lang, `next.${id}`));
  btn.type = "button";
  btn.disabled = Boolean(analyzeJob && analyzeJob.phase === "running" && ANALYZE_ACTIONS.has(id));
  btn.addEventListener("click", () => performNext(id, state, actions, local));
  return btn;
}

/* ---- Analyze job slot (one per page) + repaint ---- */

let analyzeJob = null; // { jobId, phase: "running" | "failed", startedAt, digest, failure }
let bandNotice = null; // { key, danger } one-line guidance inside step 1
let lastSummary = null; // the finished run's stats, shown under "Analyzed"
let elapsedTimer = null;
let progressNode = null; // the mounted digest line while a run streams
let bandSlot = null; // { el, state, actions }
let locatorSlot = null; // { el, state, actions }

function stopElapsedTimer() {
  if (elapsedTimer) {
    clearInterval(elapsedTimer);
    elapsedTimer = null;
  }
}

/** Paint the latest digest frame into the mounted digest line, if any. */
function paintDigest(lang) {
  if (!progressNode) return;
  progressNode.textContent = formatProgressDigest(
    lang,
    analyzeJob && analyzeJob.digest,
    Date.now(),
  );
}

/**
 * Drive the running copy with a local timer: the overall elapsed seconds
 * against `startedAt`, and the digest line, whose stage and counts come from
 * the server's `progress` frames (heartbeats every 1.5 s of silence)
 * while its seconds run on locally between them. Each interval tick paints
 * only while its node stays mounted: an unmounted band (another tab) stops
 * the timer instead of ticking into a detached node, and the next
 * `renderWorkflowBand` restarts it from `startedAt`.
 */
function startElapsedTimer(node, lang) {
  stopElapsedTimer();
  const startedAt = (analyzeJob && analyzeJob.startedAt) || Date.now();
  const render = () => {
    node.textContent = t(lang, "workflow.status_running", {
      seconds: Math.max(0, Math.round((Date.now() - startedAt) / 1000)),
    });
    paintDigest(lang);
  };
  const paint = () => {
    if (!node.isConnected) {
      // The band was unmounted (another tab): painting into the detached
      // node updates nothing visible, so stop ticking until the job ends.
      stopElapsedTimer();
      return;
    }
    render();
  };
  // The initial paint runs while the freshly built band is not yet
  // attached, so it goes through `render` directly — the attachment guard
  // is for the interval ticks only.
  render();
  // Half-second ticks keep the digest seconds from skipping a value (and
  // so from looking stalled for 2 s) when the interval drifts.
  elapsedTimer = setInterval(paint, 500);
}

/** Swap the mounted band/locator nodes in place after a phase change. */
function repaint() {
  if (bandSlot && bandSlot.el.isConnected) {
    const fresh = buildBand(bandSlot.state, bandSlot.actions);
    bandSlot.el.replaceWith(fresh);
    bandSlot.el = fresh;
  }
  if (locatorSlot && locatorSlot.el.isConnected) {
    const fresh = buildLocator(locatorSlot.state, locatorSlot.actions);
    locatorSlot.el.replaceWith(fresh);
    locatorSlot.el = fresh;
  }
}

/* ---- In-page analyze run ---- */

/** How many times a dropped stream on a live server is rejoined. */
const STREAM_REJOINS = 3;

/**
 * Start an analyze, or join the one already running for this harness: the
 * `409` names it, so the digest picks up from the replayed history instead
 * of stopping at "already running".
 */
async function runAnalyze(state, actions) {
  if (analyzeJob && analyzeJob.phase === "running") return;
  bandNotice = null;
  lastSummary = null;
  analyzeJob = { jobId: null, phase: "running", startedAt: Date.now(), digest: null };
  repaint();
  let jobId = null;
  let startedAt = analyzeJob.startedAt;
  try {
    const accepted = await postAnalyze(
      (state.filter && state.filter.harness) || undefined,
    );
    jobId = accepted && accepted.job_id;
    if (!jobId) {
      throw new ApiError(500, "invalid_analyze_response", "analyze carried no job id");
    }
  } catch (err) {
    const running = err instanceof ApiError && err.code === "already_running" && err.job;
    if (running && running.kind === "analyze") {
      jobId = running.id;
      startedAt = running.startedAtMs || startedAt;
    } else {
      await settleAnalyzeError(err, null, actions);
      return;
    }
  }
  await followAnalyze(jobId, startedAt, state, actions);
}

/**
 * Rejoin an analyze `/api/meta` reports as running (`running_jobs`): a
 * reloaded page resumes the digest from the replayed history at boot, with
 * no click, and counts elapsed seconds from the server's start time.
 */
export function resumeAnalyze(job, state, actions) {
  if (!job || job.kind !== "analyze" || !job.job_id) return;
  if (analyzeJob && analyzeJob.phase === "running") return;
  bandNotice = null;
  lastSummary = null;
  followAnalyze(job.job_id, Number(job.started_at_ms) || Date.now(), state, actions);
}

async function followAnalyze(jobId, startedAt, state, actions) {
  analyzeJob = { jobId, phase: "running", startedAt, digest: null };
  repaint();
  for (let rejoins = 0; ; rejoins += 1) {
    try {
      const terminal = await subscribePlanEvents(jobId, {
        onEvent: (frame) => {
          // Progress frames repaint only the digest line; the terminal frames
          // resolve or reject the subscription promise.
          if (frame.event !== "progress" || !frame.data || !analyzeJob) return;
          analyzeJob.digest = { ...frame.data, receivedAt: Date.now() };
          paintDigest(state.lang);
        },
      });
      const stats = terminal && terminal.data && terminal.data.stats;
      lastSummary =
        terminal && terminal.data && terminal.data.kind === "analyze" && stats ? stats : null;
      analyzeJob = null;
      healthVisited = false;
      freshResults = true;
      bandNotice = null;
      stopElapsedTimer();
      actions.onReload();
      return;
    } catch (err) {
      if (isConnectionLoss(err) && rejoins < STREAM_REJOINS) {
        // A stopped server goes to the reconnect screen; a live one only
        // dropped this stream, so the run is rejoined from its history.
        if (await actions.onConnectionLost()) {
          stopElapsedTimer();
          analyzeJob = null;
          return;
        }
        continue;
      }
      await settleAnalyzeError(err, jobId, actions);
      return;
    }
  }
}

/** End a run that did not finish: guidance, a reconnect, or the failure box. */
async function settleAnalyzeError(err, jobId, actions) {
  stopElapsedTimer();
  if (err instanceof ApiError && err.status === 409) {
    analyzeJob = null;
    bandNotice = {
      key:
        err.code === "already_running"
          ? "workflow.already_running"
          : err.code === "harness_locked"
            ? "workflow.harness_locked"
            : "workflow.frozen_reason",
      danger: err.code === "harness_locked",
    };
    repaint();
    return;
  }
  if (err instanceof ApiError && err.status === 404) {
    analyzeJob = null;
    bandNotice = { key: "workflow.job_lost", danger: true };
    repaint();
    return;
  }
  if (err instanceof ApiError && err.status === 401) {
    analyzeJob = null;
    bandNotice = null;
    actions.onReload();
    return;
  }
  if (isConnectionLoss(err) && (await actions.onConnectionLost())) {
    analyzeJob = null;
    return;
  }
  analyzeJob = {
    jobId,
    phase: "failed",
    startedAt: (analyzeJob && analyzeJob.startedAt) || Date.now(),
    failure: (err instanceof ApiError && err.failure) || null,
  };
  repaint();
}

/* ---- Band DOM ---- */

function cliAnalyzeCommand(state) {
  const harness = (state.filter && state.filter.harness) || "";
  return harness && harness !== "claude"
    ? `saniwalens --harness ${harness} analyze`
    : "saniwalens analyze";
}

/**
 * The terminal route as a side note: the page itself carries the whole
 * workflow, so the command sits collapsed unless the in-page analyze is
 * unavailable (`open`).
 */
function appendCliAlternative(body, state, { open = false } = {}) {
  const aside = el("details", "workflow-cli-alt");
  aside.open = open;
  aside.append(
    el("summary", "", t(state.lang, "workflow.cli_alt_summary")),
    el("p", "mono", `${t(state.lang, "workflow.cli_alt")} ${cliAnalyzeCommand(state)}`),
  );
  body.append(aside);
}

/**
 * Cause, next step, and redacted detail of a failed run, then the retry —
 * emphasized only when retrying is the page's next step (a non-retryable
 * failure points at its own fix instead).
 */
function buildFailure(state, actions, next) {
  const { lang } = state;
  const failure = analyzeJob && analyzeJob.failure;
  const box = el("div", "workflow-failure");
  box.setAttribute("role", "alert");
  box.append(el("p", "workflow-status workflow-status-failed", t(lang, "workflow.status_failed")));
  const copy = failureCopy(lang, failure);
  if (copy) {
    box.append(el("p", "workflow-failure-cause", copy.cause));
    box.append(el("p", "workflow-failure-action", copy.action));
    if (copy.detail) {
      box.append(
        el("p", "workflow-failure-detail mono", t(lang, "failure.detail", { cause: copy.detail })),
      );
    }
  }
  const emphasized = next.id === "retry_analyze";
  const retry = el(
    "button",
    emphasized ? "btn-primary workflow-retry workflow-cta" : "btn-secondary workflow-retry",
    t(lang, "workflow.retry"),
  );
  retry.type = "button";
  retry.addEventListener("click", () => runAnalyze(state, actions));
  box.append(retry);
  if (next.id === "open_settings") box.append(ctaButton(next, state, actions));
  return box;
}

function buildPrepareBody(body, step, state, actions, next) {
  const { lang } = state;
  const frozen = Boolean(state.meta && state.meta.frozen);
  if (bandNotice) {
    const note = el(
      "p",
      `workflow-notice ${bandNotice.danger ? "workflow-notice-danger" : "workflow-notice-info"}`,
      t(lang, bandNotice.key),
    );
    note.setAttribute("role", "status");
    body.append(note);
  }

  if (step.status === "running") {
    const line = el("p", "workflow-status workflow-status-running");
    line.setAttribute("role", "status");
    body.append(line);
    // Not a live region: the digest repaints every second, which a screen
    // reader would announce as noise; the status line above carries it.
    progressNode = el("p", "workflow-progress mono");
    body.append(progressNode);
    startElapsedTimer(line, lang);
    return;
  }
  if (step.status === "failed") {
    body.append(buildFailure(state, actions, next));
    return;
  }
  if (step.status === "done") {
    body.append(
      el(
        "p",
        "workflow-status workflow-status-done",
        t(lang, "workflow.status_done", {
          time: formatAnalyzedTime(state.meta && state.meta.analyzed_at),
        }),
      ),
    );
    if (lastSummary) {
      body.append(
        el(
          "p",
          "workflow-summary",
          t(lang, "workflow.summary", {
            sessions: lastSummary.sessions ?? 0,
            skipped: lastSummary.skipped ?? 0,
            events: lastSummary.spans_total ?? 0,
            surfaces: lastSummary.surface_count ?? 0,
          }),
        ),
      );
    }
    const again = el("button", "workflow-reanalyze", t(lang, "workflow.reanalyze"));
    again.type = "button";
    again.disabled = frozen;
    again.addEventListener("click", () => runAnalyze(state, actions));
    body.append(again);
    if (frozen) {
      body.append(el("p", "workflow-frozen-note", t(lang, "workflow.frozen_reason")));
      appendCliAlternative(body, state, { open: true });
    }
    return;
  }
  // Never analyzed, or analyzed into an empty store: the band's entry point
  // is the next step itself (analyze, or its detour when the server refuses).
  body.append(
    el(
      "p",
      "workflow-status",
      t(lang, step.status === "empty" ? "workflow.status_empty" : "workflow.status_idle"),
    ),
  );
  if (next.step === "prepare" && next.kind === "action") {
    const cta = ctaButton(next, state, actions);
    if (next.id === "run_analyze") cta.classList.add("workflow-run");
    body.append(cta);
  }
  if (frozen) {
    body.append(el("p", "workflow-frozen-note", t(lang, "workflow.frozen_reason")));
  }
  appendCliAlternative(body, state, { open: frozen });
}

/** A step link, or the page's CTA when the next step lives on this card. */
function stepLink(label, isNext, next, state, actions, onClick) {
  if (isNext) return ctaButton(next, state, actions);
  const link = el("button", "workflow-link", label);
  link.type = "button";
  link.addEventListener("click", onClick);
  return link;
}

function buildReadBody(body, state, actions, next) {
  body.append(
    stepLink(t(state.lang, "next.open_health"), next.id === "open_health", next, state, actions, () =>
      openHealth(actions),
    ),
  );
}

function buildDigBody(body, state, actions, next) {
  const row = el("div", "workflow-dig-links");
  for (const tab of DEEP_DIVE_TABS) {
    const isNext = tab === "trend" && next.id === "open_dig";
    row.append(
      stepLink(t(state.lang, `nav.${tab}`), isNext, next, state, actions, () =>
        actions.onNavChange(tab),
      ),
    );
  }
  body.append(row);
}

function buildOptimizeBody(body, state, actions, next) {
  const isNext = next.step === "optimize" && next.kind === "action";
  body.append(
    stepLink(t(state.lang, "nav.optimize"), isNext, next, state, actions, () =>
      actions.onNavChange("optimize"),
    ),
  );
  body.append(el("p", "workflow-note", t(state.lang, "workflow.step_optimize_note")));
}

function buildStepCard(step, idx, state, actions, next) {
  const card = el("article", `workflow-step workflow-${step.state}`);
  if (step.state === "here" || step.state === "blocked") {
    card.setAttribute("aria-current", "step");
  }
  const head = el("div", "workflow-step-head");
  const num = el("span", "workflow-num", STEP_NUMERALS[idx]);
  num.setAttribute("aria-hidden", "true");
  head.append(num, el("span", "workflow-step-name", t(state.lang, `workflow.step_${step.id}`)));
  card.append(head);
  const body = el("div", "workflow-step-body");
  if (step.id === "prepare") buildPrepareBody(body, step, state, actions, next);
  else if (step.id === "read") buildReadBody(body, state, actions, next);
  else if (step.id === "dig") buildDigBody(body, state, actions, next);
  else buildOptimizeBody(body, state, actions, next);
  card.append(body);
  return card;
}

function stepsFor(state, next) {
  return deriveWorkflowSteps({
    meta: state.meta,
    tab: state.tab,
    analyzeJob,
    hereStep: next.step,
  });
}

function buildBand(state, actions) {
  stopElapsedTimer();
  progressNode = null;
  const nav = el("nav", "workflow-band");
  nav.setAttribute("aria-label", t(state.lang, "workflow.band_label"));
  const next = currentNextStep(state);
  stepsFor(state, next).forEach((step, idx) => {
    nav.append(buildStepCard(step, idx, state, actions, next));
  });
  return nav;
}

/** The persistent 4-step band; mounted at the top of Overview. */
export function renderWorkflowBand(state, actions) {
  const nav = buildBand(state, actions);
  bandSlot = { el: nav, state, actions };
  return nav;
}

/* ---- Locator line DOM (other tabs) ---- */

/**
 * "Next step: …" at the end of the locator. An `inline` step names the
 * control the tab already shows instead of adding a second button for it.
 * A `wait` step also carries the running job's digest, repainted by the
 * locator timer, so a tab other than Overview keeps the 2-second promise.
 */
function buildLocatorNext(state, actions, next) {
  const box = el("span", "workflow-next");
  box.dataset.next = next.id;
  box.append(el("span", "workflow-next-label", `${t(state.lang, "next.label")}: `));
  if (next.kind === "action") {
    box.append(ctaButton(next, state, actions));
  } else {
    box.append(el("span", "workflow-next-hint", t(state.lang, `next.${next.id}`)));
  }
  if (next.id === "wait_analyze" || next.id === "wait_plan") {
    const digest = el("span", "workflow-next-digest mono");
    box.append(digest);
    startLocatorTimer(digest, state, next.id);
  }
  return box;
}

let locatorTimer = null;

function stopLocatorTimer() {
  if (locatorTimer) {
    clearInterval(locatorTimer);
    locatorTimer = null;
  }
}

/** The digest a waiting locator shows: the analyze slot's, or the plan's. */
function waitingDigest(state, id) {
  if (id === "wait_analyze") return analyzeJob && analyzeJob.digest;
  const plan = state.optimize && state.optimize.plan;
  return plan && plan.status === "running" ? plan.digest : null;
}

/**
 * Repaint the locator digest on the same 500 ms cadence as the band: the
 * stage and counts come from the job's frames, the seconds run on locally
 * between them. The timer stops once its node leaves the page.
 */
function startLocatorTimer(digestNode, state, id) {
  stopLocatorTimer();
  const repaintDigest = () => {
    const text = formatProgressDigest(state.lang, waitingDigest(state, id), Date.now());
    digestNode.textContent = text ? ` ${text}` : "";
  };
  repaintDigest();
  locatorTimer = setInterval(() => {
    if (!digestNode.isConnected) {
      stopLocatorTimer();
      return;
    }
    repaintDigest();
  }, 500);
}

function buildLocator(state, actions) {
  stopLocatorTimer();
  const { lang } = state;
  const nav = el("nav", "workflow-locator");
  nav.setAttribute("aria-label", t(lang, "workflow.locator_label"));
  const next = currentNextStep(state);
  stepsFor(state, next).forEach((step, idx) => {
    if (idx > 0) {
      const arrow = el("span", "workflow-locator-arrow", "→");
      arrow.setAttribute("aria-hidden", "true");
      nav.append(arrow);
    }
    const mark =
      step.state === "done"
        ? t(lang, "workflow.locator_done")
        : step.state === "here"
          ? t(lang, "workflow.locator_here")
          : "";
    const entry = el(
      "span",
      `workflow-locator-step workflow-${step.state}`,
      `${STEP_NUMERALS[idx]}${mark} ${t(lang, `workflow.step_${step.id}`)}`,
    );
    if (step.state === "here" || step.state === "blocked") {
      entry.setAttribute("aria-current", "step");
    }
    nav.append(entry);
  });
  const back = el("button", "workflow-link workflow-locator-back", t(lang, "workflow.locator_back"));
  back.type = "button";
  back.addEventListener("click", () => actions.onNavChange("overview"));
  nav.append(back, buildLocatorNext(state, actions, next));
  return nav;
}

/** The one-line position marker; mounted directly under the nav. */
export function renderWorkflowLocator(state, actions) {
  const nav = buildLocator(state, actions);
  locatorSlot = { el: nav, state, actions };
  return nav;
}
