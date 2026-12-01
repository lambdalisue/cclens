/**
 * Pure DOM view builders for saniwalens web.
 *
 * Security invariant: uses strictly `createElement` / `textContent` /
 * `setAttribute` and never injects raw HTML strings.
 */

import { renderConfigUsageMap, renderOverheadChart } from "/assets/charts.js";
import { renderExtraTab } from "/assets/views_extra.js";
import { renderEmptyAction, renderWorkflowBand, renderWorkflowLocator } from "/assets/workflow.js";
import {
  failureCopy,
  formatAnalyzedTime,
  formatElapsed,
  formatTokens,
  glossaryEntry,
  harnessCopyMeta,
  loadModeGlossaryKey,
  localizeFrictionSuggestion,
  localizeLoadMode,
  localizeSurfaceKind,
  localizeWedge,
  t,
  wedgeToGlossaryKey,
} from "/assets/i18n.js";

const SVG_NS = "http://www.w3.org/2000/svg";

function el(tag, className = "", text = null) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== null && text !== undefined) {
    node.textContent = String(text);
  }
  return node;
}

function makePill(text, tone = "neutral") {
  return el("span", `pill pill-${tone}`, text);
}

/* ---- Accessible Glossary Popover ---- */

let activePopover = null;
let activePopoverAnchor = null;

export function closeGlossaryPopover() {
  if (activePopover) {
    activePopover.remove();
    activePopover = null;
  }
  if (activePopoverAnchor) {
    activePopoverAnchor.setAttribute("aria-expanded", "false");
    activePopoverAnchor = null;
  }
}

export function createGlossaryBadge(termKey, lang) {
  const entry = glossaryEntry(lang, termKey);
  const btn = el("button", "glossary-btn", "?");
  btn.type = "button";
  btn.setAttribute("aria-expanded", "false");
  btn.setAttribute("aria-label", entry ? `${entry.term}` : termKey);
  btn.title = entry ? entry.term : termKey;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    if (activePopoverAnchor === btn) {
      closeGlossaryPopover();
      return;
    }
    showGlossaryPopover(btn, termKey, lang);
  });
  return btn;
}

function showGlossaryPopover(anchor, termKey, lang) {
  closeGlossaryPopover();
  const entry = glossaryEntry(lang, termKey);
  if (!entry) return;

  const pop = el("div", "glossary-popover");
  pop.setAttribute("role", "dialog");
  pop.setAttribute("aria-label", entry.term);

  const head = el("div", "glossary-popover-head");
  const title = el("h4", "glossary-popover-title", entry.term);
  const closeBtn = el("button", "glossary-close-btn", "×");
  closeBtn.type = "button";
  closeBtn.setAttribute("aria-label", "Close");
  closeBtn.addEventListener("click", closeGlossaryPopover);
  head.append(title, closeBtn);

  const body = el("p", "glossary-popover-body", entry.body);
  pop.append(head, body);
  document.body.append(pop);

  const rect = anchor.getBoundingClientRect();
  const popRect = pop.getBoundingClientRect();
  const left = Math.min(
    Math.max(12, rect.left),
    window.innerWidth - popRect.width - 12,
  );
  const top =
    rect.bottom + popRect.height + 10 <= window.innerHeight
      ? rect.bottom + 6
      : Math.max(12, rect.top - popRect.height - 6);
  pop.style.left = `${left}px`;
  pop.style.top = `${top}px`;

  anchor.setAttribute("aria-expanded", "true");
  activePopover = pop;
  activePopoverAnchor = anchor;
}

/* ---- Toast & Clipboard ---- */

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

const copyResetTimers = new WeakMap();

// The clipboard is the one route a rendered command takes into the user's
// shell, so every interpolated argument must survive a paste. This mirrors
// the server's `shell_quote` (src/web/optimize.rs): a non-empty run of ASCII
// alphanumerics and `_-./:` needs no quoting; anything else goes out in
// single quotes with inner quotes doubled, so the shell peels the quoting
// back off and one intact argument reaches the command.
const SHELL_SAFE = /^[A-Za-z0-9_.:/-]+$/;

export function shellQuoteArg(value) {
  const s = String(value ?? "");
  if (s === "") return "''";
  if (SHELL_SAFE.test(s)) return s;
  return `'${s.split("'").join(`'\\''`)}'`;
}

async function copyCommand(cmd, btn, lang) {
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(cmd);
    } else {
      const ta = el("textarea");
      ta.value = cmd;
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.append(ta);
      ta.select();
      document.execCommand("copy");
      ta.remove();
    }
    const defaultLabel = btn.dataset.defaultLabel || t(lang, "health.copy");
    btn.textContent = t(lang, "health.copied");
    showToast(t(lang, "health.copy_toast"));
    const prevTimer = copyResetTimers.get(btn);
    if (prevTimer) clearTimeout(prevTimer);
    const timer = setTimeout(() => {
      copyResetTimers.delete(btn);
      btn.textContent = defaultLabel;
    }, 1500);
    copyResetTimers.set(btn, timer);
  } catch {
    showToast(cmd);
  }
}

function makeCliBox(cmd, lang) {
  const box = el("div", "cli-box");
  const code = el("code", "cli-code", cmd);
  const copyLabel = t(lang, "health.copy");
  const btn = el("button", "copy-btn", copyLabel);
  btn.type = "button";
  btn.dataset.defaultLabel = copyLabel;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    copyCommand(cmd, btn, lang);
  });
  box.append(code, btn);
  return box;
}

/* ---- Auth Gate View ---- */

export function renderAuthGate(root, { lang, errorMsg, onSubmitCode, reconnect, onRetryConnection }) {
  closeGlossaryPopover();
  root.replaceChildren();

  // The reconnect screen is the auth gate plus the reason the session was
  // lost: a restarted server (refused token) or a stopped one (unreachable).
  const unreachable = Boolean(reconnect) && reconnect.reason === "unreachable";
  const card = el("div", reconnect ? "auth-card reconnect-card" : "auth-card");
  const title = el(
    "h1",
    "section-title",
    t(lang, reconnect ? "reconnect.title" : "auth.title"),
  );
  const body = el(
    "p",
    "section-desc",
    reconnect
      ? t(lang, unreachable ? "reconnect.unreachable" : "reconnect.refused")
      : t(lang, "auth.body"),
  );
  const hint = el(
    "p",
    "section-desc",
    reconnect
      ? t(lang, unreachable ? "reconnect.unreachable_next" : "reconnect.refused_next")
      : t(lang, "auth.hint"),
  );
  hint.style.marginTop = "0.6rem";

  const form = el("form", "auth-form");
  const input = el("input", "auth-input");
  input.type = "text";
  input.placeholder = t(lang, "auth.placeholder");
  input.setAttribute("aria-label", t(lang, "auth.title"));

  const btn = el("button", "btn-primary", t(lang, "auth.submit"));
  btn.type = "submit";
  form.append(input, btn);

  form.addEventListener("submit", (ev) => {
    ev.preventDefault();
    onSubmitCode(input.value);
  });

  card.append(title, body, hint);
  if (unreachable && onRetryConnection) {
    const retry = el("button", "btn-secondary reconnect-retry", t(lang, "reconnect.retry"));
    retry.type = "button";
    retry.style.marginTop = "0.6rem";
    retry.addEventListener("click", () => onRetryConnection());
    card.append(retry);
  }
  if (errorMsg) {
    const err = el("div", "banner banner-danger");
    err.style.marginTop = "0.75rem";
    err.textContent = errorMsg;
    card.append(err);
  }
  card.append(form);
  root.append(card);
}

/* ---- Top Control Bar ---- */

function makeLensIcon() {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("width", "18");
  svg.setAttribute("height", "18");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2.2");
  svg.setAttribute("aria-hidden", "true");
  const c = document.createElementNS(SVG_NS, "circle");
  c.setAttribute("cx", "11");
  c.setAttribute("cy", "11");
  c.setAttribute("r", "7");
  const l = document.createElementNS(SVG_NS, "line");
  l.setAttribute("x1", "16.5");
  l.setAttribute("y1", "16.5");
  l.setAttribute("x2", "21");
  l.setAttribute("y2", "21");
  svg.append(c, l);
  return svg;
}

function renderTopBar(state, actions) {
  const { meta, lang, filter } = state;
  const header = el("header", "topbar");
  const inner = el("div", "topbar-inner");

  // Brand + freshness pills
  const left = el("div", "brand-group");
  const mark = el("div", "brand-mark");
  mark.append(makeLensIcon());
  const titleWrap = el("div");
  titleWrap.append(
    el("h1", "brand-title", t(lang, "app.title")),
    el("p", "brand-subtitle", t(lang, "app.subtitle")),
  );
  left.append(mark, titleWrap);

  if (meta) {
    const badges = el("div", "meta-badges");
    badges.append(
      makePill(meta.frozen ? t(lang, "badge.frozen") : t(lang, "badge.live"), meta.frozen ? "warn" : "good"),
      makePill(t(lang, "badge.sessions", { count: meta.session_count }), "neutral"),
      makePill(t(lang, "badge.projects", { count: meta.project_count }), "neutral"),
      makePill(
        meta.analyzed_at
          ? t(lang, "badge.analyzed_at", { time: formatAnalyzedTime(meta.analyzed_at) })
          : t(lang, "badge.never_analyzed"),
        meta.analyzed_at ? "neutral" : "warn",
      ),
    );
    left.append(badges);
  }

  // Controls
  const controls = el("div", "controls-group");

  const makeControlField = (selectId, labelText, extraBadge = null) => {
    const field = el("div", "control-field");
    const label = el("label", "control-label", labelText);
    label.htmlFor = selectId;
    field.append(label);
    if (extraBadge) field.append(extraBadge);
    const sel = el("select", "control-select");
    sel.id = selectId;
    sel.setAttribute("aria-label", labelText);
    return { field, sel };
  };

  // Harness selector
  if (meta && Array.isArray(meta.available_harnesses)) {
    const { field, sel } = makeControlField("control-harness", t(lang, "controls.harness"));
    for (const h of meta.available_harnesses) {
      const opt = el("option", "", h.display_name);
      opt.value = h.id;
      if (h.id === filter.harness) opt.selected = true;
      sel.append(opt);
    }
    if (!meta.harness_switchable) {
      sel.disabled = true;
      sel.title = t(lang, "controls.harness_locked", { harness: filter.harness });
    }
    sel.addEventListener("change", () => actions.onHarnessChange(sel.value));
    field.append(sel);
    controls.append(field);
  }

  // Scope selector
  {
    const { field, sel } = makeControlField(
      "control-scope",
      t(lang, "controls.scope"),
      createGlossaryBadge("scope", lang),
    );
    const scopeOptions = [
      { value: "", label: t(lang, "controls.scope_all") },
      { value: "global", label: t(lang, "controls.scope_global") },
      { value: "project", label: t(lang, "controls.scope_project_all") },
    ];
    const projects = (meta && Array.isArray(meta.projects)) ? meta.projects : [];
    for (const proj of projects) {
      scopeOptions.push({ value: `project:${proj}`, label: `project:${proj}` });
    }
    for (const o of scopeOptions) {
      const opt = el("option", "", o.label);
      opt.value = o.value;
      if (o.value === filter.scope) opt.selected = true;
      sel.append(opt);
    }
    sel.addEventListener("change", () => actions.onScopeChange(sel.value));
    field.append(sel);
    controls.append(field);
  }

  // Time window selector
  {
    const { field, sel } = makeControlField("control-window", t(lang, "controls.window"));
    for (const [val, key] of [
      ["all", "controls.window_all"],
      ["7d", "controls.window_7d"],
      ["30d", "controls.window_30d"],
      ["custom", "controls.window_custom"],
    ]) {
      const opt = el("option", "", t(lang, key));
      opt.value = val;
      if (val === filter.windowPreset) opt.selected = true;
      sel.append(opt);
    }
    sel.addEventListener("change", () => actions.onWindowPresetChange(sel.value));
    field.append(sel);
    controls.append(field);

    if (filter.windowPreset === "custom") {
      const dateBox = el("div", "custom-window-fields");
      const since = el("input", "control-input");
      since.type = "date";
      since.value = filter.since || "";
      since.setAttribute("aria-label", t(lang, "controls.since"));
      since.addEventListener("change", () => actions.onCustomDatesChange(since.value, until.value));
      const until = el("input", "control-input");
      until.type = "date";
      until.value = filter.until || "";
      until.setAttribute("aria-label", t(lang, "controls.until"));
      until.addEventListener("change", () => actions.onCustomDatesChange(since.value, until.value));
      dateBox.append(since, el("span", "control-label", "–"), until);
      controls.append(dateBox);
    }
  }

  // Reload current store data without dropping the in-memory session token
  {
    const btn = el(
      "button",
      "btn-secondary reload-btn",
      state.loading ? t(lang, "controls.reloading") : t(lang, "controls.reload"),
    );
    btn.type = "button";
    btn.disabled = Boolean(state.loading);
    btn.setAttribute("aria-busy", String(Boolean(state.loading)));
    btn.addEventListener("click", () => actions.onReload());
    controls.append(btn);
  }

  // Single-file HTML snapshot export
  {
    const btn = el(
      "button",
      "btn-secondary export-btn",
      state.exporting ? t(lang, "export.preparing") : t(lang, "export.button"),
    );
    btn.type = "button";
    btn.disabled = Boolean(state.exporting) || !meta || !meta.store_exists;
    btn.addEventListener("click", () => actions.onExport());
    controls.append(btn);
  }

  // EN / JA Toggle + one-click "save this language as default"
  {
    const group = el("div", "lang-toggle");
    group.setAttribute("role", "group");
    group.setAttribute("aria-label", "Language");
    for (const code of ["en", "ja"]) {
      const btn = el("button", "lang-btn", code.toUpperCase());
      btn.type = "button";
      btn.setAttribute("aria-pressed", String(lang === code));
      btn.addEventListener("click", () => actions.onLanguageChange(code));
      group.append(btn);
    }
    controls.append(group);
    const saveLang = el("button", "btn-secondary lang-save-btn", t(lang, "controls.save_default_lang"));
    saveLang.type = "button";
    saveLang.title = t(lang, "controls.save_default_lang");
    saveLang.addEventListener("click", () => actions.onSaveDefaultLanguage());
    controls.append(saveLang);
    if (state.langSaveMsg) {
      const note = el("span", "lang-save-note", state.langSaveMsg);
      note.setAttribute("role", "status");
      controls.append(note);
    }
  }

  // Settings (config.toml editor) toggle
  {
    const btn = el("button", "btn-secondary settings-btn", t(lang, "controls.settings"));
    btn.type = "button";
    btn.setAttribute("aria-expanded", String(Boolean(state.settingsOpen)));
    btn.addEventListener("click", () => actions.onSettingsToggle());
    controls.append(btn);
  }

  // Storage cleanup (plans/backups manager) toggle
  {
    const btn = el("button", "btn-secondary cleanup-btn", t(lang, "cleanup.toggle"));
    btn.type = "button";
    btn.setAttribute("aria-expanded", String(Boolean(state.cleanupOpen)));
    btn.addEventListener("click", () => actions.onCleanupToggle());
    controls.append(btn);
  }

  inner.append(left, controls);
  header.append(inner);
  return header;
}

/* ---- Settings panel (config.toml GUI editor) ---- */

function settingsHarnessOptions(state) {
  const meta = state.meta;
  if (meta && Array.isArray(meta.available_harnesses) && meta.available_harnesses.length > 0) {
    return meta.available_harnesses.map((h) => ({ value: h.id, label: h.display_name }));
  }
  return [
    { value: "claude", label: "Claude Code" },
    { value: "opencode", label: "opencode" },
    { value: "kilocode", label: "kilocode" },
  ];
}

function renderSettingsPanel(state, actions) {
  const { lang } = state;
  const draft = state.settingsDraft || { defaultHarness: "", language: lang, profiles: [] };
  const section = el("section", "panel-section settings-panel");
  section.setAttribute("aria-label", t(lang, "settings.title"));
  section.append(el("h2", "section-title", t(lang, "settings.title")));
  section.append(el("p", "section-subtitle", t(lang, "settings.description")));

  if (state.settingsLoading) {
    const bar = el("div", "banner banner-info");
    bar.setAttribute("role", "status");
    bar.textContent = t(lang, "settings.loading");
    section.append(bar);
    return section;
  }
  const config = state.settingsConfig;
  if (!config) {
    const bar = el("div", "banner banner-danger");
    bar.textContent = state.settingsError || t(lang, "settings.load_failed");
    const close = el("button", "btn-secondary", t(lang, "settings.close"));
    close.type = "button";
    close.addEventListener("click", () => actions.onSettingsToggle());
    section.append(bar, close);
    return section;
  }

  section.append(
    el("p", "mono settings-path", config.path || t(lang, "settings.path_missing")),
  );

  // Default harness
  {
    const field = el("div", "control-field");
    const label = el("label", "control-label", t(lang, "settings.default_harness"));
    label.htmlFor = "settings-harness";
    const sel = el("select", "control-select");
    sel.id = "settings-harness";
    for (const o of settingsHarnessOptions(state)) {
      const opt = el("option", "", o.label);
      opt.value = o.value;
      if (o.value === draft.defaultHarness) opt.selected = true;
      sel.append(opt);
    }
    sel.addEventListener("change", () => actions.onSettingsDraftChange("defaultHarness", sel.value));
    field.append(label, sel);
    section.append(field);
  }

  // Language
  {
    const field = el("div", "control-field");
    const label = el("label", "control-label", t(lang, "settings.language"));
    label.htmlFor = "settings-language";
    const sel = el("select", "control-select");
    sel.id = "settings-language";
    for (const code of ["en", "ja"]) {
      const opt = el("option", "", code);
      opt.value = code;
      if (code === draft.language) opt.selected = true;
      sel.append(opt);
    }
    sel.addEventListener("change", () => actions.onSettingsDraftChange("language", sel.value));
    field.append(label, sel);
    section.append(field);
  }

  // Profiles
  section.append(el("h3", "settings-subhead", t(lang, "settings.profiles")));
  if (!draft.profiles || draft.profiles.length === 0) {
    section.append(el("p", "settings-empty", t(lang, "settings.no_profiles")));
  } else {
    const list = el("ul", "settings-profiles");
    for (const p of draft.profiles) {
      const item = el("li", "settings-profile");
      item.append(
        el("span", "mono", p.name),
        el("span", "", " — "),
        el("span", "", p.harness),
      );
      list.append(item);
    }
    section.append(list);
  }
  {
    const row = el("div", "settings-add-row");
    const nameLabel = el("label", "control-label", t(lang, "settings.profile_name"));
    nameLabel.htmlFor = "settings-profile-name";
    const nameInput = el("input", "control-input");
    nameInput.type = "text";
    nameInput.id = "settings-profile-name";
    nameInput.value = draft.newName || "";
    nameInput.setAttribute("placeholder", "work");
    nameInput.addEventListener("input", () => actions.onSettingsNameInput(nameInput.value));
    const harnessLabel = el("label", "control-label", t(lang, "settings.profile_harness"));
    harnessLabel.htmlFor = "settings-profile-harness";
    const harnessSel = el("select", "control-select");
    harnessSel.id = "settings-profile-harness";
    for (const o of settingsHarnessOptions(state)) {
      const opt = el("option", "", o.label);
      opt.value = o.value;
      if (o.value === (draft.newHarness || "claude")) opt.selected = true;
      harnessSel.append(opt);
    }
    harnessSel.addEventListener("change", () =>
      actions.onSettingsDraftChange("newHarness", harnessSel.value),
    );
    const add = el("button", "btn-secondary", t(lang, "settings.profile_add"));
    add.type = "button";
    add.addEventListener("click", () => actions.onSettingsAddProfile());
    row.append(nameLabel, nameInput, harnessLabel, harnessSel, add);
    section.append(row);
  }

  if (state.settingsStatus) {
    const bar = el(
      "div",
      state.settingsStatus.ok ? "banner banner-info" : "banner banner-danger",
    );
    bar.setAttribute("role", "status");
    bar.textContent = state.settingsStatus.text;
    section.append(bar);
  }

  {
    const row = el("div", "settings-actions");
    const save = el(
      "button",
      "btn-primary",
      state.settingsSaving ? t(lang, "settings.saving") : t(lang, "settings.save"),
    );
    save.type = "button";
    save.disabled = Boolean(state.settingsSaving);
    save.addEventListener("click", () => actions.onSettingsSave());
    const close = el("button", "btn-secondary", t(lang, "settings.close"));
    close.type = "button";
    close.addEventListener("click", () => actions.onSettingsToggle());
    row.append(save, close);
    section.append(row);
  }
  return section;
}

/* ---- Cleanup panel (plans/backups manager) ---- */

function renderCleanupPanel(state, actions) {
  const { lang } = state;
  const box = state.cleanup || {};
  const section = el("section", "panel-section cleanup-panel");
  section.setAttribute("aria-label", t(lang, "cleanup.title"));
  section.append(el("h2", "section-title", t(lang, "cleanup.title")));
  section.append(el("p", "section-desc", t(lang, "cleanup.subtitle")));

  const frozen = Boolean(state.meta && state.meta.frozen);
  if (frozen) {
    const note = el("div", "banner banner-info");
    note.setAttribute("role", "status");
    note.textContent = t(lang, "cleanup.frozen");
    section.append(note);
  }

  if (box.loading) {
    const bar = el("div", "banner banner-info");
    bar.setAttribute("role", "status");
    bar.textContent = t(lang, "cleanup.loading");
    section.append(bar);
    return section;
  }
  if (!box.data) {
    const bar = el("div", "banner banner-danger");
    bar.textContent = box.error || t(lang, "cleanup.load_failed");
    const row = el("div", "settings-actions");
    const retry = el("button", "btn-secondary", t(lang, "cleanup.refresh"));
    retry.type = "button";
    retry.addEventListener("click", () => actions.onCleanupRefresh());
    const close = el("button", "btn-secondary", t(lang, "cleanup.close"));
    close.type = "button";
    close.addEventListener("click", () => actions.onCleanupToggle());
    row.append(retry, close);
    section.append(bar, row);
    return section;
  }

  const data = box.data;
  section.append(
    el("p", "mono cleanup-total", t(lang, "cleanup.total", {
      count: data.total_count,
      size: data.total_display,
    })),
  );

  if (!data.areas || data.areas.length === 0 || data.total_count === 0) {
    section.append(el("p", "settings-empty", t(lang, "cleanup.empty")));
  } else {
    for (const area of data.areas) {
      section.append(el("h3", "settings-subhead", `${area.area} (${area.count})`));
      if (!area.entries || area.entries.length === 0) {
        section.append(el("p", "settings-empty", t(lang, "cleanup.empty")));
        continue;
      }
      const table = el("table", "cleanup-table");
      const head = el("tr", "");
      head.append(
        el("th", "", t(lang, "cleanup.col_name")),
        el("th", "", t(lang, "cleanup.col_size")),
        el("th", "", t(lang, "cleanup.col_modified")),
      );
      table.append(head);
      for (const entry of area.entries) {
        const row = el("tr", "");
        row.append(
          el("td", "mono", entry.name),
          el("td", "", entry.size_display),
          el("td", "mono", (entry.modified || "").replace("T", " ")),
        );
        table.append(row);
      }
      section.append(table);
    }
  }

  // Keep-N controls + two-step confirmed delete.
  {
    const field = el("div", "control-field");
    const label = el("label", "control-label", t(lang, "cleanup.keep_label"));
    label.htmlFor = "cleanup-keep";
    const input = el("input", "control-input");
    input.type = "number";
    input.id = "cleanup-keep";
    input.min = "0";
    input.step = "1";
    input.value = box.keepRaw !== undefined && box.keepRaw !== null ? box.keepRaw : "2";
    input.setAttribute("aria-label", t(lang, "cleanup.keep_label"));
    input.addEventListener("input", () => actions.onCleanupKeepInput(input.value));
    const previewBtn = el(
      "button",
      "btn-secondary",
      box.previewing ? t(lang, "cleanup.previewing") : t(lang, "cleanup.preview"),
    );
    previewBtn.type = "button";
    previewBtn.disabled = Boolean(box.previewing || box.applying || frozen);
    previewBtn.addEventListener("click", () => actions.onCleanupPreview());
    field.append(label, input, previewBtn);
    section.append(field);
  }

  if (box.status) {
    const bar = el(
      "div",
      box.status.ok ? "banner banner-info" : "banner banner-danger",
    );
    bar.setAttribute("role", "status");
    bar.textContent = box.status.text;
    section.append(bar);
  }

  if (box.preview) {
    const preview = box.preview;
    if (preview.victim_count === 0) {
      section.append(
        el("p", "settings-empty", t(lang, "cleanup.preview_none", { keep: preview.keep })),
      );
    } else {
      section.append(
        el("p", "cleanup-preview", t(lang, "cleanup.preview_summary", {
          count: preview.victim_count,
          size: preview.freed_display,
        })),
      );
      const skippedCount = (preview.areas || []).reduce(
        (sum, area) => sum + (area.skipped ? area.skipped.length : 0),
        0,
      );
      if (skippedCount > 0) {
        section.append(
          el("p", "cleanup-skipped", t(lang, "cleanup.skipped", { count: skippedCount })),
        );
      }
      if (!box.armed) {
        const del = el(
          "button",
          "btn-primary",
          t(lang, "cleanup.apply", { count: preview.victim_count }),
        );
        del.type = "button";
        del.disabled = Boolean(box.applying || frozen);
        del.addEventListener("click", () => actions.onCleanupApply());
        section.append(del);
      } else {
        section.append(
          el("p", "banner banner-warn", t(lang, "cleanup.confirm", {
            count: preview.victim_count,
            size: preview.freed_display,
          })),
        );
        const del = el(
          "button",
          "btn-primary",
          box.applying ? t(lang, "cleanup.applying") : t(lang, "cleanup.apply", { count: preview.victim_count }),
        );
        del.type = "button";
        del.disabled = Boolean(box.applying || frozen);
        del.addEventListener("click", () => actions.onCleanupApply());
        section.append(del);
      }
    }
  }

  {
    const row = el("div", "settings-actions");
    const refresh = el("button", "btn-secondary", t(lang, "cleanup.refresh"));
    refresh.type = "button";
    refresh.addEventListener("click", () => actions.onCleanupRefresh());
    const close = el("button", "btn-secondary", t(lang, "cleanup.close"));
    close.type = "button";
    close.addEventListener("click", () => actions.onCleanupToggle());
    row.append(refresh, close);
    section.append(row);
  }
  return section;
}

/* ---- Primary navigation (ARIA tablist) ---- */

export const NAV_TABS = ["overview", "trend", "friction", "usage", "prompts", "sql", "optimize"];

function renderNav(state, actions) {
  const { lang } = state;
  const active = state.tab || "overview";
  const nav = el("nav", "primary-nav");
  const list = el("div", "nav-tablist");
  list.setAttribute("role", "tablist");
  list.setAttribute("aria-label", t(lang, "nav.label"));
  NAV_TABS.forEach((tab, idx) => {
    const btn = el("button", "nav-tab", t(lang, `nav.${tab}`));
    btn.type = "button";
    btn.id = `nav-tab-${tab}`;
    btn.setAttribute("role", "tab");
    btn.setAttribute("aria-selected", String(tab === active));
    btn.tabIndex = tab === active ? 0 : -1;
    btn.addEventListener("click", () => actions.onNavChange(tab));
    btn.addEventListener("keydown", (ev) => {
      let next = null;
      if (ev.key === "ArrowRight") next = NAV_TABS[(idx + 1) % NAV_TABS.length];
      else if (ev.key === "ArrowLeft") next = NAV_TABS[(idx - 1 + NAV_TABS.length) % NAV_TABS.length];
      else if (ev.key === "Home") next = NAV_TABS[0];
      else if (ev.key === "End") next = NAV_TABS[NAV_TABS.length - 1];
      if (next) {
        ev.preventDefault();
        actions.onNavChange(next, { focus: true });
      }
    });
    if (state.navFocus === tab) {
      setTimeout(() => btn.focus(), 0);
    }
    list.append(btn);
  });
  nav.append(list);
  return nav;
}

/* ---- Main Dashboard Renderer ---- */

export function renderDashboard(root, state, actions) {
  closeGlossaryPopover();
  root.replaceChildren();

  root.append(renderTopBar(state, actions));
  root.append(renderNav(state, actions));
  // The one-line workflow position sits directly under the nav on every tab
  // but Overview, where the full band takes over; the two never coexist.
  if (state.meta && state.tab && state.tab !== "overview") {
    root.append(renderWorkflowLocator(state, actions));
  }

  const main = el("main", "dashboard-main");
  const { meta, doctor, overhead, waste, inventory, lang, loading, errorMsg } = state;

  if (loading || state.bootPhase) {
    const bar = el("div", "banner banner-info boot-banner");
    bar.setAttribute("role", "status");
    if (state.bootPhase === "exchange") {
      bar.append(el("div", "boot-phase", t(lang, "boot.exchanging")));
    } else if (state.bootPhase === "reconnect") {
      bar.append(el("div", "boot-phase", t(lang, "boot.reconnecting")));
    } else if (state.bootPhase === "views") {
      bar.append(el("div", "boot-phase", t(lang, "boot.views")));
    } else if (state.bootPhase === "finishing") {
      bar.append(el("div", "boot-phase", t(lang, "boot.finishing")));
    } else if (state.bootPhase) {
      bar.append(el("div", "boot-phase", t(lang, "boot.connecting")));
    } else {
      bar.append(el("div", "boot-phase", t(lang, "controls.loading")));
    }
    if (Array.isArray(state.bootLog) && state.bootLog.length > 0) {
      const tail = el("ul", "mono boot-log");
      tail.setAttribute("aria-label", t(lang, "boot.log_label"));
      for (const line of state.bootLog) {
        const secs = typeof line.at === "number" ? line.at.toFixed(1) : "0.0";
        tail.append(el("li", "", `+${secs}s ${t(lang, line.key, line.params || {})}`));
      }
      bar.append(tail);
    }
    main.append(bar);
  }

  if (errorMsg) {
    const err = el("div", "banner banner-danger");
    err.append(el("strong", "", t(lang, "error.fetch_title")), el("span", "", errorMsg));
    if (state.bootFailed) {
      const retry = el("button", "btn-secondary", t(lang, "controls.retry"));
      retry.type = "button";
      retry.addEventListener("click", () => actions.onRetryBoot());
      err.append(retry);
    }
    main.append(err);
  }

  // Failures outside any job: a config.toml the server could not read, and
  // server-internal faults that would otherwise sit on stderr only.
  if (meta && meta.config_error) {
    const copy = failureCopy(lang, meta.config_error);
    const b = el("div", "banner banner-warn config-error-banner");
    b.setAttribute("role", "status");
    b.append(
      el("span", "", t(lang, "failure.config_banner", { cause: meta.config_error.cause || "" })),
      el("span", "", ` ${copy ? copy.action : ""}`),
    );
    main.append(b);
  }
  if (meta && Array.isArray(meta.health) && meta.health.length > 0) {
    const latest = meta.health[meta.health.length - 1];
    const copy = failureCopy(lang, latest);
    // The record time is a fact the server stamps (epoch ms); a payload
    // without it (an older server) keeps the count/cause banner instead of
    // guessing an age.
    const recorded = Number(latest.recorded_at_ms);
    const hasTime = Number.isFinite(recorded);
    const key = hasTime ? "failure.health_banner_elapsed" : "failure.health_banner";
    const params = { count: meta.health.length, cause: latest.cause || "" };
    if (hasTime) {
      params.elapsed = formatElapsed(lang, Date.now() - recorded);
    }
    const b = el("div", "banner banner-warn server-health-banner");
    b.setAttribute("role", "status");
    b.append(el("span", "", t(lang, key, params)), el("span", "", ` ${copy ? copy.action : ""}`));
    main.append(b);
  }

  // Degraded evidence banners from /api/views/waste
  if (waste && waste.unknown_load_modes && waste.unknown_load_modes.count > 0) {
    const b = el("div", "banner banner-warn");
    b.textContent = t(lang, "health.degraded_unknown_modes", {
      count: waste.unknown_load_modes.count,
      labels: (waste.unknown_load_modes.labels || []).join(", "),
    });
    main.append(b);
  }
  if (waste && Array.isArray(waste.unresolved_rules) && waste.unresolved_rules.length > 0) {
    const b = el("div", "banner banner-warn");
    b.textContent = t(lang, "health.degraded_unresolved_rules", {
      count: waste.unresolved_rules.length,
      rules: waste.unresolved_rules.join(", "),
    });
    main.append(b);
  }

  if (state.settingsOpen) {
    main.append(renderSettingsPanel(state, actions));
  }

  if (state.cleanupOpen) {
    main.append(renderCleanupPanel(state, actions));
  }

  if (meta && !meta.store_exists) {
    // The band stays first even without a store: step 1 is the way out of
    // this screen, and its analyze run replaces the terminal round-trip.
    if (state.tab === "overview" || !state.tab) {
      main.append(renderWorkflowBand(state, actions));
    }
    const sec = el("section", "panel-section");
    const box = el("div", "empty-state");
    const reloadRow = el("div", "empty-state-actions");
    const reloadBtn = el(
      "button",
      "btn-secondary",
      loading ? t(lang, "controls.reloading") : t(lang, "empty.reload_action"),
    );
    reloadBtn.type = "button";
    reloadBtn.disabled = Boolean(loading);
    reloadBtn.addEventListener("click", () => actions.onReload());
    reloadRow.append(
      renderEmptyAction("no_store", state, actions, { className: "empty-state-cta" }),
      reloadBtn,
    );
    box.append(
      el("h2", "empty-state-title", t(lang, "empty.no_store_title", { harness: state.filter.harness })),
      el("p", "empty-state-body", t(lang, "empty.no_store_body")),
      makeCliBox(`saniwalens --harness ${state.filter.harness} analyze`, lang),
      reloadRow,
    );
    sec.append(box);
    main.append(sec);
  } else {
    if (!state.tab || state.tab === "overview") {
      main.append(
        renderWorkflowBand(state, actions),
        renderHealthSection({ meta, doctor, overhead, waste, state, actions }),
        renderOverheadSection({ overhead, state }),
        renderConfigUsageSection({ waste, inventory, state, actions }),
      );
    } else {
      main.append(renderExtraTab(state.tab, state, actions));
    }
  }

  root.append(main);

  const footer = el("footer", "app-footer");
  footer.append(
    el("span", "", t(lang, "footer.privacy")),
    el("span", "mono", meta ? t(lang, "footer.store", { path: meta.store_path }) : ""),
  );
  root.append(footer);
}

/* ---- Section 1: Health Check & Story Cards ---- */

function renderHealthSection({ doctor, overhead, waste, state, actions }) {
  const { lang, filter, loading } = state;
  const hCopy = harnessCopyMeta(filter.harness);
  const sec = el("section", "panel-section");
  // Anchor target for the workflow band's step 2 ("read the health check").
  sec.id = "health-section";

  const header = el("div", "section-header");
  const titleWrap = el("div");
  const titleRow = el("div", "section-title-row");
  titleRow.append(el("h2", "section-title", t(lang, "health.title")));
  titleWrap.append(titleRow, el("p", "section-desc", t(lang, "health.subtitle")));
  header.append(titleWrap);
  sec.append(header);

  if (!doctor || doctor.empty || doctor.session_count === 0) {
    const box = el("div", "empty-state");
    const reloadRow = el("div", "empty-state-actions");
    const reloadBtn = el(
      "button",
      "btn-secondary",
      loading ? t(lang, "controls.reloading") : t(lang, "empty.reload_action"),
    );
    reloadBtn.type = "button";
    reloadBtn.disabled = Boolean(loading);
    reloadBtn.addEventListener("click", () => actions.onReload());
    reloadRow.append(
      renderEmptyAction("no_sessions", state, actions, { className: "empty-state-cta" }),
      reloadBtn,
    );
    box.append(
      el("h3", "empty-state-title", t(lang, "empty.no_sessions_title")),
      el("p", "empty-state-body", t(lang, "empty.no_sessions_body")),
      makeCliBox(`saniwalens --harness ${filter.harness} analyze`, lang),
      reloadRow,
    );
    sec.append(box);
    return sec;
  }

  const hero = el(
    "p",
    "section-desc",
    t(lang, "health.hero", {
      sessions: doctor.session_count,
      projects: doctor.project_count,
      harness: hCopy.displayName,
    }),
  );
  hero.style.marginBottom = "0.85rem";
  hero.style.fontWeight = "600";
  hero.style.color = "var(--ink)";
  sec.append(hero);

  // KPI strip
  const kpis = el("div", "kpi-grid");

  // 1. Floor KPI
  {
    const floorVal = overhead && overhead.floor !== null && overhead.floor !== undefined
      ? overhead.floor
      : (doctor.global && doctor.global.floor > 0 ? doctor.global.floor : null);
    const cfgTok = overhead ? overhead.config_tokens : (doctor.global ? doctor.global.config_tokens : 0);
    const resTok = overhead && overhead.residual !== null && overhead.residual !== undefined
      ? overhead.residual
      : (floorVal !== null ? Math.max(0, floorVal - cfgTok) : null);

    const card = el("div", "kpi-card");
    const lbl = el("div", "kpi-label");
    lbl.append(el("span", "", t(lang, "health.kpi_floor")), createGlossaryBadge("floor", lang));
    const val = el(
      "div",
      "kpi-value mono",
      floorVal !== null ? `${formatTokens(floorVal)} tok` : t(lang, "health.kpi_floor_unknown"),
    );
    const subText =
      floorVal === null
        ? "-"
        : cfgTok >= floorVal && resTok === 0
          ? t(lang, "health.kpi_floor_sub_clamped", { config: formatTokens(cfgTok) })
          : t(lang, "health.kpi_floor_sub", {
              config: formatTokens(cfgTok),
              residual: formatTokens(resTok ?? 0),
            });
    card.append(lbl, val, el("div", "kpi-sub", subText));
    kpis.append(card);
  }

  // 2. Output KPI (when global scope is included)
  if (doctor.global) {
    const g = doctor.global;
    const card = el("div", "kpi-card");
    card.append(
      el("div", "kpi-label", t(lang, "health.kpi_output")),
      el("div", "kpi-value mono", `${formatTokens((g.main_out || 0) + (g.sub_tokens || 0))} tok`),
      el(
        "div",
        "kpi-sub",
        t(lang, "health.kpi_output_sub", {
          main: formatTokens(g.main_out || 0),
          sub: formatTokens(g.sub_tokens || 0),
          runs: g.sub_agents || 0,
        }),
      ),
    );
    kpis.append(card);
  }

  // 3. Waste KPI
  {
    const wedges = waste && Array.isArray(waste.wedges) ? waste.wedges : [];
    const reclaimable = wedges.reduce((sum, w) => sum + Number(w.savings_tokens || 0), 0);
    const card = el("div", "kpi-card");
    const lbl = el("div", "kpi-label");
    lbl.append(el("span", "", t(lang, "health.kpi_waste")), createGlossaryBadge("wedge", lang));
    card.append(
      lbl,
      el("div", "kpi-value mono", String(wedges.length)),
      el(
        "div",
        "kpi-sub",
        t(lang, "health.kpi_waste_sub", {
          tokens: `${formatTokens(reclaimable)} tok`,
          count: wedges.length,
        }),
      ),
    );
    kpis.append(card);
  }

  // 4. Prompting Mix KPI (when global scope is included)
  if (doctor.global) {
    const g = doctor.global;
    const card = el("div", "kpi-card");
    const hasMix = g.steer_pct !== null && g.steer_pct !== undefined && g.correct_pct !== null && g.correct_pct !== undefined;
    card.append(
      el("div", "kpi-label", t(lang, "health.kpi_prompt_mix")),
      el(
        "div",
        "kpi-value mono",
        hasMix ? `${g.steer_pct}% / ${g.correct_pct}%` : t(lang, "health.kpi_prompt_mix_none"),
      ),
      el(
        "div",
        "kpi-sub",
        hasMix
          ? t(lang, "health.kpi_prompt_mix_sub", { steer: g.steer_pct, correct: g.correct_pct })
          : "-",
      ),
    );
    kpis.append(card);
  }

  sec.append(kpis);

  // Build Story Cards
  const cards = buildStoryCards({ doctor, filter, hCopy, lang });
  if (cards.length === 0) {
    const clean = el("div", "healthy-strip");
    clean.textContent = t(lang, "health.none_flagged");
    sec.append(clean);
  } else {
    const grid = el("div", "story-grid");
    for (const c of cards) {
      grid.append(renderStoryCard(c, lang, actions, state));
    }
    sec.append(grid);
  }

  // Subagent coverage note (matches doctor.rs honesty rules)
  if (doctor.global && doctor.global.sub_tokens > 0) {
    const g = doctor.global;
    const split = g.agent_split || {};
    const topStr = (g.agents || [])
      .slice(0, 3)
      .map((a) => `${a.agent || "(unknown)"} ${formatTokens(a.out_tokens)} (${a.runs})`)
      .join(", ");
    const subBox = el("div", "subagent-strip");
    if ((split.known_runs || 0) === 0 && (split.known_tokens || 0) === 0) {
      subBox.textContent = t(lang, "health.subagent_unavailable", {
        total: formatTokens(split.total_tokens || g.sub_tokens),
        total_runs: split.total_runs || g.sub_agents,
      });
    } else if ((split.missing_tokens || 0) > 0 || (split.missing_runs || 0) > 0) {
      subBox.textContent = t(lang, "health.subagent_partial", {
        known: formatTokens(split.known_tokens || 0),
        total: formatTokens(split.total_tokens || g.sub_tokens),
        known_runs: split.known_runs || 0,
        total_runs: split.total_runs || g.sub_agents,
        top: topStr || "-",
      });
    } else if (topStr) {
      subBox.textContent = t(lang, "health.subagent_top", { top: topStr });
    }
    if (subBox.textContent) {
      sec.append(subBox);
    }
  }

  // Looks healthy strip (matches doctor.rs lines 393-419)
  if (doctor.global) {
    const g = doctor.global;
    const healthyItems = [];
    if (
      g.steer_pct !== null &&
      g.steer_pct !== undefined &&
      g.correct_pct !== null &&
      g.correct_pct !== undefined &&
      g.correct_pct < 10 &&
      g.steer_pct < 25
    ) {
      healthyItems.push(t(lang, "health.healthy_prompts", { steer: g.steer_pct, correct: g.correct_pct }));
    }
    if (Array.isArray(g.friction_global) && g.friction_global.length === 0) {
      healthyItems.push(t(lang, "health.healthy_no_global_friction"));
    }
    if (Array.isArray(g.always_on_heavy) && g.always_on_heavy.length === 0 && g.floor > 0) {
      healthyItems.push(
        t(lang, "health.healthy_lean_global", {
          config: formatTokens(g.config_tokens || 0),
          floor: formatTokens(g.floor),
        }),
      );
    }
    if (healthyItems.length > 0) {
      const box = el("div", "healthy-strip");
      box.append(el("h3", "healthy-title", t(lang, "health.healthy_title")));
      const ul = el("ul", "healthy-list");
      for (const msg of healthyItems) {
        ul.append(el("li", "", msg));
      }
      box.append(ul);
      sec.append(box);
    }
  }

  return sec;
}

function buildStoryCards({ doctor, filter, hCopy, lang }) {
  const cards = [];
  const prefix = filter.harness && filter.harness !== "claude" ? `saniwalens --harness ${filter.harness}` : "saniwalens";

  // Project friction cards
  for (const proj of doctor.projects || []) {
    const totalFriction = (proj.friction || []).reduce((acc, f) => acc + Number(f.count || 0), 0);
    if (totalFriction > 0) {
      const topCats = (proj.friction || []).slice(0, 3);
      const topStr = topCats.map((c) => `${c.count}× ${c.label}`).join(", ");
      const primary = topCats[0];
      const suggestion = primary
        ? localizeFrictionSuggestion(lang, primary.label, hCopy.instructionFile)
        : "";
      let fact = t(lang, "health.card_project_friction_fact", {
        count: totalFriction,
        top: topStr,
      });
      const worstThrash = Array.isArray(proj.thrash) && proj.thrash.length > 0 ? proj.thrash[0] : null;
      if (worstThrash) {
        fact += t(lang, "health.card_project_friction_thrash", {
          file: worstThrash.file,
          edits: worstThrash.edits,
          mins: Math.max(1, Math.floor(Number(worstThrash.span_secs || 0) / 60)),
        });
      }
      const examples = (primary && Array.isArray(primary.examples) ? primary.examples : []).slice(0, 2);
      cards.push({
        weight: totalFriction * 10 + (worstThrash ? 5 : 0),
        severity: totalFriction >= 10 || worstThrash ? "high" : "med",
        badge: `project:${proj.project}`,
        glossary: worstThrash ? "thrash" : null,
        title: t(lang, "health.card_project_friction_title", { project: proj.project }),
        fact,
        why: t(lang, "health.card_project_friction_why", { project: proj.project }),
        next: t(lang, "health.card_project_friction_next", {
          config_ref: hCopy.projectRef,
          suggestion,
        }),
        examples,
        command: `${prefix} failures --scope ${shellQuoteArg(`project:${proj.project}`)}`,
      });
    }

    const pUnused = (proj.unused || []).length;
    const pHeavy = (proj.always_on_heavy || []).length;
    if (pUnused > 0 || pHeavy > 0) {
      const heavyTokens = (proj.always_on_heavy || []).reduce((s, r) => s + Number(r.startup_tokens || 0), 0);
      cards.push({
        weight: pHeavy * 20 + pUnused * 3,
        severity: pHeavy > 0 ? "high" : "med",
        badge: `project:${proj.project}`,
        glossary: pHeavy > 0 ? "always-on-heavy" : "unused",
        title: t(lang, "health.card_prune_title", { layer: proj.project }),
        fact: t(lang, "health.card_prune_fact", {
          unused: pUnused,
          heavy: pHeavy,
          tokens: `${formatTokens(heavyTokens)} tok`,
        }),
        why: t(lang, "health.card_prune_why"),
        next: t(lang, "health.card_prune_next", { layer: hCopy.projectRef }),
        examples: [],
        command: `${prefix} waste --scope ${shellQuoteArg(`project:${proj.project}`)}`,
      });
    }
  }

  // Global cards
  if (doctor.global) {
    const g = doctor.global;
    for (const cat of g.friction_global || []) {
      cards.push({
        weight: Number(cat.count || 0) * 12,
        severity: cat.count >= 8 ? "high" : "med",
        badge: "global",
        glossary: null,
        title: t(lang, "health.card_global_friction_title", { label: cat.label }),
        fact: t(lang, "health.card_global_friction_fact", {
          count: cat.count,
          projects: cat.projects,
        }),
        why: t(lang, "health.card_global_friction_why"),
        next: t(lang, "health.card_global_friction_next", {
          global_ref: hCopy.globalRef,
          suggestion: localizeFrictionSuggestion(lang, cat.label, hCopy.instructionFile),
        }),
        examples: (cat.examples || []).slice(0, 2),
        command: `${prefix} failures --scope global`,
      });
    }

    const gUnused = (g.unused || []).length;
    const gHeavy = (g.always_on_heavy || []).length;
    if (gUnused > 0 || gHeavy > 0) {
      const heavyTokens = (g.always_on_heavy || []).reduce((s, r) => s + Number(r.startup_tokens || 0), 0);
      cards.push({
        weight: gHeavy * 25 + gUnused * 3,
        severity: gHeavy > 0 ? "high" : "med",
        badge: "global",
        glossary: gHeavy > 0 ? "always-on-heavy" : "unused",
        title: t(lang, "health.card_prune_title", { layer: hCopy.globalRef }),
        fact: t(lang, "health.card_prune_fact", {
          unused: gUnused,
          heavy: gHeavy,
          tokens: `${formatTokens(heavyTokens)} tok`,
        }),
        why: t(lang, "health.card_prune_why"),
        next: t(lang, "health.card_prune_next", { layer: hCopy.globalRef }),
        examples: [],
        command: `${prefix} waste --scope global`,
      });
    }

    if (g.cd_pct !== null && g.cd_pct !== undefined && g.cd_pct >= 25) {
      cards.push({
        weight: g.cd_pct,
        severity: "info",
        badge: "global",
        glossary: null,
        title: t(lang, "health.card_cd_title"),
        fact: t(lang, "health.card_cd_fact", { pct: g.cd_pct }),
        why: t(lang, "health.card_cd_why"),
        next: t(lang, "health.card_cd_next", { instruction_file: hCopy.instructionFile }),
        examples: [],
        command: `${prefix} optimize --scope global`,
      });
    }

    if (
      g.steer_pct !== null &&
      g.steer_pct !== undefined &&
      g.correct_pct !== null &&
      g.correct_pct !== undefined &&
      (g.correct_pct >= 10 || g.steer_pct >= 25)
    ) {
      cards.push({
        weight: g.correct_pct * 2 + g.steer_pct,
        severity: "info",
        badge: "global",
        glossary: null,
        title: t(lang, "health.card_prompts_title"),
        fact: t(lang, "health.card_prompts_fact", { steer: g.steer_pct, correct: g.correct_pct }),
        why: t(lang, "health.card_prompts_why"),
        next: t(lang, "health.card_prompts_next", { instruction_file: hCopy.instructionFile }),
        examples: [],
        command: `${prefix} prompts`,
      });
    }
  }

  cards.sort((a, b) => b.weight - a.weight);
  return cards.slice(0, 6);
}

function renderStoryCard(card, lang, actions, state) {
  const elCard = el("article", `story-card severity-${card.severity}`);

  const head = el("div", "story-card-head");
  const titleWrap = el("div", "section-title-row");
  titleWrap.append(el("h3", "story-card-title", card.title));
  if (card.glossary) {
    titleWrap.append(createGlossaryBadge(card.glossary, lang));
  }
  const sevTone = card.severity === "high" ? "danger" : card.severity === "med" ? "warn" : "accent";
  const badgeRow = el("div", "meta-badges");
  badgeRow.append(makePill(card.badge, "neutral"), makePill(t(lang, `health.sev_${card.severity}`), sevTone));
  head.append(titleWrap, badgeRow);

  const beats = el("div", "story-beats");
  beats.append(
    makeBeat(t(lang, "health.beat_fact"), card.fact),
    makeBeat(t(lang, "health.beat_why"), card.why),
    makeBeat(t(lang, "health.beat_next"), card.next),
  );

  elCard.append(head, beats);

  if (card.examples && card.examples.length > 0) {
    const ul = el("ul", "story-examples mono");
    for (const ex of card.examples) {
      ul.append(el("li", "", ex));
    }
    elCard.append(ul);
  }

  elCard.append(makeCliBox(card.command, lang));
  // Slice 4 Task 4: one-click handoff from a health finding to the Optimize
  // tab. Display-only wiring; existing beats/examples/command are untouched.
  if (actions && typeof actions.onOptimizeOpen === "function") {
    const scope = (state && state.filter && state.filter.scope) || "";
    const openBtn = el("button", "btn-secondary opt-open-btn", t(lang, "optimize.open"));
    openBtn.type = "button";
    openBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      actions.onOptimizeOpen({ scope });
    });
    elCard.append(openBtn);
  }
  return elCard;
}

function makeBeat(tag, text) {
  const row = el("div", "story-beat");
  row.append(el("span", "beat-tag", tag), el("span", "", text));
  return row;
}

/* ---- Section 2: Overhead ---- */

function renderOverheadSection({ overhead, state }) {
  const { lang, filter } = state;
  const hCopy = harnessCopyMeta(filter.harness);
  const sec = el("section", "panel-section");

  const header = el("div", "section-header");
  const titleWrap = el("div");
  const titleRow = el("div", "section-title-row");
  titleRow.append(
    el("h2", "section-title", t(lang, "overhead.title")),
    createGlossaryBadge("floor", lang),
    createGlossaryBadge("residual", lang),
  );
  titleWrap.append(
    titleRow,
    el("p", "section-desc", t(lang, "overhead.subtitle", { harness: hCopy.displayName })),
  );
  header.append(titleWrap, makePill(t(lang, "overhead.scope_note"), "neutral"));
  sec.append(header);

  const layout = el("div", "overhead-layout");
  const chartHost = el("div");
  renderOverheadChart(chartHost, overhead, hCopy.displayName, lang);

  const callout = el("aside", "overhead-callout");
  const calloutTitle = el("h3", "", t(lang, "overhead.callout_title"));
  const floorKnown = overhead && overhead.floor !== null && overhead.floor !== undefined;
  const body1 = el(
    "p",
    "",
    t(lang, "overhead.callout_body", {
      readable: hCopy.readable,
      config: formatTokens(overhead ? overhead.config_tokens : 0),
      residual: floorKnown ? formatTokens(overhead.residual ?? 0) : "?",
      harness: hCopy.displayName,
    }),
  );
  const body2 = el("p", "", t(lang, "overhead.callout_delta"));
  callout.append(calloutTitle, body1, body2);

  layout.append(chartHost, callout);
  sec.append(layout);
  return sec;
}

/* ---- Section 3: Config x Usage Map + Explain Side Panel + Explorer ---- */

export function buildUnifiedCatalog({ inventory, waste }) {
  const surfaces = (inventory && Array.isArray(inventory.surfaces)) ? inventory.surfaces : [];
  const wedges = (waste && Array.isArray(waste.wedges)) ? waste.wedges : [];

  const wedgesByKey = new Map();
  for (const w of wedges) {
    const key = surfaceKey(w.kind, w.id, w.scope, w.project);
    if (!wedgesByKey.has(key)) wedgesByKey.set(key, []);
    wedgesByKey.get(key).push(w);
  }

  return surfaces.map((s) => {
    const key = surfaceKey(s.kind, s.id, s.scope, s.project);
    const matchedWedges = wedgesByKey.get(key) || [];
    const primaryWedge = matchedWedges.length > 0 ? matchedWedges[0].wedge : null;
    const isOrphaned = s.status === "orphaned";
    const isCatalogOnly = s.status === "catalog-only";
    const plottable = !isOrphaned && !isCatalogOnly && s.uses !== null && s.uses !== undefined;
    const unweighed = s.startup_tokens === null && s.static_tokens === null;
    const weight = Number(s.startup_tokens ?? s.static_tokens ?? 0);
    const scopeLabel = isOrphaned
      ? "orphaned"
      : s.scope === "project" && s.project
        ? `project:${s.project}`
        : (s.scope || "global");
    return {
      key,
      kind: s.kind,
      id: s.id,
      scope: s.scope,
      project: s.project,
      scopeLabel,
      startup_tokens: s.startup_tokens,
      static_tokens: s.static_tokens,
      uses: s.uses,
      load_mode: s.load_mode,
      status: s.status,
      wedges: matchedWedges,
      primaryWedge,
      plottable,
      unweighed,
      weight,
    };
  });
}

function surfaceKey(kind, id, scope, project) {
  return `${kind}|${id}|${scope || ""}|${project || ""}`;
}

function renderConfigUsageSection({ waste, inventory, state, actions }) {
  const { lang, selectedKey, explorerTab, tableFilter } = state;
  const items = buildUnifiedCatalog({ inventory, waste });

  const sec = el("section", "panel-section");
  const header = el("div", "section-header");
  const titleWrap = el("div");
  const titleRow = el("div", "section-title-row");
  titleRow.append(
    el("h2", "section-title", t(lang, "map.title")),
    createGlossaryBadge("always-on", lang),
    createGlossaryBadge("on-demand", lang),
    createGlossaryBadge("path-conditional", lang),
    createGlossaryBadge("orphaned", lang),
  );
  titleWrap.append(titleRow, el("p", "section-desc", t(lang, "map.subtitle")));
  header.append(titleWrap);
  sec.append(header);

  const workspace = el("div", "map-workspace");
  const mapCol = el("div");
  const chartHost = el("div");
  const nonEventStrip = el("div", "non-event-strip");
  const explainHost = el("aside", "explain-panel");

  let tbodyRef = null;

  // The heaviest flagged item is the most useful first look; any item beats
  // an empty panel when nothing is flagged.
  const topItem = items.find((i) => i.wedges && i.wedges.length > 0) || items[0] || null;
  function explainEmptyAction() {
    if (!topItem) return null;
    return renderEmptyAction("explain_unselected", state, actions, {
      local: { select_top: () => updateSelectionInPlace(topItem.key) },
    });
  }

  const updateSelectionInPlace = (nextKey) => {
    state.selectedKey = nextKey;
    const focusIdx = Array.from(chartHost.querySelectorAll(".map-node")).findIndex(
      (n) => n === document.activeElement,
    );
    renderConfigUsageMap(chartHost, {
      items,
      selectedKey: nextKey,
      lang,
      onSelect: updateSelectionInPlace,
    });
    if (focusIdx >= 0) {
      const nodes = chartHost.querySelectorAll(".map-node");
      if (nodes[focusIdx]) nodes[focusIdx].focus();
    }
    for (const chip of nonEventStrip.querySelectorAll(".chip-btn")) {
      chip.classList.toggle("is-active", chip.dataset.key === nextKey);
    }
    const selectedItem = items.find((i) => i.key === nextKey) || null;
    renderExplainPanel(explainHost, selectedItem, state, explainEmptyAction);
    if (tbodyRef) {
      for (const tr of tbodyRef.querySelectorAll("tr[data-key]")) {
        tr.classList.toggle("is-selected", tr.dataset.key === nextKey);
      }
    }
  };

  renderConfigUsageMap(chartHost, {
    items,
    selectedKey,
    lang,
    onSelect: updateSelectionInPlace,
  });
  mapCol.append(chartHost);

  const nonEvent = items.filter((it) => !it.plottable);
  if (nonEvent.length > 0) {
    nonEventStrip.append(el("span", "", t(lang, "map.non_event_label", { count: nonEvent.length })));
    const visibleChips = nonEvent.slice(0, 12);
    for (const item of visibleChips) {
      const chip = el("button", `chip-btn${item.key === selectedKey ? " is-active" : ""}`, `${item.kind}/${item.id}`);
      chip.type = "button";
      chip.dataset.key = item.key;
      chip.addEventListener("click", () => updateSelectionInPlace(item.key));
      nonEventStrip.append(chip);
    }
    if (nonEvent.length > visibleChips.length) {
      nonEventStrip.append(
        makePill(t(lang, "map.non_event_more", { count: nonEvent.length - visibleChips.length }), "neutral"),
      );
    }
    mapCol.append(nonEventStrip);
  }

  const selectedItem = items.find((i) => i.key === selectedKey) || null;
  renderExplainPanel(explainHost, selectedItem, state, explainEmptyAction);

  workspace.append(mapCol, explainHost);
  sec.append(workspace);

  const explorer = renderExplorerBlock({
    items,
    waste,
    state,
    explorerTab,
    tableFilter,
    lang,
    actions,
    onSelectRow: updateSelectionInPlace,
  });
  tbodyRef = explorer.tbody;
  sec.append(explorer.block);

  return sec;
}

function renderExplainPanel(panel, item, state, emptyAction) {
  const { lang, filter } = state;
  panel.replaceChildren();

  if (!item) {
    panel.append(el("p", "explain-empty", t(lang, "explain.empty")));
    const action = emptyAction && emptyAction();
    if (action) panel.append(action);
    return;
  }

  const head = el("div", "explain-header");
  const titleWrap = el("div");
  titleWrap.append(
    el("h3", "explain-title", `${item.kind} / ${item.id}`),
    el("div", "meta-badges", ""),
  );
  const badgeWrap = titleWrap.lastChild;
  badgeWrap.style.marginTop = "0.35rem";
  badgeWrap.append(makePill(item.scopeLabel, "neutral"));
  if (item.primaryWedge) {
    badgeWrap.append(
      makePill(
        localizeWedge(lang, item.primaryWedge),
        item.primaryWedge === "ALWAYS-ON HEAVY" || item.primaryWedge === "UNUSED" ? "danger" : "warn",
      ),
      createGlossaryBadge(wedgeToGlossaryKey(item.primaryWedge), lang),
    );
  } else if (item.status === "orphaned") {
    badgeWrap.append(makePill(t(lang, "explain.verdict_orphaned"), "warn"), createGlossaryBadge("orphaned", lang));
  } else if (item.status === "catalog-only") {
    badgeWrap.append(makePill(t(lang, "explain.verdict_catalog"), "neutral"));
  } else {
    badgeWrap.append(makePill(t(lang, "explain.verdict_healthy"), "good"));
  }
  head.append(titleWrap);
  panel.append(head);

  // Metrics strip
  const metrics = el("div", "explain-metrics");
  metrics.append(
    makeMetricCell(
      t(lang, "explain.startup"),
      item.startup_tokens === null ? (item.unweighed ? "schema?" : "-") : `${formatTokens(item.startup_tokens)} tok`,
    ),
    makeMetricCell(
      t(lang, "explain.static"),
      item.static_tokens === null ? "-" : `${formatTokens(item.static_tokens)} tok`,
    ),
    makeMetricCell(
      t(lang, "explain.uses"),
      item.uses === null ? "-" : String(item.uses),
    ),
  );
  panel.append(metrics);

  // Load mode line with ? badge
  if (item.load_mode) {
    const modeRow = el("div", "story-beat");
    modeRow.append(
      el("span", "beat-tag", t(lang, "explain.load_mode")),
      el("span", "", localizeLoadMode(lang, item.load_mode)),
      createGlossaryBadge(loadModeGlossaryKey(item.load_mode), lang),
    );
    panel.append(modeRow);
  }

  // What / Why / Next
  const beats = el("div", "story-beats");
  const w = item.wedges[0] || null;
  let factText = `${localizeSurfaceKind(lang, item.kind)} · ${item.scopeLabel}`;
  let whyText = t(lang, "explain.why_healthy", { uses: item.uses ?? 0 });
  let nextText = t(lang, "explain.next_healthy");

  if (w) {
    factText = `${localizeWedge(lang, w.wedge)} — ${w.suggestion}`;
    if (w.wedge === "ALWAYS-ON HEAVY") {
      whyText = t(lang, "explain.why_always_on_heavy", {
        tokens: formatTokens(w.startup_tokens ?? item.weight),
      });
    } else if (w.wedge === "UNUSED") {
      whyText = t(lang, "explain.why_unused", {
        startup: w.startup_tokens !== null ? `${formatTokens(w.startup_tokens)} tok` : "?",
        body: w.on_demand_tokens !== null ? `${formatTokens(w.on_demand_tokens)} tok` : "-",
      });
    } else if (w.wedge === "COSTLY+RARE") {
      whyText = t(lang, "explain.why_costly_rare", {
        body: w.on_demand_tokens !== null ? `${formatTokens(w.on_demand_tokens)} tok` : "?",
        uses: w.uses ?? 0,
      });
    } else if (w.wedge === "NEVER-FIRES") {
      whyText = t(lang, "explain.why_never_fires");
    } else if (w.wedge === "REDUNDANT") {
      whyText = t(lang, "explain.why_redundant");
    }
    nextText = w.suggestion;
  } else if (item.status === "orphaned") {
    whyText = t(lang, "explain.why_orphaned", { uses: item.uses ?? 0 });
    nextText = t(lang, "explain.next_orphaned");
  } else if (item.status === "catalog-only") {
    whyText = t(lang, "explain.why_catalog_only", { kind: localizeSurfaceKind(lang, item.kind) });
    nextText = t(lang, "explain.next_catalog_only");
  }

  beats.append(
    makeBeat(t(lang, "health.beat_fact"), factText),
    makeBeat(t(lang, "health.beat_why"), whyText),
    makeBeat(t(lang, "health.beat_next"), nextText),
  );
  panel.append(beats);

  const prefix = filter.harness && filter.harness !== "claude" ? `saniwalens --harness ${filter.harness}` : "saniwalens";
  const scopeArg = item.scope === "project" && item.project
    ? `--scope ${shellQuoteArg(`project:${item.project}`)}`
    : item.scope === "global"
      ? "--scope global"
      : "";
  const cmd = w ? `${prefix} waste ${scopeArg}`.trim() : `${prefix} inventory ${scopeArg}`.trim();
  panel.append(makeCliBox(cmd, lang));
}

function makeMetricCell(label, val) {
  const box = el("div", "explain-metric");
  box.append(el("div", "explain-metric-label", label), el("div", "explain-metric-val mono", val));
  return box;
}

/* ---- Explorer Table ---- */

function renderExplorerBlock({ items, waste, state, explorerTab, tableFilter, lang, actions, onSelectRow }) {
  const block = el("div", "explorer-block");
  const wedges = (waste && Array.isArray(waste.wedges)) ? waste.wedges : [];

  const toolbar = el("div", "explorer-toolbar");
  const tabs = el("div", "tab-group");
  tabs.setAttribute("role", "tablist");

  const wasteTab = el("button", "tab-btn", t(lang, "explorer.tab_waste", { count: wedges.length }));
  wasteTab.type = "button";
  wasteTab.setAttribute("role", "tab");
  wasteTab.setAttribute("aria-selected", String(explorerTab === "waste"));
  wasteTab.addEventListener("click", () => actions.onTabChange("waste"));

  const invTab = el("button", "tab-btn", t(lang, "explorer.tab_inventory", { count: items.length }));
  invTab.type = "button";
  invTab.setAttribute("role", "tab");
  invTab.setAttribute("aria-selected", String(explorerTab === "inventory"));
  invTab.addEventListener("click", () => actions.onTabChange("inventory"));

  tabs.append(wasteTab, invTab);

  const tableScroll = el("div", "table-scroll");
  const table = el("table", "data-table");
  const thead = el("thead");
  const tbody = el("tbody");

  const clearFilters = () => {
    tableFilter.search = "";
    tableFilter.kind = "";
    tableFilter.status = "";
    actions.onTabChange(explorerTab);
  };
  const emptyAction = () =>
    tableFilter.search || tableFilter.kind || tableFilter.status
      ? renderEmptyAction("explorer_filtered", state, actions, { local: { clear_filters: clearFilters } })
      : null;

  const renderBody = () => {
    renderExplorerRows(tbody, {
      items,
      wedges,
      selectedKey: state.selectedKey,
      explorerTab,
      tableFilter,
      lang,
      onSelectRow,
      emptyAction,
    });
  };

  // Filters (update tbody in place so typing in search never steals focus!)
  const filters = el("div", "filter-row");
  const search = el("input", "control-input");
  search.type = "search";
  search.value = tableFilter.search;
  search.placeholder = t(lang, "explorer.search_placeholder");
  search.setAttribute("aria-label", t(lang, "explorer.search_placeholder"));
  search.addEventListener("input", () => {
    tableFilter.search = search.value;
    renderBody();
  });

  const kindSel = el("select", "control-select");
  kindSel.setAttribute("aria-label", t(lang, "explorer.kind_all"));
  const distinctKinds = Array.from(new Set(items.map((i) => i.kind).concat(wedges.map((w) => w.kind)))).sort();
  if (tableFilter.kind && !distinctKinds.includes(tableFilter.kind)) {
    tableFilter.kind = "";
  }
  kindSel.append(el("option", "", t(lang, "explorer.kind_all")));
  kindSel.lastChild.value = "";
  for (const k of distinctKinds) {
    const opt = el("option", "", `${k} (${localizeSurfaceKind(lang, k)})`);
    opt.value = k;
    if (k === tableFilter.kind) opt.selected = true;
    kindSel.append(opt);
  }
  kindSel.addEventListener("change", () => {
    tableFilter.kind = kindSel.value;
    renderBody();
  });

  filters.append(search, kindSel);

  if (explorerTab === "inventory") {
    const statusSel = el("select", "control-select");
    statusSel.setAttribute("aria-label", t(lang, "explorer.status_all"));
    for (const [val, key] of [
      ["", "explorer.status_all"],
      ["flagged", "explorer.status_flagged"],
      ["unused", "explorer.status_unused"],
      ["active", "explorer.status_active"],
      ["catalog-only", "explorer.status_catalog"],
      ["orphaned", "explorer.status_orphaned"],
    ]) {
      const opt = el("option", "", t(lang, key));
      opt.value = val;
      if (val === tableFilter.status) opt.selected = true;
      statusSel.append(opt);
    }
    statusSel.addEventListener("change", () => {
      tableFilter.status = statusSel.value;
      renderBody();
    });
    filters.append(statusSel);
  }

  toolbar.append(tabs, filters);
  // Slice 4 Task 4: waste/inventory explorer handoff to the Optimize tab.
  if (actions && typeof actions.onOptimizeOpen === "function") {
    const openBtn = el("button", "btn-secondary opt-open-btn", t(lang, "optimize.open"));
    openBtn.type = "button";
    openBtn.addEventListener("click", () => actions.onOptimizeOpen({
      scope: (state && state.filter && state.filter.scope) || "",
    }));
    toolbar.append(openBtn);
  }
  block.append(toolbar);

  const renderHeader = () => {
    const headRow = el("tr");
    const makeSortHeader = (colKey, labelKey, isNum = false) => {
      const th = el("th", isNum ? "num" : "");
      const btn = el("button", "sort-btn", t(lang, labelKey));
      btn.type = "button";
      if (tableFilter.sortBy === colKey) {
        btn.textContent += tableFilter.sortDir === "asc" ? " ▲" : " ▼";
      }
      btn.addEventListener("click", () => {
        if (tableFilter.sortBy === colKey) {
          tableFilter.sortDir = tableFilter.sortDir === "desc" ? "asc" : "desc";
        } else {
          tableFilter.sortBy = colKey;
          tableFilter.sortDir = colKey === "id" ? "asc" : "desc";
        }
        renderHeader();
        renderBody();
      });
      th.append(btn);
      return th;
    };

    headRow.append(
      makeSortHeader("id", "explorer.col_surface"),
      el("th", "", t(lang, "explorer.col_scope")),
      makeSortHeader("startup", "explorer.col_startup", true),
      makeSortHeader("static", "explorer.col_static", true),
      makeSortHeader("uses", "explorer.col_uses", true),
      el("th", "", t(lang, "explorer.col_mode")),
      el("th", "", t(lang, "explorer.col_status")),
    );
    thead.replaceChildren(headRow);
  };

  renderHeader();
  renderBody();
  table.append(thead, tbody);
  tableScroll.append(table);
  block.append(tableScroll);
  return { block, tbody };
}

function renderExplorerRows(
  tbody,
  { items, wedges, selectedKey, explorerTab, tableFilter, lang, onSelectRow, emptyAction },
) {
  tbody.replaceChildren();
  const q = tableFilter.search.trim().toLowerCase();

  let rows;
  if (explorerTab === "waste") {
    rows = wedges
      .map((w) => ({
        key: surfaceKey(w.kind, w.id, w.scope, w.project),
        kind: w.kind,
        id: w.id,
        scopeLabel: w.scope === "project" && w.project ? `project:${w.project}` : w.scope,
        startup: w.startup_tokens,
        staticTok: w.on_demand_tokens ?? w.startup_tokens,
        uses: w.uses,
        modeCol: localizeWedge(lang, w.wedge),
        statusCol: w.suggestion,
        tone: w.wedge === "ALWAYS-ON HEAVY" || w.wedge === "UNUSED" ? "danger" : "warn",
      }))
      .filter((r) => matchesSearchAndKind(r, q, tableFilter.kind));
  } else {
    rows = items
      .filter((it) => {
        if (!matchesSearchAndKind(it, q, tableFilter.kind)) return false;
        if (!tableFilter.status) return true;
        if (tableFilter.status === "flagged") return it.wedges.length > 0;
        if (tableFilter.status === "unused") return it.status === "unused" || it.status === "unused-in-window";
        if (tableFilter.status === "active") return it.status === "";
        return it.status === tableFilter.status;
      })
      .map((it) => ({
        key: it.key,
        kind: it.kind,
        id: it.id,
        scopeLabel: it.scopeLabel,
        startup: it.startup_tokens,
        staticTok: it.static_tokens,
        uses: it.uses,
        modeCol: it.load_mode ? localizeLoadMode(lang, it.load_mode) : "-",
        statusCol: it.primaryWedge
          ? localizeWedge(lang, it.primaryWedge)
          : it.status || t(lang, "explain.verdict_healthy"),
        tone: it.primaryWedge
          ? (it.primaryWedge === "ALWAYS-ON HEAVY" || it.primaryWedge === "UNUSED" ? "danger" : "warn")
          : it.status === "orphaned"
            ? "warn"
            : it.status === "catalog-only"
              ? "neutral"
              : "good",
      }));
  }

  sortRows(rows, tableFilter.sortBy, tableFilter.sortDir);

  if (rows.length === 0) {
    const tr = el("tr");
    const td = el("td", "", t(lang, "explorer.empty"));
    const action = emptyAction && emptyAction();
    if (action) td.append(" ", action);
    td.colSpan = 7;
    tr.append(td);
    tbody.append(tr);
    return;
  }

  for (const r of rows) {
    const tr = el("tr", r.key === selectedKey ? "is-selected" : "");
    tr.dataset.key = r.key;
    tr.tabIndex = 0;
    const tdName = el("td");
    tdName.append(el("strong", "", `${r.kind}/`), el("span", "", r.id));

    const tdScope = el("td", "mono", r.scopeLabel);
    const tdStart = el("td", "num mono", r.startup === null || r.startup === undefined ? "-" : formatTokens(r.startup));
    const tdStat = el("td", "num mono", r.staticTok === null || r.staticTok === undefined ? "-" : formatTokens(r.staticTok));
    const tdUses = el("td", "num mono", r.uses === null || r.uses === undefined ? "-" : String(r.uses));
    const tdMode = el("td", "", r.modeCol);
    const tdStatus = el("td");
    tdStatus.append(makePill(r.statusCol, r.tone));

    tr.append(tdName, tdScope, tdStart, tdStat, tdUses, tdMode, tdStatus);
    tr.addEventListener("click", () => onSelectRow(r.key));
    tr.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter" || ev.key === " ") {
        ev.preventDefault();
        onSelectRow(r.key);
      }
    });
    tbody.append(tr);
  }
}

function matchesSearchAndKind(row, q, kind) {
  if (kind && row.kind !== kind) return false;
  if (!q) return true;
  return (
    row.id.toLowerCase().includes(q) ||
    row.kind.toLowerCase().includes(q) ||
    (row.scopeLabel || "").toLowerCase().includes(q)
  );
}

function sortRows(rows, sortBy, sortDir) {
  if (!sortBy) return;
  const mult = sortDir === "asc" ? 1 : -1;
  rows.sort((a, b) => {
    if (sortBy === "id") {
      return a.id.localeCompare(b.id) * mult;
    }
    const val = (r) => {
      if (sortBy === "startup") return r.startup ?? -1;
      if (sortBy === "static") return r.staticTok ?? -1;
      return r.uses ?? -1;
    };
    return (val(a) - val(b)) * mult;
  });
}
