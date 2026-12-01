/**
 * Dashboard entrypoint & client state orchestration for saniwalens web.
 */

import {
  ApiError,
  exchangeCode,
  extractAndScrubExchangeCode,
  fetchCleanup,
  fetchConfig,
  fetchDoctor,
  fetchFailures,
  fetchInventory,
  fetchMeta,
  fetchModels,
  fetchOverhead,
  fetchPrompts,
  fetchSessions,
  fetchSqlSchema,
  fetchStuck,
  fetchTrend,
  fetchUsage,
  fetchWaste,
  hasSessionToken,
  isConnectionLoss,
  parseExchangeInput,
  postCleanup,
  probeServer,
  restoreStoredSession,
  runSqlQuery,
  saveConfig,
} from "/assets/api.js";
import { buildCsv, buildHtmlSnapshot, buildJson, downloadText, snapshotFileName } from "/assets/export.js";
import { failureCopy, t } from "/assets/i18n.js";
import {
  fetchPlanResult,
  postApply,
  postBriefing,
  postRollback,
  pushProgressLine,
  startPlan,
  subscribePlanEvents,
} from "/assets/optimize.js";
import { SQL_PRESETS } from "/assets/views_extra.js";
import { clearFreshResults, resumeAnalyze } from "/assets/workflow.js";
import {
  closeGlossaryPopover,
  renderAuthGate,
  renderDashboard,
} from "/assets/views.js";

const root = document.getElementById("app");

const state = {
  lang: inferBrowserLanguage(),
  meta: null,
  doctor: null,
  overhead: null,
  waste: null,
  inventory: null,
  tab: "overview",
  tabData: {},
  usageMode: "skills",
  usageBy: "day",
  usageMetric: "count",
  sessionSort: "tokens",
  navFocus: null,
  exporting: false,
  sql: {
    query: "",
    limit: 200,
    running: false,
    result: null,
    error: null,
    schemaOpen: true,
    sortCol: null,
    sortDir: "desc",
  },
  loading: false,
  bootPhase: null,
  bootStart: 0,
  bootLog: [],
  bootFailed: false,
  errorMsg: null,
  authError: null,
  // `{ reason: "refused" | "unreachable" }` while the reconnect screen shows.
  reconnect: null,
  selectedKey: null,
  explorerTab: "waste",
  filter: {
    harness: "",
    scope: "",
    windowPreset: "all",
    since: "",
    until: "",
  },
  tableFilter: {
    search: "",
    kind: "",
    status: "",
    sortBy: null,
    sortDir: "desc",
  },
  settingsOpen: false,
  settingsLoading: false,
  settingsSaving: false,
  settingsConfig: null,
  settingsError: null,
  settingsStatus: null,
  settingsDraft: null,
  langSaveMsg: null,
  cleanupOpen: false,
  cleanup: null,
  optimize: {
    draft: null,
    briefing: null,
    briefingLoading: false,
    briefingError: null,
    plan: null,
    planLoading: false,
    result: null,
    resultLoading: false,
    resultError: null,
    selected: [],
    preview: null,
    previewLoading: false,
    confirmOpen: false,
    applying: false,
    applyError: null,
    lastApplied: null,
    briefingPending: false,
    history: [],
    armRollback: null,
    rollbackBusy: null,
    rollbackError: null,
  },
};

let activeController = null;
let requestSeq = 0;
let briefingSeq = 0;
let planStreamController = null;
// Set by onOptimizeAddDirective, consumed by the briefing settle repaint:
// adding an order leaves the user mid-flow, so the settle must hand focus
// back to the directive editor instead of stranding it on <body>.
let directiveEditorRefocus = false;

/**
 * Pure async-generation guard — the one convention every response path
 * follows before it may write to state or repaint. The screen belongs to the
 * newest request generation: a response issued under an older generation
 * (condition change, newer load, superseded briefing) is dropped, never
 * rendered. Plan results additionally verify their jobId, so an old plan's
 * completion cannot overwrite a newer run.
 */
export function isStaleGeneration(issuedGen, currentGen) {
  return issuedGen !== currentGen;
}

/** A plan result may land only while its jobId is still the current plan. */
export function isCurrentPlanJob(plan, jobId) {
  return Boolean(plan) && plan.jobId === jobId;
}

function apiDetail(err) {
  const base = err && err.message ? err.message : String(err);
  const copy = err instanceof ApiError ? failureCopy(state.lang, err.failure) : null;
  return copy ? `${base} — ${copy.action}` : base;
}


/// One tail line for the boot banner: what just happened and how long since
/// boot started. Capped so the banner never sprawls; the newest line wins.
function bootLog(key, params) {
  const at = state.bootStart > 0 ? (performance.now() - state.bootStart) / 1000 : 0;
  state.bootLog.push({ key, params: params || {}, at });
  if (state.bootLog.length > 12) {
    state.bootLog.splice(0, state.bootLog.length - 12);
  }
}

/// Tap a boot fetch so its completion lands in the tail as it happens.
function tapBoot(promise, name) {
  return promise.then((value) => {
    bootLog("boot.log_view_done", { name });
    rerender();
    return value;
  });
}

function optimizeDraft() {
  const saved = state.optimize.draft;
  if (saved) {
    if (!Array.isArray(saved.directives)) saved.directives = [];
    if (typeof saved.directiveInput !== "string") saved.directiveInput = "";
    return saved;
  }
  return {
    harness: (state.filter && state.filter.harness) || "",
    scope: (state.filter && state.filter.scope) || "",
    language: state.lang,
    directives: [],
    directiveInput: "",
  };
}

function optimizeTarget() {
  const draft = optimizeDraft();
  const harness = draft.harness || (state.filter && state.filter.harness) || undefined;
  const scope = draft.scope || undefined;
  const directives = Array.isArray(draft.directives)
    ? draft.directives.map((d) => String(d).trim()).filter(Boolean).slice(0, 20)
    : [];
  const target = { harness, scope, language: draft.language || state.lang };
  if (directives.length > 0) target.directives = directives;
  return target;
}

function optimizeItemsFor(selectedPaths) {
  const applicable = (state.optimize.result && state.optimize.result.applicable) || [];
  return applicable
    .filter((change) => selectedPaths.includes(change.path))
    .map((change) => {
      const item = { path: change.path, expected_sha256: change.expected_sha256 };
      if (change.after_text) {
        item.new_body = change.after_text;
      }
      return item;
    });
}

/// The optimize target changed: the previous plan's diffs must never be
/// applied against new conditions, so its outcome is dropped entirely.
function invalidatePlanOutcome() {
  state.optimize.result = null;
  state.optimize.selected = [];
  state.optimize.preview = null;
}

async function runOptimizeBriefing() {
  const opt = state.optimize;
  if (opt.briefingLoading) {
    // A re-request while one is in flight is queued, never dropped: bump the
    // generation so the in-flight response lands stale, and a fresh run goes
    // out with the newest target as soon as the current one settles. The
    // button keeps its waiting label the whole time.
    opt.briefingPending = true;
    briefingSeq += 1;
    rerender();
    return;
  }
  opt.briefingLoading = true;
  rerender();
  try {
    for (;;) {
      opt.briefingPending = false;
      opt.briefingError = null;
      const gen = ++briefingSeq;
      rerender();
      let stale = false;
      try {
        const target = optimizeTarget();
        const briefing = await postBriefing(target);
        stale = isStaleGeneration(gen, briefingSeq);
        if (!stale) {
          opt.briefing = briefing;
        }
      } catch (err) {
        if (err instanceof ApiError && err.status === 401) {
          handleError(err);
          return;
        }
        stale = isStaleGeneration(gen, briefingSeq);
        if (!stale) {
          opt.briefingError = apiDetail(err);
        }
      }
      if (!opt.briefingPending) break;
    }
  } finally {
    opt.briefingPending = false;
    opt.briefingLoading = false;
    rerender();
    if (directiveEditorRefocus) {
      directiveEditorRefocus = false;
      document.querySelector(".directive-input")?.focus();
    }
  }
}

async function finishPlanStream(jobId, startedAt) {
  const opt = state.optimize;
  let stale = false;
  try {
    const result = await fetchPlanResult(jobId);
    stale = !isCurrentPlanJob(opt.plan, jobId);
    if (!stale) {
      opt.result = result;
      opt.resultError = null;
      opt.plan = {
        jobId,
        status: "done",
        events: (opt.plan && opt.plan.events) || 0,
        startedAt,
        elapsedMs: Date.now() - startedAt,
        error: null,
      };
      const applicable = (result && result.applicable) || [];
      opt.selected = applicable.map((change) => change.path);
    }
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleError(err);
      return;
    }
    stale = !isCurrentPlanJob(opt.plan, jobId);
    if (!stale) {
      opt.result = null;
      opt.resultError = apiDetail(err);
      opt.plan.status = "waiting";
    }
  } finally {
    if (!stale) rerender();
  }
}

/**
 * Stream one plan job into `state.optimize.plan` until its terminal frame,
 * then fetch the result. Shared by a fresh run and a run resumed at boot.
 */
async function followPlan(jobId, startedAt) {
  const opt = state.optimize;
  const controller = new AbortController();
  planStreamController = controller;
  try {
    await subscribePlanEvents(jobId, {
      signal: controller.signal,
      onEvent: (frame) => {
        if (isCurrentPlanJob(opt.plan, jobId) && opt.plan.status === "running") {
          opt.plan.elapsedMs = Date.now() - startedAt;
          const data = (frame && frame.data) || {};
          if (frame && frame.event === "progress") {
            opt.plan.digest = { ...data, receivedAt: Date.now() };
            if (data.stage === "advisor" && Number.isFinite(data.done)) {
              opt.plan.events = data.done;
            }
            // Heartbeats restate the stage and carry no tool marker; a
            // regular frame batches every marker since the previous one,
            // so each extends the live tail in order. The pure helper owns
            // the run-length compression, the raw tail, and the cap.
            if (!data.heartbeat && Array.isArray(data.details)) {
              let log = Array.isArray(opt.plan.liveLog) ? opt.plan.liveLog : [];
              for (const marker of data.details) {
                if (typeof marker === "string" && marker) {
                  log = pushProgressLine(log, marker);
                }
              }
              opt.plan.liveLog = log;
            }
          }
          rerender();
        }
      },
    });
    if (planStreamController === controller) planStreamController = null;
    await finishPlanStream(jobId, startedAt);
  } catch (err) {
    if (planStreamController === controller) planStreamController = null;
    if (err && err.name === "AbortError") {
      if (isCurrentPlanJob(opt.plan, jobId)) opt.plan.status = "waiting";
      rerender();
      return;
    }
    if (err instanceof ApiError && err.status === 401) {
      handleError(err);
      return;
    }
    if (isConnectionLoss(err)) {
      if (await confirmConnectionLoss()) return;
      // The server is alive and the run may still be going: offer to
      // fetch its result rather than declaring it failed.
      if (isCurrentPlanJob(opt.plan, jobId)) opt.plan.status = "waiting";
      rerender();
      return;
    }
    if (isCurrentPlanJob(opt.plan, jobId)) {
      opt.plan.status = "error";
      opt.plan.error = apiDetail(err);
      // A failure may carry its run's event statistics (only `empty_plan`
      // does today); kept beside the message, rendered only when present.
      opt.plan.stats = err && err.stats ? err.stats : null;
    }
    rerender();
  }
}

/**
 * The running-plan state shared by a fresh start and a boot resume: one
 * constructor keeps a future field from landing in one path and silently
 * missing the other. A finished or failed plan is a different shape on
 * purpose (`finishPlanStream`, `onOptimizePlan`).
 */
function runningPlanState(jobId, startedAt, elapsedMs) {
  return { jobId, status: "running", events: 0, liveLog: [], startedAt, elapsedMs, error: null };
}

/**
 * Rejoin the runs `/api/meta` reports for this harness (`running_jobs`): a
 * reloaded page resumes their digests at boot without a click, counting
 * elapsed time from the server's start time.
 */
function resumeRunningJobs(meta) {
  const jobs = (meta && Array.isArray(meta.running_jobs) && meta.running_jobs) || [];
  for (const job of jobs) {
    if (!job || !job.job_id) continue;
    if (job.kind === "analyze") {
      resumeAnalyze(job, state, actions);
    } else if (job.kind === "plan") {
      const opt = state.optimize;
      if (opt.planLoading || (opt.plan && opt.plan.status === "running")) continue;
      const startedAt = Number(job.started_at_ms) || Date.now();
      opt.plan = runningPlanState(job.job_id, startedAt, Date.now() - startedAt);
      opt.result = null;
      opt.selected = [];
      followPlan(job.job_id, startedAt);
    }
  }
}

function inferBrowserLanguage() {
  const nav = (navigator.language || "").toLowerCase();
  return nav.startsWith("ja") ? "ja" : "en";
}

function rerender() {
  document.documentElement.lang = state.lang;
  if (state.reconnect || !hasSessionToken()) {
    renderAuthGate(root, {
      lang: state.lang,
      errorMsg: state.authError,
      onSubmitCode: handleManualAuth,
      reconnect: state.reconnect,
      onRetryConnection: () => window.location.reload(),
    });
    return;
  }
  renderDashboard(root, state, actions);
}

async function handleManualAuth(rawInput) {
  const code = parseExchangeInput(rawInput);
  if (!code) {
    state.authError = t(state.lang, "auth.invalid");
    rerender();
    return;
  }
  try {
    await exchangeCode(code);
    state.authError = null;
    state.reconnect = null;
    await initializeSession();
  } catch (err) {
    state.authError =
      err instanceof ApiError && err.status === 401
        ? t(state.lang, "auth.rejected")
        : err.message;
    rerender();
  }
}

async function initializeSession() {
  state.loading = true;
  state.errorMsg = null;
  rerender();
  try {
    bootLog("boot.log_meta");
    const meta = await fetchMeta(state.filter.harness || undefined);
    bootLog("boot.log_meta_done");
    state.meta = meta;
    state.filter.harness = meta.harness;
    if (meta.language === "en" || meta.language === "ja") {
      state.lang = meta.language;
    }
    resumeRunningJobs(meta);
    await loadAllViews();
  } catch (err) {
    state.bootFailed = true;
    handleError(err);
  }
}

async function loadAllViews() {
  if (activeController) {
    activeController.abort();
  }
  const controller = new AbortController();
  activeController = controller;
  const seq = ++requestSeq;

  state.loading = true;
  state.errorMsg = null;
  rerender();

  try {
    bootLog("boot.log_views");
    const [meta, doctor, overhead, waste, inventory] = await Promise.all([
      tapBoot(fetchMeta(state.filter.harness || undefined, controller.signal), "meta"),
      tapBoot(fetchDoctor(state.filter, controller.signal), "doctor"),
      tapBoot(fetchOverhead(state.filter, controller.signal), "overhead"),
      tapBoot(fetchWaste(state.filter, controller.signal), "waste"),
      tapBoot(fetchInventory(state.filter, controller.signal), "inventory"),
    ]);
    if (isStaleGeneration(seq, requestSeq)) return;
    state.meta = meta;
    state.doctor = doctor;
    state.overhead = overhead;
    state.waste = waste;
    state.inventory = inventory;
    // Tab data is bound to harness / scope / window: never serve a stale cache.
    state.tabData = {};
    if (state.tab !== "overview") {
      await ensureTabData(state.tab, controller.signal);
      if (isStaleGeneration(seq, requestSeq)) return;
      bootLog("boot.log_tab");
    }
    state.loading = false;
    state.errorMsg = null;
    state.bootFailed = false;

    if (waste && Array.isArray(waste.wedges) && waste.wedges.length === 0 && state.explorerTab === "waste") {
      state.explorerTab = "inventory";
    }
    rerender();
  } catch (err) {
    if (err && err.name === "AbortError") return;
    if (isStaleGeneration(seq, requestSeq)) return;
    handleError(err);
  }
}

/** Which tabData keys each tab needs, and how to fetch each one. */
const TAB_KEYS = {
  trend: ["trend"],
  friction: ["failures", "stuck"],
  usage: ["usage", "models", "sessions"],
  prompts: ["prompts"],
  sql: ["sqlSchema"],
  optimize: [],
};
const SNAPSHOT_KEYS = ["trend", "failures", "stuck", "usage", "models", "sessions", "prompts"];

function fetchTabKey(key, signal) {
  const f = state.filter;
  switch (key) {
    case "trend":
      // The server rejects an end date without a start date; the view warns instead.
      if (f.windowPreset === "custom" && f.until && !f.since) return Promise.resolve(null);
      return fetchTrend(f, signal);
    case "failures":
      return fetchFailures(f, signal);
    case "stuck":
      return fetchStuck(f, signal);
    case "usage":
      return fetchUsage(f, state.usageMode === "time" ? state.usageBy : "", signal);
    case "models":
      return fetchModels(f, signal);
    case "sessions":
      return fetchSessions(f, state.sessionSort, signal);
    case "prompts":
      return fetchPrompts(f, signal);
    case "sqlSchema":
      return fetchSqlSchema(f.harness || undefined, signal);
    default:
      return Promise.resolve(null);
  }
}

async function ensureKeys(keys, signal) {
  const missing = keys.filter((k) => state.tabData[k] === undefined);
  const results = await Promise.all(missing.map((k) => fetchTabKey(k, signal)));
  missing.forEach((k, i) => {
    state.tabData[k] = results[i];
  });
}

function ensureTabData(tab, signal) {
  return ensureKeys(TAB_KEYS[tab] || [], signal);
}

async function loadTab(tab) {
  const needed = TAB_KEYS[tab] || [];
  if (needed.every((k) => state.tabData[k] !== undefined)) {
    rerender();
    return;
  }
  if (activeController) activeController.abort();
  const controller = new AbortController();
  activeController = controller;
  const seq = ++requestSeq;
  state.loading = true;
  rerender();
  try {
    await ensureTabData(tab, controller.signal);
    if (isStaleGeneration(seq, requestSeq)) return;
    state.loading = false;
    state.errorMsg = null;
    rerender();
  } catch (err) {
    if (err && err.name === "AbortError") return;
    if (isStaleGeneration(seq, requestSeq)) return;
    handleError(err);
  }
}

function invalidateAndReload(keys) {
  for (const k of keys) delete state.tabData[k];
  loadTab(state.tab);
}

function todayStamp() {
  return new Date().toISOString().slice(0, 10);
}

async function exportSnapshot() {
  const seq = requestSeq;
  const snapMeta = state.meta;
  const snapFilter = { ...state.filter };
  const snapLang = state.lang;
  const snapshotViews = {
    doctor: state.doctor,
    overhead: state.overhead,
    waste: state.waste,
    inventory: state.inventory,
  };
  const missing = [];
  for (const k of SNAPSHOT_KEYS) {
    if (state.tabData[k] !== undefined) {
      snapshotViews[k] = state.tabData[k];
    } else {
      missing.push(k);
    }
  }
  state.exporting = true;
  rerender();
  try {
    const settled = await Promise.all(
      missing.map((k) =>
        fetchTabKey(k, undefined).then(
          (data) => ({ key: k, ok: true, data }),
          () => ({ key: k, ok: false, data: null }),
        ),
      ),
    );
    for (const { key, ok, data } of settled) {
      if (ok && data !== null && data !== undefined) {
        snapshotViews[key] = data;
        if (seq === requestSeq) {
          state.tabData[key] = data;
        }
      }
    }
    const html = buildHtmlSnapshot({
      meta: snapMeta,
      views: snapshotViews,
      filter: snapFilter,
      lang: snapLang,
    });
    downloadText(snapshotFileName(snapFilter.harness), html, "text/html;charset=utf-8");
  } catch (err) {
    state.errorMsg = err && err.message ? err.message : String(err);
  }
  state.exporting = false;
  rerender();
}

async function runSql(text) {
  const sql = state.sql;
  sql.query = text;
  if (!text.trim() || sql.running) return;
  sql.running = true;
  sql.error = null;
  // The response may only repaint while its request generation is still the
  // newest one: a condition change that starts a newer load supersedes it.
  const gen = requestSeq;
  rerender();
  let stale = false;
  try {
    const result = await runSqlQuery({
      query: text,
      harness: state.filter.harness || undefined,
      limit: sql.limit,
    });
    stale = isStaleGeneration(gen, requestSeq);
    if (!stale) {
      sql.result = result;
      sql.sortCol = null;
    }
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      sql.running = false;
      handleError(err);
      return;
    }
    stale = isStaleGeneration(gen, requestSeq);
    if (!stale) {
      sql.result = null;
      sql.error = err && err.message ? err.message : String(err);
    }
  } finally {
    sql.running = false;
    if (!stale) rerender();
  }
}

/**
 * Judge a possible connection loss with one `/api/meta` probe and show the
 * reconnect screen only when the server is really gone (or restarted, which
 * refuses the token): a single dropped request on a live server must not
 * wipe the dashboard. Resolves to whether the reconnect screen is shown.
 */
async function confirmConnectionLoss() {
  const verdict = await probeServer();
  if (verdict === "ok") return false;
  state.loading = false;
  state.reconnect = { reason: verdict === "refused" ? "refused" : "unreachable" };
  rerender();
  return true;
}

function handleError(err) {
  state.loading = false;
  if (err instanceof ApiError && err.status === 401) {
    // The token was dropped with the 401: a server that refuses a token it
    // once issued has restarted, which the reconnect screen explains.
    state.reconnect = { reason: "refused" };
    rerender();
    return;
  }
  if (isConnectionLoss(err)) {
    confirmConnectionLoss().then((lost) => {
      if (!lost) showError(err);
    });
    return;
  }
  showError(err);
}

function showError(err) {
  if (err instanceof ApiError && err.status === 409) {
    state.errorMsg = t(state.lang, "error.conflict");
  } else {
    state.errorMsg = err && err.message ? err.message : String(err);
  }
  rerender();
}

function draftFromConfig(config, lang) {
  const rawProfiles = config && config.profiles && typeof config.profiles === "object"
    ? config.profiles
    : {};
  const profiles = Object.entries(rawProfiles).map(([name, p]) => ({
    name,
    harness: (p && p.harness) || "claude",
  }));
  profiles.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  return {
    defaultHarness:
      (config && config.default_harness) || (config && config.resolved_default_harness) || "claude",
    language: (config && config.language) || lang,
    profiles,
    newName: "",
    newHarness: "claude",
  };
}

async function loadSettings() {
  state.settingsLoading = true;
  state.settingsError = null;
  state.settingsStatus = null;
  rerender();
  try {
    const config = await fetchConfig();
    state.settingsConfig = config;
    state.settingsDraft = draftFromConfig(config, state.lang);
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      state.settingsOpen = false;
      handleError(err);
      return;
    }
    state.settingsError = err && err.message ? err.message : String(err);
  }
  state.settingsLoading = false;
  rerender();
}

async function loadCleanup() {
  if (!state.cleanup) {
    state.cleanup = { keepRaw: "2" };
  }
  state.cleanup.loading = true;
  state.cleanup.error = null;
  rerender();
  try {
    const data = await fetchCleanup();
    state.cleanup.loading = false;
    state.cleanup.data = data;
    state.cleanup.error = null;
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      state.cleanupOpen = false;
      state.cleanup = null;
      handleError(err);
      return;
    }
    state.cleanup.loading = false;
    state.cleanup.error = err && err.message ? err.message : String(err);
  }
  rerender();
}

function parseKeepRaw(raw) {
  const text = (raw !== undefined && raw !== null ? String(raw) : "").trim();
  if (!/^\d+$/.test(text)) return null;
  const num = Number(text);
  if (!Number.isSafeInteger(num)) return null;
  return num;
}

const actions = {
  onHarnessChange(harness) {
    state.filter.harness = harness;
    state.filter.scope = "";
    state.tableFilter.kind = "";
    state.selectedKey = null;
    state.sql.result = null;
    state.sql.error = null;
    loadAllViews();
  },
  onScopeChange(scope) {
    state.filter.scope = scope;
    state.selectedKey = null;
    loadAllViews();
  },
  /** Drop the scope and window together: one reload, not one per filter. */
  onWidenFilters() {
    state.filter.scope = "";
    state.filter.windowPreset = "all";
    state.filter.since = "";
    state.filter.until = "";
    state.selectedKey = null;
    loadAllViews();
  },
  onWindowPresetChange(preset) {
    state.filter.windowPreset = preset;
    if (preset !== "custom" || state.filter.since || state.filter.until) {
      loadAllViews();
    } else {
      rerender();
    }
  },
  onCustomDatesChange(since, until) {
    state.filter.since = since;
    state.filter.until = until;
    if (since && until && since > until) {
      state.filter.until = since;
    }
    loadAllViews();
  },
  onLanguageChange(lang) {
    if (state.lang === lang) return;
    state.lang = lang;
    state.langSaveMsg = null;
    rerender();
  },
  async onSaveDefaultLanguage() {
    state.langSaveMsg = null;
    rerender();
    try {
      await saveConfig({ language: state.lang });
      state.langSaveMsg = t(state.lang, "controls.lang_saved", { lang: state.lang });
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleError(err);
        return;
      }
      const detail = err && err.message ? `: ${err.message}` : "";
      state.langSaveMsg = `${t(state.lang, "controls.lang_save_failed")}${detail}`;
    }
    rerender();
  },
  onSettingsToggle() {
    state.settingsOpen = !state.settingsOpen;
    state.settingsStatus = null;
    if (state.settingsOpen && !state.settingsConfig && !state.settingsLoading) {
      loadSettings();
      return;
    }
    rerender();
  },
  onCleanupToggle() {
    state.cleanupOpen = !state.cleanupOpen;
    if (state.cleanupOpen && (!state.cleanup || !state.cleanup.data) && !state.cleanup?.loading) {
      loadCleanup();
      return;
    }
    rerender();
  },
  onCleanupRefresh() {
    state.cleanup = {
      keepRaw: (state.cleanup && state.cleanup.keepRaw) || "2",
      preview: null,
      armed: false,
      status: null,
    };
    loadCleanup();
  },
  onCleanupKeepInput(value) {
    if (!state.cleanup) {
      state.cleanup = {};
    }
    const box = state.cleanup;
    box.keepRaw = value;
    box.armed = false;
    // The confirm banner counts what the preview counted, so a changed keep
    // must retire it: the shown condition and the typed condition may never
    // diverge while an armed confirmation is on screen. Only the invalidating
    // keystroke redraws (a panel without a preview never does), and focus
    // returns to the input so typing continues uninterrupted.
    const keep = parseKeepRaw(value);
    if (box.preview && (keep === null || keep !== box.preview.keep)) {
      box.preview = null;
      box.status = { ok: false, text: t(state.lang, "cleanup.stale_preview") };
      rerender();
      const input = document.getElementById("cleanup-keep");
      if (input) {
        input.focus();
        const end = input.value.length;
        try {
          input.setSelectionRange(end, end);
        } catch {
          // type=number inputs forbid selection APIs; focus alone is enough.
        }
      }
    }
  },
  async onCleanupPreview() {
    if (!state.cleanup || state.cleanup.previewing) return;
    const keep = parseKeepRaw(state.cleanup.keepRaw);
    if (keep === null) {
      state.cleanup.preview = null;
      state.cleanup.armed = false;
      state.cleanup.status = { ok: false, text: t(state.lang, "cleanup.invalid_keep") };
      rerender();
      return;
    }
    state.cleanup.previewing = true;
    state.cleanup.armed = false;
    state.cleanup.status = null;
    rerender();
    try {
      const preview = await postCleanup(keep, true);
      state.cleanup.previewing = false;
      state.cleanup.preview = preview;
    } catch (err) {
      state.cleanup.previewing = false;
      if (err instanceof ApiError && err.status === 401) {
        state.cleanupOpen = false;
        state.cleanup = null;
        handleError(err);
        return;
      }
      const detail = err && err.message ? `: ${err.message}` : "";
      state.cleanup.status = {
        ok: false,
        text: `${t(state.lang, "cleanup.failed")}${detail}`,
      };
    }
    rerender();
  },
  async onCleanupApply() {
    if (!state.cleanup || !state.cleanup.preview || state.cleanup.applying) return;
    if (!state.cleanup.armed) {
      state.cleanup.armed = true;
      rerender();
      return;
    }
    const keep = parseKeepRaw(state.cleanup.keepRaw);
    if (keep === null || keep !== state.cleanup.preview.keep) {
      // Defense in depth: only the condition shown by the armed preview may
      // be deleted, so the banner count always equals the deleted count.
      state.cleanup.armed = false;
      state.cleanup.preview = null;
      state.cleanup.status = { ok: false, text: t(state.lang, "cleanup.stale_preview") };
      rerender();
      return;
    }
    state.cleanup.applying = true;
    rerender();
    try {
      const result = await postCleanup(keep, false);
      state.cleanup.applying = false;
      state.cleanup.armed = false;
      const skipped = (result.areas || []).reduce(
        (sum, area) => sum + (area.skipped ? area.skipped.length : 0),
        0,
      );
      let text = t(state.lang, "cleanup.result", {
        count: result.victim_count,
        size: result.freed_display,
      });
      if (skipped > 0) {
        text += ` ${t(state.lang, "cleanup.skipped", { count: skipped })}`;
      }
      state.cleanup.status = { ok: true, text };
      state.cleanup.preview = null;
      const data = await fetchCleanup();
      state.cleanup.data = data;
    } catch (err) {
      state.cleanup.applying = false;
      if (err instanceof ApiError && err.status === 401) {
        state.cleanupOpen = false;
        state.cleanup = null;
        handleError(err);
        return;
      }
      const detail = err && err.message ? `: ${err.message}` : "";
      state.cleanup.status = {
        ok: false,
        text: `${t(state.lang, "cleanup.failed")}${detail}`,
      };
    }
    rerender();
  },  onSettingsDraftChange(field, value) {
    if (!state.settingsDraft) return;
    state.settingsDraft[field] = value;
    rerender();
  },
  onSettingsNameInput(value) {
    if (!state.settingsDraft) return;
    state.settingsDraft.newName = value;
  },
  onSettingsAddProfile() {
    const draft = state.settingsDraft;
    if (!draft) return;
    const name = (draft.newName || "").trim();
    if (!/^[A-Za-z0-9_-]+$/.test(name)) {
      state.settingsStatus = { ok: false, text: t(state.lang, "settings.invalid_name") };
      rerender();
      return;
    }
    const harness = draft.newHarness || "claude";
    const existing = draft.profiles.find((p) => p.name === name);
    if (existing) {
      existing.harness = harness;
    } else {
      draft.profiles.push({ name, harness });
      draft.profiles.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    }
    draft.newName = "";
    state.settingsStatus = null;
    rerender();
  },
  async onSettingsSave() {
    const draft = state.settingsDraft;
    if (!draft || state.settingsSaving) return;
    state.settingsSaving = true;
    state.settingsStatus = null;
    rerender();
    try {
      const profiles = {};
      for (const p of draft.profiles) {
        profiles[p.name] = p.harness;
      }
      const config = await saveConfig({
        default_harness: draft.defaultHarness,
        language: draft.language,
        profiles,
      });
      state.settingsConfig = config;
      state.settingsSaving = false;
      const path = (config && config.path) || "";
      state.settingsStatus = { ok: true, text: t(state.lang, "settings.saved", { path }) };
      try {
        state.meta = await fetchMeta(state.filter.harness || undefined);
      } catch {
        // Keep the saved config visible even if the meta refresh fails.
      }
    } catch (err) {
      state.settingsSaving = false;
      if (err instanceof ApiError && err.status === 401) {
        handleError(err);
        return;
      }
      const detail = err && err.message ? `: ${err.message}` : "";
      state.settingsStatus = {
        ok: false,
        text: `${t(state.lang, "settings.save_failed")}${detail}`,
      };
    }
    rerender();
  },
  onTabChange(tab) {
    state.explorerTab = tab;
    rerender();
  },
  onReload() {
    loadAllViews();
  },
  /** A job stream dropped: resolves to whether the reconnect screen took over. */
  onConnectionLost() {
    return confirmConnectionLoss();
  },
  async onRetryBoot() {
    // The one-time exchange code is already spent: retry only works when the
    // session survived (failure after exchange). Otherwise reload the tab for
    // a fresh launch URL.
    if (!hasSessionToken()) {
      window.location.reload();
      return;
    }
    state.bootFailed = false;
    state.errorMsg = null;
    state.bootPhase = "views";
    bootLog("boot.log_retry");
    rerender();
    await initializeSession();
    if (!state.errorMsg) {
      state.bootPhase = null;
      rerender();
    }
  },
  onNavChange(tab, opts = {}) {
    state.navFocus = opts.focus ? tab : null;
    if (state.tab === tab) {
      rerender();
      state.navFocus = null;
      return;
    }
    state.tab = tab;
    state.errorMsg = null;
    loadTab(tab);
    state.navFocus = null;
  },
  onUsageModeChange(mode) {
    state.usageMode = mode;
    invalidateAndReload(["usage"]);
  },
  onUsageByChange(by) {
    state.usageBy = by;
    invalidateAndReload(["usage"]);
  },
  onUsageMetricChange(metric) {
    state.usageMetric = metric;
    rerender();
  },
  onSessionSortChange(sort) {
    state.sessionSort = sort;
    invalidateAndReload(["sessions"]);
  },
  onSqlQueryInput(text) {
    state.sql.query = text;
  },
  onSqlLimitChange(limit) {
    state.sql.limit = limit;
    rerender();
  },
  onSqlPreset(id) {
    const preset = SQL_PRESETS.find((p) => p.id === id);
    if (preset) {
      state.sql.query = preset.query;
      rerender();
    }
  },
  onSqlSchemaToggle() {
    state.sql.schemaOpen = !state.sql.schemaOpen;
    rerender();
  },
  onSqlSort(col) {
    const sql = state.sql;
    if (sql.sortCol === col) {
      sql.sortDir = sql.sortDir === "asc" ? "desc" : "asc";
    } else {
      sql.sortCol = col;
      sql.sortDir = "asc";
    }
    rerender();
  },
  onSqlRun(text) {
    runSql(text);
  },
  onSqlDownload(fmt) {
    const res = state.sql.result;
    if (!res) return;
    const stamp = `saniwalens-query-${todayStamp()}`;
    if (fmt === "csv") {
      downloadText(`${stamp}.csv`, buildCsv(res.columns, res.rows), "text/csv;charset=utf-8");
    } else {
      downloadText(`${stamp}.json`, buildJson(res.columns, res.rows), "application/json;charset=utf-8");
    }
  },
  onExport() {
    exportSnapshot();
  },
  onOptimizeOpen(ctx) {
    const scope = (ctx && ctx.scope) || (state.filter && state.filter.scope) || "";
    state.optimize.draft = {
      harness: (state.filter && state.filter.harness) || "",
      scope,
      language: state.lang,
      directives: [],
      directiveInput: "",
    };
    state.optimize.briefing = null;
    state.optimize.briefingError = null;
    state.optimize.plan = null;
    state.optimize.result = null;
    state.optimize.resultError = null;
    state.optimize.selected = [];
    state.optimize.preview = null;
    state.optimize.applyError = null;
    state.optimize.lastApplied = null;
    state.tab = "optimize";
    state.errorMsg = null;
    loadTab("optimize");
    runOptimizeBriefing();
  },
  onOptimizeDraftChange(field, value) {
    if (!state.optimize.draft) {
      state.optimize.draft = {
        harness: (state.filter && state.filter.harness) || "",
        scope: (state.filter && state.filter.scope) || "",
        language: state.lang,
        directives: [],
        directiveInput: "",
      };
    }
    state.optimize.draft[field] = value;
    state.optimize.briefingError = null;
    if (field === "directiveInput") {
      // Typing an order stays in state alone: a repaint here destroys the
      // field mid-keystroke, focus falls out of the editor, and every
      // character after the first lands nowhere. The order joins the
      // optimize target only when it is added (onOptimizeAddDirective),
      // which repaints and re-briefs on its own.
      return;
    }
    if (field === "harness" || field === "scope" || field === "language") {
      // The target changed: the old plan's diffs must not be applicable to it.
      invalidatePlanOutcome();
    }
    rerender();
  },
  onOptimizeAddDirective() {
    const draft = optimizeDraft();
    const text = String(draft.directiveInput || "").trim();
    if (!text) return;
    const list = Array.isArray(draft.directives) ? draft.directives : [];
    if (list.length >= 20) return;
    state.optimize.draft = { ...draft, directives: [...list, text], directiveInput: "" };
    state.optimize.briefingError = null;
    invalidatePlanOutcome();
    directiveEditorRefocus = true;
    rerender();
    runOptimizeBriefing();
  },
  onOptimizeRemoveDirective(idx) {
    const draft = optimizeDraft();
    const list = Array.isArray(draft.directives) ? draft.directives.slice() : [];
    if (idx < 0 || idx >= list.length) return;
    list.splice(idx, 1);
    state.optimize.draft = { ...draft, directives: list };
    state.optimize.briefingError = null;
    invalidatePlanOutcome();
    rerender();
    runOptimizeBriefing();
  },
  onOptimizeBriefing() {
    runOptimizeBriefing();
  },
  async onOptimizePlan() {
    const opt = state.optimize;
    if (opt.planLoading || (opt.plan && opt.plan.status === "running")) return;
    clearFreshResults();
    if (planStreamController) {
      planStreamController.abort();
      planStreamController = null;
    }
    opt.planLoading = true;
    opt.resultError = null;
    rerender();
    let accepted = null;
    try {
      accepted = await startPlan(optimizeTarget());
    } catch (err) {
      opt.planLoading = false;
      if (err instanceof ApiError && err.status === 401) {
        handleError(err);
        return;
      }
      opt.plan = { jobId: null, status: "error", events: 0, error: apiDetail(err) };
      rerender();
      return;
    }
    opt.planLoading = false;
    const jobId = accepted && accepted.job_id;
    const startedAt = Date.now();
    opt.plan = runningPlanState(jobId, startedAt, 0);
    opt.result = null;
    opt.selected = [];
    rerender();
    await followPlan(jobId, startedAt);
  },
  onOptimizeCancel() {
    if (planStreamController) {
      planStreamController.abort();
      planStreamController = null;
    }
    if (state.optimize.plan && state.optimize.plan.status === "running") {
      state.optimize.plan.status = "waiting";
    }
    rerender();
  },
  async onOptimizeFetchResult() {
    const opt = state.optimize;
    const jobId = opt.plan && opt.plan.jobId;
    if (!jobId || opt.resultLoading) return;
    opt.resultLoading = true;
    opt.resultError = null;
    rerender();
    let stale = false;
    try {
      const result = await fetchPlanResult(jobId);
      stale = !isCurrentPlanJob(opt.plan, jobId);
      if (!stale) {
        opt.result = result;
        opt.resultError = null;
        opt.plan.status = "done";
        opt.selected = ((result && result.applicable) || []).map((change) => change.path);
      }
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleError(err);
        return;
      }
      stale = !isCurrentPlanJob(opt.plan, jobId);
      if (!stale) {
        opt.result = null;
        opt.resultError = apiDetail(err);
      }
    } finally {
      opt.resultLoading = false;
      if (!stale) rerender();
    }
  },
  onOptimizeSelectAll() {
    const applicable = (state.optimize.result && state.optimize.result.applicable) || [];
    state.optimize.selected = applicable.map((change) => change.path);
    rerender();
  },
  onOptimizeToggle(path) {
    const selected = state.optimize.selected || [];
    state.optimize.selected = selected.includes(path)
      ? selected.filter((p) => p !== path)
      : [...selected, path];
    rerender();
  },
  async onOptimizeApplyPreview() {
    const opt = state.optimize;
    const items = optimizeItemsFor(opt.selected || []);
    if (items.length === 0 || opt.previewLoading) return;
    opt.previewLoading = true;
    opt.applyError = null;
    rerender();
    try {
      const preview = await postApply({ harness: optimizeTarget().harness, items, dryRun: true });
      opt.preview = preview;
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        opt.previewLoading = false;
        handleError(err);
        return;
      }
      opt.applyError = apiDetail(err);
    }
    opt.previewLoading = false;
    rerender();
  },
  async onOptimizeApplyConfirm() {
    const opt = state.optimize;
    const items = optimizeItemsFor(opt.selected || []);
    if (items.length === 0 || opt.applying) return;
    opt.applying = true;
    opt.applyError = null;
    rerender();
    try {
      const outcome = await postApply({ harness: optimizeTarget().harness, items, dryRun: false });
      opt.applying = false;
      opt.preview = null;
      opt.lastApplied = outcome;
      opt.history = [...(opt.history || []), {
        generation: outcome.generation,
        applied: outcome.applied,
        at: new Date().toISOString(),
        restored: null,
      }];
      opt.selected = [];
    } catch (err) {
      opt.applying = false;
      if (err instanceof ApiError && err.status === 401) {
        handleError(err);
        return;
      }
      opt.applyError = apiDetail(err);
    }
    rerender();
  },
  onOptimizeModalClose() {
    state.optimize.preview = null;
    rerender();
  },
  async onOptimizeRollback(generation) {
    const opt = state.optimize;
    if (opt.armRollback !== generation) {
      opt.armRollback = generation;
      opt.rollbackError = null;
      rerender();
      return;
    }
    if (opt.rollbackBusy) return;
    opt.rollbackBusy = generation;
    opt.rollbackError = null;
    rerender();
    try {
      const outcome = await postRollback({
        harness: optimizeTarget().harness,
        generation,
        confirmExternal: false,
      });
      opt.rollbackBusy = null;
      opt.armRollback = null;
      opt.history = (opt.history || []).map((entry) => (
        entry.generation === generation
          ? { ...entry, restored: outcome.restored }
          : entry
      ));
    } catch (err) {
      opt.rollbackBusy = null;
      if (err instanceof ApiError && err.status === 401) {
        handleError(err);
        return;
      }
      opt.rollbackError = apiDetail(err);
    }
    rerender();
  },
};

document.addEventListener("click", (ev) => {
  if (!ev.target.closest(".glossary-popover") && !ev.target.closest(".glossary-btn")) {
    closeGlossaryPopover();
  }
});

document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") {
    closeGlossaryPopover();
  }
});

/**
 * A launch code first; a code the server refuses (expired after 30 s, or
 * already spent) falls back to this tab's stored session, and so does a load
 * with no code at all. Only a refused or unreachable stored session ends on
 * the reconnect screen (docs/specs/web.md, boot order).
 */
async function boot() {
  state.bootStart = performance.now();
  const code = extractAndScrubExchangeCode();
  if (code) {
    state.bootPhase = "exchange";
    bootLog("boot.log_exchange");
    rerender();
    try {
      await exchangeCode(code);
      bootLog("boot.log_exchanged");
      state.bootPhase = "views";
    } catch (err) {
      const refused = err instanceof ApiError && err.status === 401;
      if (!(refused && restoreStoredSession())) {
        state.bootPhase = null;
        state.authError = refused ? t(state.lang, "auth.rejected") : err.message;
        rerender();
        return;
      }
      bootLog("boot.log_code_spent");
      state.bootPhase = "reconnect";
    }
  } else if (restoreStoredSession()) {
    bootLog("boot.log_resume");
    state.bootPhase = "reconnect";
  } else {
    rerender();
    return;
  }
  rerender();
  await initializeSession();
  if (!state.reconnect && !state.errorMsg) {
    bootLog("boot.log_done", {
      seconds: ((performance.now() - state.bootStart) / 1000).toFixed(1),
    });
  }
  state.bootPhase = null;
  rerender();
}

boot();
