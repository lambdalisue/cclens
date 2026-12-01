/**
 * Optimize workflow UI + API client for saniwalens web (Slice 4 Task 4).
 *
 * Security invariant (mirrors views.js): strictly `createElement` /
 * `textContent` / `setAttribute`; the session token travels only in the
 * `X-Saniwalens-Token` header (the `EventSource` API cannot set headers, so
 * plan progress streams over `fetch` with an `AbortController` for cancel).
 * Never constructs filesystem paths: harness roots are shown through the
 * shared `harnessCopyMeta` display text, exactly as Task 3 maps them
 * (`claude` -> `~/.claude` via `CLAUDE_CONFIG_DIR`, `opencode` ->
 * `~/.config/opencode`, `kilocode` -> `~/.config/kilo`, plus the store's
 * known project roots).
 */

import { ApiError, apiPostJson, tokenHeader } from "/assets/api.js";
import { harnessCopyMeta, t } from "/assets/i18n.js";

function el(tag, className = "", text = null) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== null && text !== undefined) node.textContent = String(text);
  return node;
}

async function parseJsonSafe(res) {
  try {
    return await res.json();
  } catch {
    return null;
  }
}

function throwApiError(res, payload) {
  const errObj = payload && payload.error ? payload.error : {};
  throw new ApiError(res.status, errObj.code, errObj.message, null, errObj.failure);
}

/* ---- API client (token header only, never the query string) ---- */

export function postBriefing({ harness, scope, language, directives }) {
  const body = {};
  if (harness) body.harness = harness;
  if (scope) body.scope = scope;
  if (language) body.language = language;
  if (Array.isArray(directives) && directives.length > 0) body.directives = directives;
  return apiPostJson("/api/optimize/briefing", body);
}

export function startPlan({ harness, scope, language, directives }) {
  const body = {};
  if (harness) body.harness = harness;
  if (scope) body.scope = scope;
  if (language) body.language = language;
  if (Array.isArray(directives) && directives.length > 0) body.directives = directives;
  return apiPostJson("/api/optimize/plan", body);
}

export async function fetchPlanResult(jobId, signal) {
  const res = await fetch(`/api/optimize/plans/${encodeURIComponent(jobId)}`, {
    method: "GET",
    headers: tokenHeader(),
    signal,
  });
  const payload = await parseJsonSafe(res);
  if (!res.ok) throwApiError(res, payload);
  return payload;
}

/**
 * Parse one raw SSE frame (`event: <name>` + `data: <json>` lines) into
 * `{ event, data }`, or `null` for heartbeats / incomplete frames.
 */
export function parseSseFrame(raw) {
  let event = null;
  let data = null;
  for (const line of raw.split("\n")) {
    if (line.startsWith("event: ")) {
      event = line.slice("event: ".length).trim();
    } else if (line.startsWith("data: ")) {
      const text = line.slice("data: ".length).trim();
      try {
        data = JSON.parse(text);
      } catch {
        data = text;
      }
    }
  }
  if (!event) return null;
  return { event, data };
}

/**
 * One line of a job's progress digest (a `progress` SSE frame's structured
 * fields): the stage copy, its counts, and the seconds spent in the stage.
 * The seconds run on from the frame's `elapsed_ms` by the client clock since
 * the frame arrived (`receivedAt`), so the line keeps moving between the
 * server's frames; the stage and counts change only when the server says so.
 * Pure: `nowMs` is injected.
 */
export function formatProgressDigest(lang, digest, nowMs) {
  if (!digest || typeof digest.stage !== "string") return "";
  if (!digest.harness) {
    // Every job frame names its harness; a frame without one is a server
    // contract break, so say so instead of guessing the unit silently.
    console.warn("saniwalens progress: frame carries no harness; unit copy falls back to claude");
  }
  const label = t(lang, `progress.stage_${digest.stage}`, {
    unit: t(lang, `progress.unit_${digest.harness || "claude"}`),
  });
  let counts = "";
  if (Number.isFinite(digest.done) && Number.isFinite(digest.total)) {
    counts = ` ${digest.done}/${digest.total}`;
  } else if (Number.isFinite(digest.done)) {
    counts = t(lang, "progress.tally", { count: digest.done });
  }
  const sinceFrame = Math.max(0, (nowMs ?? 0) - (digest.receivedAt ?? nowMs ?? 0));
  const seconds = Math.floor(((digest.elapsed_ms || 0) + sinceFrame) / 1000);
  return t(lang, "progress.line", { label, counts, seconds });
}

/**
 * Progress-log shape: the compressed live log holds at most
 * `PROGRESS_LOG_MAX` entries, and the last `PROGRESS_LOG_RAW_TAIL` of them
 * stay raw so the newest lines keep reading as the advisor emitted them.
 */
export const PROGRESS_LOG_MAX = 30;
export const PROGRESS_LOG_RAW_TAIL = 3;

/**
 * One live-log entry's display text: a run of consecutive identical labels
 * renders as `label ×N`, a single occurrence as the bare label. The label is
 * advisor output, so the result still goes through `textContent` at render.
 */
export function formatProgressLine(entry) {
  return entry.count === 1 ? entry.label : `${entry.label} ×${entry.count}`;
}

/**
 * Push one progress line into the live log, run-length compressing
 * *consecutive* identical labels: 38 identical `→ shell` lines collapse to
 * one `→ shell ×38` entry (plus the raw tail), while alternating kinds stay
 * as separate entries so no flow information is dropped. Pure: returns a new
 * array, never mutating the input.
 *
 * The definition, pinned by the contract tests: an entry whose right
 * neighbour is the same label merges into it only once it has left the raw
 * tail, so the newest `PROGRESS_LOG_RAW_TAIL` entries always read raw; a
 * run's count survives the front trim at `PROGRESS_LOG_MAX` because the
 * compression pass leaves no same-label pair outside the raw tail for the
 * trim to cut through.
 */
export function pushProgressLine(
  list,
  text,
  { max = PROGRESS_LOG_MAX, tail = PROGRESS_LOG_RAW_TAIL } = {},
) {
  const next = list.map((entry) => ({ ...entry }));
  next.push({ label: text, count: 1 });
  for (let i = 0; i + 1 < next.length; ) {
    if (i + 1 < next.length - tail && next[i].label === next[i + 1].label) {
      next[i + 1].count += next[i].count;
      next.splice(i, 1);
    } else {
      i += 1;
    }
  }
  while (next.length > max) {
    next.shift();
  }
  return next;
}

/**
 * Stream `GET /api/jobs/:id/events` (the shared Slice 3 job route) until a
 * terminal `done` / `error` frame. Resolves with the terminal frame; rejects
 * with `ApiError` on transport failure or with the stream's `error` payload.
 * Aborting `signal` stops waiting locally (the server job keeps running).
 */
export async function subscribePlanEvents(jobId, { signal, onEvent }) {
  const res = await fetch(`/api/jobs/${encodeURIComponent(jobId)}/events`, {
    method: "GET",
    headers: { Accept: "text/event-stream", ...tokenHeader() },
    signal,
  });
  if (!res.ok) {
    throwApiError(res, await parseJsonSafe(res));
  }
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, { stream: true });
    let idx;
    while ((idx = buffer.indexOf("\n\n")) >= 0) {
      const raw = buffer.slice(0, idx);
      buffer = buffer.slice(idx + 2);
      const frame = parseSseFrame(raw);
      if (!frame) continue;
      if (onEvent) onEvent(frame);
      if (frame.event === "done") return frame;
      if (frame.event === "error") {
        const detail =
          frame.data && frame.data.message ? frame.data.message : "plan_failed";
        // A failure may carry the run's event statistics (today: only
        // `empty_plan`); `ApiError` forwards them so the plan state can show
        // "tools ran, text never did" versus "nothing streamed".
        throw new ApiError(
          500,
          frame.data && frame.data.code,
          detail,
          frame.data && frame.data.stats,
          frame.data && frame.data.failure,
        );
      }
    }
  }
  throw new ApiError(500, "stream_closed", "event stream closed without a terminal frame");
}

export function postApply({ harness, items, dryRun }) {
  const body = { items, dry_run: Boolean(dryRun) };
  if (harness) body.harness = harness;
  return apiPostJson("/api/optimize/apply", body);
}

export function postRollback({ harness, generation, confirmExternal }) {
  const body = { generation, confirm_external: Boolean(confirmExternal) };
  if (harness) body.harness = harness;
  return apiPostJson("/api/optimize/rollback", body);
}

/* ---- Clipboard (Clipboard API with a textarea fallback) ---- */

export async function copyText(text) {
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
    const ta = el("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.append(ta);
    ta.select();
    const ok = document.execCommand("copy");
    ta.remove();
    return ok;
  } catch {
    return false;
  }
}

let toastTimer = null;

function showToast(msg) {
  const old = document.querySelector(".toast");
  if (old) old.remove();
  const toast = el("div", "toast", msg);
  toast.setAttribute("role", "status");
  document.body.append(toast);
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => toast.remove(), 2200);
}

/**
 * Copy a command and say how it went. On failure the toast shows the command
 * itself so it can be copied by hand (same guidance as views.js
 * copyCommand); never a success toast.
 */
export async function copyWithToast(cmd, lang) {
  const ok = await copyText(cmd);
  if (ok) {
    showToast(t(lang, "health.copy_toast"));
  } else {
    showToast(cmd);
  }
  return ok;
}

function cliBox(cmd, lang) {
  const box = el("div", "cli-box");
  const code = el("code", "cli-code", cmd);
  const copyLabel = t(lang, "health.copy");
  const btn = el("button", "copy-btn", copyLabel);
  btn.type = "button";
  btn.addEventListener("click", async (ev) => {
    ev.stopPropagation();
    if (await copyWithToast(cmd, lang)) {
      btn.textContent = t(lang, "health.copied");
      setTimeout(() => {
        btn.textContent = copyLabel;
      }, 1500);
    }
  });
  box.append(code, btn);
  return box;
}

/* ---- Draft defaults ---- */

export function defaultOptimizeDraft(filter, lang) {
  return {
    harness: (filter && filter.harness) || "",
    scope: (filter && filter.scope) || "",
    language: lang === "ja" ? "ja" : "en",
    directives: [],
    directiveInput: "",
  };
}

/* ---- Optimize tab renderer ---- */

function selectorField(id, labelText, options, current, onChange) {
  const field = el("div", "control-field");
  const label = el("label", "control-label", labelText);
  label.htmlFor = id;
  const sel = el("select", "control-select");
  sel.id = id;
  for (const [value, text] of options) {
    const opt = el("option", "", text);
    opt.value = value;
    if (value === current) opt.selected = true;
    sel.append(opt);
  }
  sel.addEventListener("change", () => onChange(sel.value));
  field.append(label, sel);
  return field;
}

function harnessOptions(state) {
  const meta = state.meta;
  if (meta && Array.isArray(meta.available_harnesses) && meta.available_harnesses.length > 0) {
    return meta.available_harnesses.map((h) => [h.id, h.display_name]);
  }
  return [
    ["claude", "Claude Code"],
    ["opencode", "opencode"],
    ["kilocode", "kilocode"],
  ];
}

function scopeOptions(state) {
  const out = [
    ["", t(state.lang, "controls.scope_all")],
    ["global", t(state.lang, "controls.scope_global")],
  ];
  const projects = (state.meta && Array.isArray(state.meta.projects)) ? state.meta.projects : [];
  for (const proj of projects) {
    out.push([`project:${proj}`, `project:${proj}`]);
  }
  return out;
}

function renderDirectivesEditor(state, actions) {
  const { lang } = state;
  const opt = state.optimize;
  const draft = opt.draft || defaultOptimizeDraft(state.filter, lang);
  const list = Array.isArray(draft.directives) ? draft.directives : [];
  const box = el("div", "directives-box");
  box.append(el("h3", "settings-subhead", t(lang, "optimize.directives_title")));
  box.append(el("p", "section-desc", t(lang, "optimize.directives_desc")));
  if (list.length > 0) {
    const ul = el("ul", "mono directives-list");
    list.forEach((item, idx) => {
      const li = el("li", "directive-row");
      li.append(el("span", "directive-text", item));
      const del = el("button", "btn-secondary directive-del", t(lang, "optimize.directives_remove"));
      del.type = "button";
      del.setAttribute("aria-label", `${t(lang, "optimize.directives_remove")}: ${item.slice(0, 40)}`);
      del.addEventListener("click", () => actions.onOptimizeRemoveDirective(idx));
      li.append(del);
      ul.append(li);
    });
    box.append(ul);
  }
  const row = el("div", "filter-row directives-row");
  const input = el("input", "control-input directive-input");
  input.type = "text";
  input.value = draft.directiveInput || "";
  input.setAttribute("placeholder", t(lang, "optimize.directives_placeholder"));
  input.setAttribute("aria-label", t(lang, "optimize.directives_title"));
  input.setAttribute("maxlength", "2000");
  // The composition session the Enter guard below reads: set when the IME
  // opens, cleared one frame after it closes (the commit keydown can land
  // after compositionend in some browsers).
  let composing = false;
  input.addEventListener("compositionstart", () => {
    composing = true;
  });
  input.addEventListener("compositionend", () => {
    requestAnimationFrame(() => {
      composing = false;
    });
  });
  const add = el("button", "btn-secondary", t(lang, "optimize.directives_add"));
  add.type = "button";
  // The typed text lives in the field until it is added, so the button's
  // enabled state must follow the field in place: repainting on every
  // keystroke would destroy the field under the user's cursor and drop
  // their focus (the input event handler below keeps state in sync).
  const syncAddEnabled = () => {
    add.disabled = !input.value.trim() || list.length >= 20;
  };
  syncAddEnabled();
  input.addEventListener("input", () => {
    actions.onOptimizeDraftChange("directiveInput", input.value);
    syncAddEnabled();
  });
  input.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") {
      // A Japanese IME spends Enter to confirm the kana-to-kanji
      // conversion; that Enter belongs to the composition and must add
      // nothing. Browsers mark the commit keydown inconsistently: Chrome
      // and Firefox still flag the event (isComposing / keyCode 229),
      // some browsers report the composition as already ended, so the
      // tracked flag clears one frame late and covers whatever order the
      // browser picked.
      if (ev.isComposing || ev.keyCode === 229 || composing) return;
      ev.preventDefault();
      actions.onOptimizeAddDirective();
    }
  });
  add.addEventListener("click", () => actions.onOptimizeAddDirective());
  row.append(input, add);
  box.append(row);
  return box;
}

function renderBriefingCard(state, actions, next) {
  const { lang } = state;
  const opt = state.optimize;
  const sec = el("section", "panel-section");
  sec.append(el("h2", "section-title", t(lang, "optimize.briefing_title")));

  const frozen = Boolean(state.meta && state.meta.frozen);
  if (frozen) {
    const note = el("div", "banner banner-info");
    note.setAttribute("role", "status");
    note.textContent = t(lang, "optimize.frozen");
    sec.append(note);
  }

  sec.append(renderDirectivesEditor(state, actions));

  // Quiet unless it is the next step: the plan run is this tab's main action.
  const run = el(
    "button",
    next && next.id === "preview_briefing" ? "btn-primary" : "btn-secondary",
    opt.briefingLoading ? t(lang, "optimize.briefing_running") : t(lang, "optimize.briefing_run"),
  );
  run.type = "button";
  run.disabled = Boolean(opt.briefingLoading);
  run.addEventListener("click", () => actions.onOptimizeBriefing());
  markNextStep(run, next, "preview_briefing");
  sec.append(run);

  if (opt.briefingError) {
    const err = el("div", "banner banner-danger");
    err.setAttribute("role", "alert");
    err.textContent = opt.briefingError;
    sec.append(err);
  }

  const data = opt.briefing;
  if (!data) {
    sec.append(el("p", "section-desc", t(lang, "optimize.briefing_empty")));
    return sec;
  }

  const modeRow = el("div", "filter-row");
  const headless = data.mode === "headless";
  modeRow.append(
    el("span", "pill pill-accent", data.mode),
    el("p", "section-desc", t(lang, headless ? "optimize.mode_headless" : "optimize.mode_interactive")),
  );
  sec.append(modeRow);

  const details = el("details", "briefing-preview");
  details.open = true;
  details.append(el("summary", "", t(lang, "optimize.briefing_title")));
  details.append(el("pre", "mono briefing-text", data.briefing || ""));
  sec.append(details);

  sec.append(el("h3", "settings-subhead", t(lang, "optimize.cli_command")));
  sec.append(cliBox(data.cli_command || "", lang));
  return sec;
}

/** Explicit kind -> class mapping so the add/del/same branches stay greppable. */
function diffLineClass(kind) {
  if (kind === "add") return "diff-line diff-add";
  if (kind === "del") return "diff-line diff-del";
  return "diff-line diff-same";
}

function diffLineRow(line, lang) {
  const row = el("div", diffLineClass(line.kind));
  const sign = line.kind === "add" ? "+ " : line.kind === "del" ? "- " : "  ";
  row.append(el("span", "diff-sign", sign));
  row.append(el("span", "diff-text", line.text));
  row.setAttribute("aria-label", `${line.kind}: ${(line.text || "").slice(0, 80)}`);
  void lang;
  return row;
}

/** Mark the in-page control that is the page's next step (guide.js `inline`). */
function markNextStep(button, next, id) {
  if (next && next.kind === "inline" && next.id === id) button.classList.add("workflow-cta");
}

function renderPlanCard(state, actions, next) {
  const { lang } = state;
  const opt = state.optimize;
  const frozen = Boolean(state.meta && state.meta.frozen);
  const sec = el("section", "panel-section");
  sec.append(el("h2", "section-title", t(lang, "optimize.plan_title")));

  const plan = opt.plan;
  const running = Boolean(plan && plan.status === "running");

  const row = el("div", "filter-row");
  const run = el(
    "button",
    "btn-primary",
    opt.planLoading || running ? t(lang, "optimize.plan_running") : t(lang, "optimize.plan_run"),
  );
  run.type = "button";
  run.disabled = Boolean(opt.planLoading || running || frozen);
  run.addEventListener("click", () => actions.onOptimizePlan());
  markNextStep(run, next, "generate_plan");
  row.append(run);

  if (running) {
    const cancel = el("button", "btn-secondary", t(lang, "optimize.plan_cancel"));
    cancel.type = "button";
    cancel.addEventListener("click", () => actions.onOptimizeCancel());
    row.append(cancel);
  }
  if (plan && plan.status === "waiting") {
    const fetchBtn = el("button", "btn-secondary", t(lang, "optimize.plan_fetch"));
    fetchBtn.type = "button";
    fetchBtn.disabled = Boolean(opt.resultLoading);
    fetchBtn.addEventListener("click", () => actions.onOptimizeFetchResult());
    row.append(fetchBtn);
  }
  sec.append(row);

  if (plan && (plan.status === "running" || plan.status === "waiting" || plan.events > 0)) {
    const track = el("div", "progress-track");
    track.setAttribute("role", "progressbar");
    const bar = el("div", running ? "progress-bar progress-busy" : "progress-bar");
    if (!running) bar.style.width = "100%";
    track.append(bar);
    sec.append(track);
    const elapsed = Math.max(0, Math.round(((plan.elapsedMs ?? 0) || 0) / 1000));
    sec.append(
      el(
        "p",
        "section-desc",
        plan.status === "waiting"
          ? t(lang, "optimize.plan_waiting")
          : t(lang, "optimize.plan_elapsed", { seconds: elapsed, events: plan.events || 0 }),
      ),
    );
    if (running && plan.digest) {
      sec.append(el("p", "section-desc mono plan-digest", formatProgressDigest(lang, plan.digest, Date.now())));
    }
    if (Array.isArray(plan.liveLog) && plan.liveLog.length > 0) {
      const tail = el("ul", "mono plan-live-log");
      tail.setAttribute("aria-label", t(lang, "optimize.plan_live_label"));
      for (const entry of plan.liveLog) {
        // The raw label is advisor output: the formatted string still lands
        // in `textContent`, never HTML.
        tail.append(el("li", "", formatProgressLine(entry)));
      }
      sec.append(tail);
    }
  }

  if (plan && plan.status === "error") {
    const err = el("div", "banner banner-danger");
    err.setAttribute("role", "alert");
    err.textContent = t(lang, "optimize.plan_failed", { detail: plan.error || "plan_failed" });
    sec.append(err);
    // Only a failure that carried its run's event statistics shows the line
    // (today: `empty_plan`) — the shape stays absent for every other code.
    if (plan.stats && typeof plan.stats.events === "number") {
      sec.append(
        el("p", "mono section-desc", t(lang, "optimize.plan_stats", {
          events: plan.stats.events,
          text: plan.stats.by_kind?.text ?? 0,
          progress: plan.stats.by_kind?.progress ?? 0,
          silent: plan.stats.by_kind?.silent ?? 0,
        })),
      );
    }
  }

  if (opt.resultError) {
    const err = el("div", "banner banner-warn");
    err.setAttribute("role", "status");
    err.textContent = t(lang, "optimize.plan_not_found");
    sec.append(err);
  }

  const result = opt.result;
  if (!result) {
    sec.append(el("p", "section-desc", t(lang, "optimize.plan_empty")));
    return sec;
  }

  // The strict parser has no escape rule: a literal --- end line inside file
  // content cuts the block there (Task 1 handoff, decided here). The API
  // cannot signal that truncation, so every rendered plan carries this note.
  const fence = el("div", "banner banner-warn");
  fence.textContent = t(lang, "optimize.fence_note");
  sec.append(fence);

  sec.append(el("h3", "settings-subhead", t(lang, "optimize.diff_title")));

  const applicable = Array.isArray(result.applicable) ? result.applicable : [];
  if (applicable.length > 0) {
    const all = el("button", "btn-secondary", t(lang, "optimize.select_all"));
    all.type = "button";
    all.addEventListener("click", () => actions.onOptimizeSelectAll());
    sec.append(all);
  }
  for (const change of applicable) {
    sec.append(renderChange(change, opt.selected || [], lang, actions));
  }

  const proposals = Array.isArray(result.proposal_only) ? result.proposal_only : [];
  if (proposals.length > 0) {
    sec.append(el("h3", "settings-subhead", t(lang, "optimize.proposal_title")));
    for (const item of proposals) {
      const card = el("div", "proposal-only");
      const title = el("strong", "mono", item.path || "(no path)");
      const reason = el(
        "p",
        "section-desc",
        t(lang, "optimize.proposal_reason", { reason: item.reason || "-", line: item.line ?? "?" }),
      );
      card.append(title, reason);
      sec.append(card);
    }
  }

  const applyRow = el("div", "filter-row");
  const selectedCount = (opt.selected || []).length;
  const applyBtn = el(
    "button",
    "btn-primary",
    opt.applying ? t(lang, "optimize.apply_running") : t(lang, "optimize.apply", { count: selectedCount }),
  );
  applyBtn.type = "button";
  applyBtn.disabled = Boolean(opt.applying || frozen || selectedCount === 0);
  applyBtn.addEventListener("click", () => actions.onOptimizeApplyPreview());
  // A disabled Apply is never the CTA: with nothing selected the guide's next
  // step is `select_changes`, so marking this button would add a second
  // emphasized control next to the one the guide renders.
  if (selectedCount > 0) markNextStep(applyBtn, next, "apply_plan");
  applyRow.append(applyBtn);
  if (selectedCount === 0) {
    applyRow.append(el("span", "section-desc", t(lang, "optimize.apply_none")));
  }
  sec.append(applyRow);

  if (opt.applyError) {
    const err = el("div", "banner banner-danger");
    err.setAttribute("role", "alert");
    err.textContent = t(lang, "optimize.apply_failed", { detail: opt.applyError });
    sec.append(err);
  }
  if (opt.preview && opt.preview.would_apply) {
    sec.append(renderConfirmModal(state, actions));
  }
  if (opt.lastApplied) {
    const ok = el("div", "banner banner-info");
    ok.setAttribute("role", "status");
    ok.textContent = t(lang, "optimize.applied", {
      count: opt.lastApplied.applied.length,
      generation: opt.lastApplied.generation,
    });
    sec.append(ok);
  }
  return sec;
}

function renderChange(change, selected, lang, actions) {
  const card = el("div", "opt-change");
  const head = el("div", "opt-change-head");
  const box = el("input", "opt-check");
  box.type = "checkbox";
  box.checked = selected.includes(change.path);
  box.setAttribute("aria-label", change.path);
  box.addEventListener("change", () => actions.onOptimizeToggle(change.path));
  head.append(box);
  head.append(el("strong", "mono", change.path));
  const short = (change.expected_sha256 || "").slice(0, 12);
  head.append(el("span", "pill pill-neutral", t(lang, "optimize.checksum", { hash: short || "-" })));
  card.append(head);

  if (!change.after_text) {
    card.append(el("p", "section-desc", t(lang, "optimize.deletion_note")));
  }
  const lines = el("div", "diff-lines");
  for (const line of change.diff || []) {
    lines.append(diffLineRow(line, lang));
  }
  card.append(lines);
  return card;
}

function renderConfirmModal(state, actions) {
  const { lang } = state;
  const opt = state.optimize;
  const overlay = el("div", "modal-overlay");
  overlay.setAttribute("role", "dialog");
  overlay.setAttribute("aria-label", t(lang, "optimize.confirm_title"));
  const card = el("div", "modal-card");
  card.append(el("h3", "section-title", t(lang, "optimize.confirm_title")));
  card.append(
    el(
      "p",
      "section-desc",
      t(lang, "optimize.confirm_body", { count: (opt.preview.would_apply || []).length }),
    ),
  );
  const list = el("ul", "mono confirm-list");
  for (const path of opt.preview.would_apply || []) {
    list.append(el("li", "", path));
  }
  card.append(list);
  const row = el("div", "settings-actions");
  const ok = el(
    "button",
    "btn-primary",
    opt.applying ? t(lang, "optimize.apply_running") : t(lang, "optimize.confirm_ok"),
  );
  ok.type = "button";
  ok.disabled = Boolean(opt.applying);
  ok.addEventListener("click", () => actions.onOptimizeApplyConfirm());
  const back = el("button", "btn-secondary", t(lang, "optimize.confirm_cancel"));
  back.type = "button";
  back.addEventListener("click", () => actions.onOptimizeModalClose());
  row.append(ok, back);
  card.append(row);
  overlay.append(card);
  overlay.addEventListener("click", (ev) => {
    if (ev.target === overlay) actions.onOptimizeModalClose();
  });
  return overlay;
}

function renderHistoryCard(state, actions) {
  const { lang } = state;
  const opt = state.optimize;
  const sec = el("section", "panel-section");
  sec.append(el("h2", "section-title", t(lang, "optimize.history_title")));
  const history = Array.isArray(opt.history) ? opt.history : [];
  if (history.length === 0) {
    sec.append(el("p", "section-desc", t(lang, "optimize.history_empty")));
    return sec;
  }
  for (const entry of history) {
    const row = el("div", "history-row");
    row.append(el("span", "mono", entry.generation));
    row.append(el("span", "pill pill-neutral", String((entry.applied || []).length)));
    if (entry.restored) {
      row.append(el("span", "pill pill-good", t(lang, "optimize.rollback_done", { count: entry.restored.length })));
    }
    const armed = opt.armRollback === entry.generation;
    const btn = el(
      "button",
      "btn-secondary",
      armed
        ? t(lang, "optimize.rollback_armed", { generation: entry.generation })
        : t(lang, "optimize.rollback"),
    );
    btn.type = "button";
    btn.disabled = Boolean(opt.rollbackBusy) || Boolean(state.meta && state.meta.frozen);
    btn.addEventListener("click", () => actions.onOptimizeRollback(entry.generation));
    row.append(btn);
    sec.append(row);
  }
  if (opt.rollbackError) {
    const err = el("div", "banner banner-danger");
    err.setAttribute("role", "alert");
    err.textContent = t(lang, "optimize.rollback_failed", { detail: opt.rollbackError });
    sec.append(err);
  }
  return sec;
}

export function renderOptimizeTab(state, actions, next = null) {
  const { lang } = state;
  const opt = state.optimize;
  const sec = el("section", "panel-section");
  sec.append(el("h2", "section-title", t(lang, "optimize.title")));
  sec.append(el("p", "section-desc", t(lang, "optimize.subtitle")));

  const draft = opt.draft || defaultOptimizeDraft(state.filter, lang);
  const controls = el("div", "filter-row");
  controls.append(
    selectorField(
      "opt-harness",
      t(lang, "controls.harness"),
      harnessOptions(state),
      draft.harness || (state.filter && state.filter.harness) || "",
      (v) => actions.onOptimizeDraftChange("harness", v),
    ),
    selectorField(
      "opt-scope",
      t(lang, "controls.scope"),
      scopeOptions(state),
      draft.scope || "",
      (v) => actions.onOptimizeDraftChange("scope", v),
    ),
    selectorField(
      "opt-language",
      t(lang, "settings.language"),
      [["en", "en"], ["ja", "ja"]],
      draft.language || lang,
      (v) => actions.onOptimizeDraftChange("language", v),
    ),
  );
  sec.append(controls);

  const copy = harnessCopyMeta(draft.harness || (state.filter && state.filter.harness));
  sec.append(
    el(
      "p",
      "section-desc",
      t(lang, "optimize.roots_note", {
        harness: copy.displayName,
        root: copy.globalRef,
      }),
    ),
  );

  sec.append(renderBriefingCard(state, actions, next));
  sec.append(renderPlanCard(state, actions, next));
  sec.append(renderHistoryCard(state, actions));
  return sec;
}
