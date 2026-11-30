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

import { ApiError, postAnalyze } from "/assets/api.js";
import { failureCopy, formatAnalyzedTime, t } from "/assets/i18n.js";
import { formatProgressDigest, subscribePlanEvents } from "/assets/optimize.js";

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
 * step 1 to be done.
 */
export function deriveWorkflowSteps({ meta, tab, analyzeJob }) {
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
    { id: "read", state: onOverview && status === "done" ? "here" : "idle" },
    { id: "dig", state: DEEP_DIVE_TABS.includes(tab) ? "here" : "idle" },
    { id: "optimize", state: tab === "optimize" ? "here" : "idle" },
  ];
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

async function runAnalyze(state, actions) {
  if (analyzeJob && analyzeJob.phase === "running") return;
  bandNotice = null;
  lastSummary = null;
  analyzeJob = { jobId: null, phase: "running", startedAt: Date.now(), digest: null };
  repaint();
  let jobId = null;
  try {
    const accepted = await postAnalyze(
      (state.filter && state.filter.harness) || undefined,
    );
    jobId = accepted && accepted.job_id;
    if (!jobId) {
      throw new ApiError(500, "invalid_analyze_response", "analyze carried no job id");
    }
    analyzeJob = { jobId, phase: "running", startedAt: analyzeJob.startedAt, digest: null };
    repaint();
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
    lastSummary = terminal && terminal.data && terminal.data.kind === "analyze" && stats ? stats : null;
    analyzeJob = null;
    bandNotice = null;
    stopElapsedTimer();
    actions.onReload();
  } catch (err) {
    stopElapsedTimer();
    if (err instanceof ApiError && err.status === 409) {
      // The gate answers 409 without a job id, so these are guidance, never
      // a stream to join.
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
    analyzeJob = {
      jobId,
      phase: "failed",
      startedAt: (analyzeJob && analyzeJob.startedAt) || Date.now(),
      failure: (err instanceof ApiError && err.failure) || null,
    };
    repaint();
  }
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

/** Cause, next step, and redacted detail of a failed run, then the retry. */
function buildFailure(lang, failure, onRetry) {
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
  const retry = el("button", "btn-secondary workflow-retry", t(lang, "workflow.retry"));
  retry.type = "button";
  retry.addEventListener("click", onRetry);
  box.append(retry);
  return box;
}

function buildPrepareBody(body, step, state, actions) {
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
    body.append(
      buildFailure(lang, analyzeJob && analyzeJob.failure, () => runAnalyze(state, actions)),
    );
    return;
  }
  if (step.status === "empty") {
    body.append(el("p", "workflow-status", t(lang, "workflow.status_empty")));
    appendCliAlternative(body, state);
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
  // Never analyzed: the band's primary entry point.
  const run = el("button", "btn-primary workflow-run", t(lang, "workflow.run_analyze"));
  run.type = "button";
  run.disabled = frozen;
  run.addEventListener("click", () => runAnalyze(state, actions));
  body.append(run);
  if (frozen) {
    body.append(el("p", "workflow-frozen-note", t(lang, "workflow.frozen_reason")));
    appendCliAlternative(body, state, { open: true });
  }
}

function buildReadBody(body, state, actions) {
  const link = el("button", "workflow-link", t(state.lang, "workflow.open_health"));
  link.type = "button";
  link.addEventListener("click", () => {
    actions.onNavChange("overview");
    const target = document.getElementById("health-section");
    if (target) target.scrollIntoView({ behavior: "smooth", block: "start" });
  });
  body.append(link);
}

function buildDigBody(body, state, actions) {
  const row = el("div", "workflow-dig-links");
  for (const tab of DEEP_DIVE_TABS) {
    const link = el("button", "workflow-link", t(state.lang, `nav.${tab}`));
    link.type = "button";
    link.addEventListener("click", () => actions.onNavChange(tab));
    row.append(link);
  }
  body.append(row);
}

function buildOptimizeBody(body, state, actions) {
  const link = el("button", "workflow-link", t(state.lang, "nav.optimize"));
  link.type = "button";
  link.addEventListener("click", () => actions.onNavChange("optimize"));
  body.append(link);
  body.append(el("p", "workflow-note", t(state.lang, "workflow.step_optimize_note")));
}

function buildStepCard(step, idx, state, actions) {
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
  if (step.id === "prepare") buildPrepareBody(body, step, state, actions);
  else if (step.id === "read") buildReadBody(body, state, actions);
  else if (step.id === "dig") buildDigBody(body, state, actions);
  else buildOptimizeBody(body, state, actions);
  card.append(body);
  return card;
}

function buildBand(state, actions) {
  stopElapsedTimer();
  progressNode = null;
  const nav = el("nav", "workflow-band");
  nav.setAttribute("aria-label", t(state.lang, "workflow.band_label"));
  const steps = deriveWorkflowSteps({
    meta: state.meta,
    tab: state.tab,
    analyzeJob,
  });
  steps.forEach((step, idx) => {
    nav.append(buildStepCard(step, idx, state, actions));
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

function buildLocator(state, actions) {
  const { lang } = state;
  const nav = el("nav", "workflow-locator");
  nav.setAttribute("aria-label", t(lang, "workflow.locator_label"));
  const steps = deriveWorkflowSteps({
    meta: state.meta,
    tab: state.tab,
    analyzeJob,
  });
  steps.forEach((step, idx) => {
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
  nav.append(back);
  return nav;
}

/** The one-line position marker; mounted directly under the nav. */
export function renderWorkflowLocator(state, actions) {
  const nav = buildLocator(state, actions);
  locatorSlot = { el: nav, state, actions };
  return nav;
}
