/**
 * Slice 2 tab renderers: Trend, Friction & Stuck, Usage/Models/Sessions,
 * Prompts and the read-only SQL Explorer.
 *
 * Security invariant: strictly `createElement` / `textContent`; no HTML string
 * is ever injected. Field names mirror the Rust `Serialize` payloads in
 * `src/web/api.rs` exactly.
 */

import {
  renderFailuresChart,
  renderModelsChart,
  renderPromptsMixChart,
  renderTrendChart,
  renderUsageTimeChart,
  directionLabel,
  reasonText,
  trendRows,
} from "/assets/charts_extra.js";
import { formatTokens, harnessCopyMeta, localizeFrictionSuggestion, t } from "/assets/i18n.js";
import { renderOptimizeTab } from "/assets/optimize.js";
import { createGlossaryBadge } from "/assets/views.js";
import { currentNextStep, renderEmptyAction } from "/assets/workflow.js";

export const SQL_PRESETS = [
  {
    id: "tool_errors",
    titleKey: "sql.preset_tool_errors_title",
    descKey: "sql.preset_tool_errors_desc",
    query:
      "SELECT project, COUNT(*) AS errors\nFROM tool_errors\nGROUP BY project\nORDER BY errors DESC",
  },
  {
    id: "heavy_config",
    titleKey: "sql.preset_heavy_config_title",
    descKey: "sql.preset_heavy_config_desc",
    query:
      "SELECT kind, id, scope, project, startup_tokens\nFROM surfaces\nWHERE startup_tokens IS NOT NULL\nORDER BY startup_tokens DESC",
  },
  {
    id: "costly_sessions",
    titleKey: "sql.preset_costly_sessions_title",
    descKey: "sql.preset_costly_sessions_desc",
    query:
      "SELECT s.id, s.project, SUM(e.out_tokens) AS out_tokens\nFROM sessions s\nJOIN events e ON e.session_id = s.id\nGROUP BY s.id\nORDER BY out_tokens DESC",
  },
  {
    id: "schema",
    titleKey: "sql.preset_schema_title",
    descKey: "sql.preset_schema_desc",
    query:
      "SELECT type, name\nFROM sqlite_master\nWHERE type IN ('table', 'view')\nORDER BY type, name",
  },
];

function el(tag, className = "", text = null) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== null && text !== undefined) node.textContent = String(text);
  return node;
}

function pill(text, tone = "neutral") {
  return el("span", `pill pill-${tone}`, text);
}

function shell(title, desc, glossaryKeys, lang) {
  const sec = el("section", "panel-section");
  const header = el("div", "section-header");
  const wrap = el("div");
  const row = el("div", "section-title-row");
  row.append(el("h2", "section-title", title));
  for (const key of glossaryKeys) row.append(createGlossaryBadge(key, lang));
  wrap.append(row);
  if (desc) wrap.append(el("p", "section-desc", desc));
  header.append(wrap);
  sec.append(header);
  return sec;
}

function subHeading(text) {
  return el("h3", "sub-heading", text);
}

function windowPill(payload, lang) {
  const w = payload && payload.window;
  if (!w || (!w.since && !w.until)) {
    return pill(t(lang, "tab.window_all"), "neutral");
  }
  return pill(
    t(lang, "tab.window_note", { since: w.since || "…", until: w.until || "…" }),
    "neutral",
  );
}

function fmtNum(v) {
  if (v === null || v === undefined || Number.isNaN(Number(v))) return "?";
  const n = Number(v);
  return Number.isInteger(n) ? String(n) : n.toFixed(1);
}

function fmtSpan(secs) {
  const s = Number(secs);
  if (!Number.isFinite(s)) return "?";
  return s >= 60 ? `${Math.floor(s / 60)}m ${Math.round(s % 60)}s` : `${Math.round(s)}s`;
}

/** heads: [{label, num}], rows: arrays of string | number | Node. */
function dataTable(heads, rows) {
  const scroll = el("div", "table-scroll");
  const table = el("table", "data-table");
  const thead = el("thead");
  const hr = el("tr");
  for (const h of heads) {
    const th = el("th", h.num ? "num" : "", h.label);
    th.scope = "col";
    hr.append(th);
  }
  thead.append(hr);
  const tbody = el("tbody");
  for (const r of rows) {
    const tr = el("tr");
    r.forEach((cell, i) => {
      const td = el("td", heads[i] && heads[i].num ? "num" : "");
      if (cell instanceof Node) td.append(cell);
      else td.textContent = cell === null || cell === undefined ? "" : String(cell);
      tr.append(td);
    });
    tbody.append(tr);
  }
  table.append(thead, tbody);
  scroll.append(table);
  return scroll;
}

/** An empty view's copy plus the direct action that fills it (see guide.js). */
function emptyNote(text, kind, state, actions) {
  const box = el("div", "empty-note");
  box.append(el("p", "section-desc", text));
  if (kind && actions) {
    box.append(renderEmptyAction(kind, state, actions, { className: "empty-note-cta" }));
  }
  return box;
}

function chartCard() {
  return el("div", "chart-card");
}

function selectField(id, label, options, current, onChange) {
  const field = el("div", "control-field");
  const lab = el("label", "control-label", label);
  lab.htmlFor = id;
  const sel = el("select", "control-select");
  sel.id = id;
  for (const [value, text] of options) {
    const opt = el("option", "", text);
    opt.value = value;
    if (value === current) opt.selected = true;
    sel.append(opt);
  }
  sel.addEventListener("change", () => onChange(sel.value));
  field.append(lab, sel);
  return field;
}

function toggleGroup(label, options, current, onPick) {
  const group = el("div", "tab-group");
  group.setAttribute("role", "group");
  group.setAttribute("aria-label", label);
  for (const [value, text] of options) {
    const btn = el("button", "tab-btn", text);
    btn.type = "button";
    btn.setAttribute("aria-pressed", String(value === current));
    btn.addEventListener("click", () => onPick(value));
    group.append(btn);
  }
  return group;
}

/* ---- Trend ---- */

export function renderTrendTab(state, actions) {
  const { lang, filter } = state;
  const trend = state.tabData.trend;
  const sec = shell(t(lang, "trend.title"), t(lang, "trend.subtitle"), ["trend-direction"], lang);
  if (filter.windowPreset === "custom" && filter.until && !filter.since) {
    const warn = el("div", "banner banner-warn", t(lang, "trend.until_warn"));
    warn.setAttribute("role", "alert");
    sec.append(warn);
    return sec;
  }
  if (!trend || trend.empty) {
    sec.append(emptyNote(t(lang, "tab.empty"), "tab_empty", state, actions));
    return sec;
  }
  const w = trend.window;
  const pills = el("div", "filter-row");
  pills.append(
    pill(t(lang, "trend.previous", { since: w.previous.since, until: w.previous.until })),
    pill(t(lang, "trend.current", { since: w.current.since, until: w.current.until }), "accent"),
  );
  sec.append(pills);

  const card = chartCard();
  renderTrendChart(card, trend, lang);
  sec.append(card, el("p", "section-desc", t(lang, "trend.note")));

  const dirCell = (m) => {
    const span = el("span", "", directionLabel(lang, m.direction, m.reason));
    const why = reasonText(lang, m.reason);
    if (why) span.title = why;
    return span;
  };
  const metricRows = trendRows(trend, lang).map((r) => [r.label, fmtNum(r.previous), fmtNum(r.current), dirCell(r)]);
  sec.append(
    subHeading(t(lang, "trend.sec_totals")),
    dataTable(
      [{ label: t(lang, "trend.col_name") }, { label: t(lang, "trend.col_prev"), num: true }, { label: t(lang, "trend.col_curr"), num: true }, { label: t(lang, "trend.col_delta") }],
      metricRows,
    ),
  );
  const heads = [
    { label: t(lang, "trend.col_name") },
    { label: t(lang, "trend.col_prev"), num: true },
    { label: t(lang, "trend.col_curr"), num: true },
    { label: t(lang, "trend.col_delta") },
  ];
  if ((trend.skills || []).length > 0) {
    sec.append(
      subHeading(t(lang, "trend.sec_skills")),
      dataTable(heads, trend.skills.map((s) => [s.skill, fmtNum(s.previous), fmtNum(s.current), dirCell(s)])),
    );
  }
  if ((trend.surfaces || []).length > 0) {
    sec.append(
      subHeading(t(lang, "trend.sec_surfaces")),
      dataTable(heads, trend.surfaces.map((s) => [`${s.kind}: ${s.id}`, fmtNum(s.previous), fmtNum(s.current), dirCell(s)])),
    );
  }
  return sec;
}

/* ---- Friction & Stuck ---- */

export function renderFrictionTab(state, actions) {
  const { lang, filter } = state;
  const hCopy = harnessCopyMeta(filter && filter.harness);
  const failures = state.tabData.failures;
  const stuck = state.tabData.stuck;
  const sec = shell(t(lang, "friction.title"), t(lang, "friction.subtitle"), ["thrash"], lang);

  sec.append(subHeading(t(lang, "friction.failures_title")));
  if (!failures || (failures.failures || []).length === 0) {
    sec.append(emptyNote(t(lang, "friction.failures_empty"), "failures", state, actions));
  } else {
    const head = el("div", "filter-row");
    head.append(pill(t(lang, "friction.total", { count: failures.total })), windowPill(failures, lang));
    sec.append(head);
    const card = chartCard();
    renderFailuresChart(card, failures, lang);
    sec.append(card);
    const ul = failures.unknown_labels;
    if (ul && ul.count > 0) {
      sec.append(el("div", "banner banner-warn", t(lang, "friction.unknown_labels", { count: ul.count, labels: (ul.labels || []).join(", ") })));
    }
    sec.append(
      dataTable(
        [{ label: t(lang, "friction.col_category") }, { label: t(lang, "friction.col_project") }, { label: t(lang, "friction.col_count"), num: true }, { label: t(lang, "friction.col_spread"), num: true }, { label: t(lang, "friction.col_suggestion") }],
        failures.failures.map((f) => {
          const localized = localizeFrictionSuggestion(lang, f.category, hCopy.instructionFile);
          return [
            f.category,
            f.project || t(lang, "friction.project_all"),
            fmtNum(f.count),
            f.spread_projects === null || f.spread_projects === undefined ? "" : fmtNum(f.spread_projects),
            localized !== f.category ? localized : (f.suggestion || ""),
          ];
        }),
      ),
    );
  }

  sec.append(subHeading(t(lang, "friction.stuck_title")));
  const episodes = (stuck && stuck.episodes) || [];
  if (episodes.length === 0) {
    sec.append(emptyNote(t(lang, "friction.stuck_empty"), "stuck", state, actions));
  } else {
    sec.append(
      dataTable(
        [{ label: t(lang, "friction.col_file") }, { label: t(lang, "friction.col_project") }, { label: t(lang, "friction.col_session") }, { label: t(lang, "friction.col_edits"), num: true }, { label: t(lang, "friction.col_span"), num: true }],
        episodes.map((e) => {
          const file = el("span", "mono", e.file);
          if (e.path) file.title = e.path;
          return [file, e.project, el("span", "mono", e.session_id), fmtNum(e.edits), fmtSpan(e.span_secs)];
        }),
      ),
    );
  }
  return sec;
}

/* ---- Usage / Models / Sessions ---- */

export function renderUsageTab(state, actions) {
  const { lang } = state;
  const usage = state.tabData.usage;
  const models = state.tabData.models;
  const sessions = state.tabData.sessions;
  const sec = shell(t(lang, "usage.title"), t(lang, "usage.subtitle"), [], lang);

  const controls = el("div", "filter-row");
  controls.append(
    toggleGroup(
      t(lang, "usage.title"),
      [["skills", t(lang, "usage.mode_skills")], ["time", t(lang, "usage.mode_time")]],
      state.usageMode,
      (m) => actions.onUsageModeChange(m),
    ),
  );
  if (state.usageMode === "time") {
    controls.append(
      selectField(
        "usage-by",
        t(lang, "usage.by_label"),
        ["year", "month", "week", "day", "hour"].map((b) => [b, t(lang, `usage.by_${b}`)]),
        state.usageBy,
        (v) => actions.onUsageByChange(v),
      ),
      selectField(
        "usage-metric",
        t(lang, "usage.metric_count"),
        [["count", t(lang, "usage.metric_count")], ["tokens", t(lang, "usage.metric_tokens")]],
        state.usageMetric,
        (v) => actions.onUsageMetricChange(v),
      ),
    );
  }
  if (usage) controls.append(windowPill(usage, lang));
  sec.append(controls);

  if (!usage || usage.empty) {
    sec.append(emptyNote(t(lang, "usage.empty"), "usage", state, actions));
  } else if (usage.mode === "by_time") {
    const card = chartCard();
    renderUsageTimeChart(card, usage, lang, state.usageMetric);
    sec.append(
      card,
      dataTable(
        [{ label: t(lang, "usage.col_bucket") }, { label: t(lang, "usage.col_invocations"), num: true }, { label: t(lang, "usage.col_tokens"), num: true }, { label: t(lang, "usage.col_duration"), num: true }],
        usage.buckets.map((b) => [b.bucket, fmtNum(b.count), formatTokens(b.out_tokens), fmtNum(b.duration_sec)]),
      ),
    );
  } else {
    const tk = usage.tokens;
    if (tk) {
      sec.append(el("p", "section-desc", t(lang, "usage.tokens_summary", { main: formatTokens(tk.main_out), sub: formatTokens(tk.sub_tokens), agents: tk.sub_agents })));
    }
    sec.append(
      subHeading(t(lang, "usage.skills_title")),
      dataTable(
        [{ label: t(lang, "usage.col_skill") }, { label: t(lang, "usage.col_invocations"), num: true }, { label: t(lang, "usage.col_tokens"), num: true }, { label: t(lang, "usage.col_ctx"), num: true }, { label: t(lang, "usage.col_duration"), num: true }],
        (usage.skills || []).map((s) => [s.skill, fmtNum(s.invocations), formatTokens(s.out_tokens), formatTokens(s.ctx_growth), fmtNum(s.duration_sec)]),
      ),
    );
  }

  // Models
  sec.append(subHeading(t(lang, "models.title")));
  if (!models || models.empty) {
    sec.append(emptyNote(t(lang, "models.empty"), "models", state, actions));
  } else {
    const card = chartCard();
    renderModelsChart(card, models, lang);
    sec.append(card);
  }

  // Sessions
  sec.append(subHeading(t(lang, "sessions.title")));
  sec.append(
    selectField(
      "sessions-sort",
      t(lang, "sessions.sort_label"),
      ["tokens", "duration", "friction"].map((s) => [s, t(lang, `sessions.sort_${s}`)]),
      state.sessionSort,
      (v) => actions.onSessionSortChange(v),
    ),
  );
  if (!sessions || (sessions.sessions || []).length === 0) {
    sec.append(emptyNote(t(lang, "sessions.empty"), "sessions", state, actions));
  } else {
    sec.append(
      dataTable(
        [{ label: t(lang, "sessions.col_session") }, { label: t(lang, "sessions.col_project") }, { label: t(lang, "sessions.col_started") }, { label: t(lang, "sessions.col_tokens"), num: true }, { label: t(lang, "sessions.col_duration"), num: true }, { label: t(lang, "sessions.col_friction"), num: true }],
        sessions.sessions.map((s) => [el("span", "mono", s.session), s.slug || s.project, s.started_at, formatTokens(s.out_tokens), fmtNum(s.duration_sec), fmtNum(s.friction)]),
      ),
    );
  }
  return sec;
}

/* ---- Prompts ---- */

export function renderPromptsTab(state, actions) {
  const { lang, filter } = state;
  const prompts = state.tabData.prompts;
  const caps = state.meta && state.meta.capabilities;
  const sec = shell(t(lang, "prompts.title"), t(lang, "prompts.subtitle"), [], lang);
  const harnessName = (state.meta && state.meta.available_harnesses || []).find((h) => h.id === filter.harness);
  const unsupported = (prompts && prompts.supported === false) || (caps && caps.supports_prompts === false);
  if (unsupported) {
    const box = el("div", "banner banner-info");
    box.setAttribute("role", "status");
    box.append(
      el("strong", "", t(lang, "prompts.unsupported_title", { harness: harnessName ? harnessName.display_name : filter.harness })),
      el("span", "", t(lang, "prompts.unsupported_body")),
    );
    sec.append(box);
    return sec;
  }
  if (!prompts || prompts.empty || prompts.total === 0) {
    sec.append(emptyNote(t(lang, "prompts.empty"), "prompts", state, actions));
    return sec;
  }
  const head = el("div", "filter-row");
  head.append(pill(t(lang, "prompts.summary", { total: prompts.total, sessions: prompts.session_count })), windowPill(prompts, lang));
  if (prompts.pruned_prompts > 0) head.append(pill(t(lang, "prompts.pruned", { count: prompts.pruned_prompts }), "warn"));
  sec.append(head, subHeading(t(lang, "prompts.mix_title")));
  const card = chartCard();
  renderPromptsMixChart(card, prompts, lang);
  sec.append(card, subHeading(t(lang, "prompts.candidates_title")));
  const cands = prompts.candidates || [];
  if (cands.length === 0) sec.append(emptyNote(t(lang, "prompts.empty")));
  for (const c of cands) {
    const d = el("details", "candidate-card");
    const sum = el("summary", "", c.template);
    sum.append(" ", pill(t(lang, "prompts.candidate_count", { count: c.count }), "accent"));
    d.append(sum, el("p", "section-desc mono", t(lang, "prompts.candidate_example", { example: c.example })), el("p", "section-desc", t(lang, "prompts.candidate_sources", { count: (c.sources || []).length })));
    sec.append(d);
  }
  return sec;
}

/* ---- SQL Explorer ---- */

function sortedRows(result, sortCol, sortDir) {
  const rows = result.rows.slice();
  if (sortCol === null || sortCol === undefined) return rows;
  const dir = sortDir === "asc" ? 1 : -1;
  return rows.sort((a, b) => {
    const x = a[sortCol];
    const y = b[sortCol];
    if (x === y) return 0;
    if (x === null || x === undefined) return 1;
    if (y === null || y === undefined) return -1;
    if (typeof x === "number" && typeof y === "number") return (x - y) * dir;
    return String(x).localeCompare(String(y)) * dir;
  });
}

export function renderSqlTab(state, actions) {
  const { lang } = state;
  const sql = state.sql;
  const schema = state.tabData.sqlSchema;
  const sec = shell(t(lang, "sql.title"), t(lang, "sql.subtitle"), [], lang);

  const layout = el("div", "sql-layout");

  const side = el("aside", "sql-schema");
  const toggle = el("button", "btn-secondary", t(lang, "sql.schema_toggle"));
  toggle.type = "button";
  toggle.setAttribute("aria-expanded", String(sql.schemaOpen));
  toggle.addEventListener("click", () => actions.onSqlSchemaToggle());
  side.append(toggle);
  if (sql.schemaOpen) {
    side.append(subHeading(t(lang, "sql.schema_title")));
    for (const obj of (schema && schema.objects) || []) {
      const d = el("details", "schema-object");
      d.append(el("summary", "mono", `${obj.type}: ${obj.name}`), el("pre", "mono sql-pre", obj.sql || ""));
      side.append(d);
    }
  }

  const main = el("div", "sql-main");
  main.append(subHeading(t(lang, "sql.presets_title")));
  const presets = el("div", "filter-row");
  for (const p of SQL_PRESETS) {
    const b = el("button", "btn-secondary", t(lang, p.titleKey));
    b.type = "button";
    b.title = t(lang, p.descKey);
    b.addEventListener("click", () => actions.onSqlPreset(p.id));
    presets.append(b);
  }
  main.append(presets);

  const ta = el("textarea", "sql-input mono");
  ta.id = "sql-query";
  ta.rows = 6;
  ta.spellcheck = false;
  ta.value = sql.query;
  ta.placeholder = t(lang, "sql.placeholder");
  ta.setAttribute("aria-label", t(lang, "sql.title"));
  ta.addEventListener("input", () => actions.onSqlQueryInput(ta.value));
  ta.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && (ev.metaKey || ev.ctrlKey)) {
      ev.preventDefault();
      actions.onSqlRun(ta.value);
    }
  });
  main.append(ta);

  const bar = el("div", "filter-row");
  const run = el("button", "btn-primary", sql.running ? t(lang, "sql.running") : t(lang, "sql.run"));
  run.type = "button";
  run.disabled = Boolean(sql.running);
  run.addEventListener("click", () => actions.onSqlRun(ta.value));
  bar.append(
    run,
    selectField("sql-limit", t(lang, "sql.limit"), ["50", "200", "1000"].map((v) => [v, v]), String(sql.limit), (v) => actions.onSqlLimitChange(Number(v))),
    el("span", "section-desc", t(lang, "sql.shortcut")),
  );
  main.append(bar);

  if (sql.error) {
    const err = el("div", "banner banner-danger");
    err.setAttribute("role", "alert");
    err.append(el("strong", "", t(lang, "sql.error_title")), el("span", "mono", sql.error));
    main.append(err);
  }
  const res = sql.result;
  if (res) {
    const meta = el("div", "filter-row");
    meta.append(pill(t(lang, "sql.rows", { count: res.row_count })), pill(t(lang, "sql.elapsed", { ms: res.elapsed_ms })));
    if (res.truncated) meta.append(pill(t(lang, "sql.truncated"), "warn"));
    for (const fmt of ["csv", "json"]) {
      const b = el("button", "btn-secondary", t(lang, `sql.${fmt}`));
      b.type = "button";
      b.addEventListener("click", () => actions.onSqlDownload(fmt));
      meta.append(b);
    }
    main.append(meta);
    if (res.rows.length === 0) {
      main.append(emptyNote(t(lang, "sql.empty_result")));
    } else {
      const scroll = el("div", "table-scroll");
      const table = el("table", "data-table");
      const hr = el("tr");
      res.columns.forEach((c, i) => {
        const th = el("th", "");
        th.scope = "col";
        const b = el("button", "sort-btn", c);
        b.type = "button";
        const active = sql.sortCol === i;
        th.setAttribute("aria-sort", active ? (sql.sortDir === "asc" ? "ascending" : "descending") : "none");
        if (active) b.append(" ", sql.sortDir === "asc" ? "▲" : "▼");
        b.addEventListener("click", () => actions.onSqlSort(i));
        th.append(b);
        hr.append(th);
      });
      const thead = el("thead");
      thead.append(hr);
      const tbody = el("tbody");
      for (const row of sortedRows(res, sql.sortCol, sql.sortDir)) {
        const tr = el("tr");
        for (const cell of row) {
          const td = el("td", typeof cell === "number" ? "num" : "");
          td.textContent = cell === null || cell === undefined ? "NULL" : String(cell);
          tr.append(td);
        }
        tbody.append(tr);
      }
      table.append(thead, tbody);
      scroll.append(table);
      main.append(scroll);
    }
  }

  layout.append(side, main);
  sec.append(layout);
  return sec;
}

export function renderExtraTab(tab, state, actions) {
  switch (tab) {
    case "trend":
      return renderTrendTab(state, actions);
    case "friction":
      return renderFrictionTab(state, actions);
    case "usage":
      return renderUsageTab(state, actions);
    case "prompts":
      return renderPromptsTab(state, actions);
    case "sql":
      return renderSqlTab(state, actions);
    case "optimize":
      return renderOptimizeTab(state, actions, currentNextStep(state));
    default:
      return el("div");
  }
}
