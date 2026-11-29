/**
 * CSV / JSON exporters and the token-free single-file HTML snapshot builder.
 *
 * Security invariants:
 *  - Snapshot output is assembled from escaped strings only; nothing is parsed
 *    as HTML and no DOM sink is used.
 *  - Every string that enters the snapshot passes through `redact()`, which
 *    removes session tokens / exchange codes (long hex), the token header name,
 *    loopback hosts and any absolute URL, so the saved file can be shared.
 *  - CSV cells that a spreadsheet could execute as a formula are neutralized.
 */

import { formatTokens, localizeWedge, t } from "/assets/i18n.js";

const FORMULA_PREFIX = /^[=+\-@\t\r]/;

/** Neutralize one CSV cell and apply RFC 4180 quoting. Numbers stay numeric. */
function csvCell(value) {
  if (value === null || value === undefined) return "";
  if (typeof value === "number") return Number.isFinite(value) ? String(value) : "";
  if (typeof value === "boolean") return value ? "true" : "false";
  let text = typeof value === "string" ? value : JSON.stringify(value);
  if (FORMULA_PREFIX.test(text)) text = `'${text}`;
  if (/[",\r\n]/.test(text)) text = `"${text.replace(/"/g, '""')}"`;
  return text;
}

/** RFC 4180 CSV (CRLF rows) with formula-injection neutralization. */
export function buildCsv(columns, rows) {
  const lines = [columns.map(csvCell).join(",")];
  for (const row of rows) {
    lines.push(columns.map((_, i) => csvCell(row[i])).join(","));
  }
  return lines.join("\r\n") + "\r\n";
}

/** Rows-as-objects JSON for the SQL result download. */
export function buildJson(columns, rows) {
  const out = rows.map((row) => {
    const obj = {};
    columns.forEach((c, i) => {
      obj[c] = row[i] === undefined ? null : row[i];
    });
    return obj;
  });
  return JSON.stringify(out, null, 2) + "\n";
}

export function snapshotFileName(harness, date = new Date()) {
  const safe = String(harness || "claude").replace(/[^a-z0-9_-]/gi, "-");
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `saniwalens-${safe}-${y}-${m}-${d}.html`;
}

/** Trigger a browser download for in-memory text via a same-document blob. */
export function downloadText(filename, text, mime) {
  const blob = new Blob([text], { type: mime });
  const href = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = href;
  a.download = filename;
  a.rel = "noopener";
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(href), 1000);
}

const REDACTIONS = [
  /https?:\/\/[^\s"'<>]*/gi,
  /#exchange=[0-9a-f]*/gi,
  /x-saniwalens-token/gi,
  /127\.0\.0\.1/g,
  /localhost/gi,
  /\b[0-9a-f]{32,}\b/gi,
];

/** Strip anything that could leak a credential or a loopback endpoint. */
export function redact(value) {
  let s = String(value ?? "");
  for (const re of REDACTIONS) s = s.replace(re, "[redacted]");
  return s;
}

// What a project string looks like on the export path: a concrete path
// (absolute, drive-letter, or ~-rooted) or a Claude slug that folds the home
// directory into dashes. Both carry the local user name, so the snapshot
// owns their share-safe form below; anything else is already shareable.
const SHARE_PATH = /^(?:[A-Za-z]:[\\/]|~[\\/]|\/)/;
const SHARE_HOME_SLUG = /^-(?:Users|home)-[^-]+-?/;
const SHARE_ROOT_SLUG = /^-root-/;

/**
 * The share-safe form of a project name: no user name, no home hierarchy.
 * Concrete paths are unambiguous, so they collapse to their final segment;
 * home-folded slugs only lose their home prefix, because dashes double as
 * in-name characters — splitting the remainder would invent a name that was
 * never the project's.
 */
export function shareableProjectName(raw) {
  const s = String(raw ?? "");
  if (!s) return s;
  const stripped = s.replace(SHARE_HOME_SLUG, "").replace(SHARE_ROOT_SLUG, "");
  if (SHARE_PATH.test(stripped)) {
    const segments = stripped.split(/[\\/]/).filter(Boolean);
    if (segments.length > 0) return segments[segments.length - 1];
  }
  return stripped;
}

function escapeHtml(s) {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

const SNAPSHOT_CSS = `
:root{--bg:#f4f6f4;--card:#fff;--ink:#141f1c;--muted:#50615c;--border:#d5ded9;--accent:#1864ab;--good:#178052;--warn:#b86b00;--residual:#647470}
@media (prefers-color-scheme:dark){:root{--bg:#0e1413;--card:#161f1d;--ink:#e7efec;--muted:#9eb0aa;--border:#2a3834;--accent:#63b3ff;--good:#3dd68c;--warn:#f5a623;--residual:#8ea19b}}
body{margin:0;padding:1.5rem;background:var(--bg);color:var(--ink);font:14px/1.5 system-ui,-apple-system,"Segoe UI","Hiragino Sans","Noto Sans JP",sans-serif}
main{max-width:960px;margin:0 auto}
h1{font-size:1.4rem;margin:0 0 .25rem}h2{font-size:1.05rem;margin:0 0 .5rem}
section{background:var(--card);border:1px solid var(--border);border-radius:10px;padding:1rem;margin:1rem 0}
p.note{color:var(--muted);margin:.25rem 0}
table{width:100%;border-collapse:collapse;font-size:.85rem;margin-top:.5rem}
th,td{text-align:left;padding:.3rem .5rem;border-bottom:1px solid var(--border)}
td.num,th.num{text-align:right;font-variant-numeric:tabular-nums}
.bar{display:flex;height:18px;border-radius:4px;overflow:hidden;background:var(--border)}
.bar span{display:block;background:var(--residual)}
.bar span.beh-instruct{background:var(--accent)}
.bar span.beh-steer{background:var(--good)}
.bar span.beh-correct{background:var(--warn)}
.bar span.beh-question{background:var(--residual)}
`;

function tag(name, inner, attrs = "") {
  return `<${name}${attrs}>${inner}</${name}>`;
}

/**
 * Build the self-contained snapshot. `views` may hold any subset of
 * doctor / overhead / waste / inventory / trend / failures / stuck / usage /
 * models / sessions / prompts; missing or null views are skipped.
 */
export function buildHtmlSnapshot({ meta, views = {}, filter = {}, lang = "en", now = new Date() }) {
  lang = lang === "ja" ? "ja" : "en";
  const esc = (v) => escapeHtml(redact(v));
  const num = (v) => (v === null || v === undefined ? "?" : esc(Number.isInteger(Number(v)) ? String(v) : Number(v).toFixed(1)));
  const th = (label, isNum = false) => tag("th", esc(label), isNum ? ' class="num"' : "");
  const td = (value, isNum = false) => tag("td", isNum ? num(value) : esc(value ?? ""), isNum ? ' class="num"' : "");
  const table = (heads, bodyRows) =>
    bodyRows.length === 0
      ? ""
      : tag(
          "table",
          tag("thead", tag("tr", heads.map((h) => th(h[0], h[1])).join(""))) +
            tag("tbody", bodyRows.map((r) => tag("tr", r.join(""))).join("")),
        );
  const section = (title, ...parts) => {
    const body = parts.filter(Boolean).join("");
    return body ? tag("section", tag("h2", esc(title)) + body) : "";
  };
  const note = (text) => tag("p", esc(text), ' class="note"');
  const v = views || {};
  const out = [];

  // Health + overhead
  const healthParts = [];
  if (meta) {
    healthParts.push(note(t(lang, "snapshot.sessions_line", { sessions: meta.session_count, projects: meta.project_count })));
  }
  if (v.overhead && v.overhead.floor !== null && v.overhead.floor !== undefined) {
    healthParts.push(
      note(
        t(lang, "snapshot.overhead_line", {
          config: formatTokens(v.overhead.config_tokens),
          floor: formatTokens(v.overhead.floor),
          residual: formatTokens(v.overhead.residual ?? 0),
        }),
      ),
    );
  }
  out.push(section(t(lang, "snapshot.health"), ...healthParts));

  // Waste + inventory
  const wedges = (v.waste && Array.isArray(v.waste.wedges) ? v.waste.wedges : []).slice(0, 10);
  const wasteTable = table(
    [[t(lang, "explorer.col_surface")], [t(lang, "explorer.col_scope")], [t(lang, "explorer.col_mode")]],
    wedges.map((w) => [td(`${w.kind}: ${w.id}`), td(w.scope === "project" && w.project ? `project:${shareableProjectName(w.project)}` : w.scope), td(localizeWedge(lang, w.wedge))]),
  );
  const invCount = v.inventory && Array.isArray(v.inventory.surfaces) ? v.inventory.surfaces.length : null;
  out.push(
    section(t(lang, "snapshot.waste"), wasteTable, invCount === null ? "" : note(t(lang, "snapshot.inventory", { count: invCount }))),
  );

  // Trend
  if (v.trend && v.trend.window) {
    const w = v.trend.window;
    const rows = [];
    const add = (label, m) => m && rows.push([td(label), td(m.previous, true), td(m.current, true), td(m.direction === "unavailable" ? t(lang, "trend.dir_na") : t(lang, `trend.dir_${m.direction}`))]);
    add(t(lang, "trend.metric_sessions"), v.trend.sessions);
    add(t(lang, "trend.metric_subagent_runs"), v.trend.subagent_runs);
    add(t(lang, "trend.metric_sub_tokens"), v.trend.sub_tokens);
    for (const k of v.trend.kinds || []) {
      add(`${k.kind} · ${t(lang, "trend.metric_events")}`, k.events);
      add(`${k.kind} · ${t(lang, "trend.metric_out_tokens")}`, k.out_tokens);
    }
    out.push(
      section(
        t(lang, "trend.title"),
        note(t(lang, "trend.previous", { since: w.previous.since, until: w.previous.until })),
        note(t(lang, "trend.current", { since: w.current.since, until: w.current.until })),
        table([[t(lang, "trend.col_name")], [t(lang, "trend.col_prev"), true], [t(lang, "trend.col_curr"), true], [t(lang, "trend.col_delta")]], rows),
      ),
    );
  }

  // Friction + stuck
  const failures = (v.failures && v.failures.failures) || [];
  const episodes = (v.stuck && v.stuck.episodes) || [];
  out.push(
    section(
      t(lang, "friction.title"),
      table(
        [[t(lang, "friction.col_category")], [t(lang, "friction.col_project")], [t(lang, "friction.col_count"), true]],
        failures.map((f) => [td(f.category), td(shareableProjectName(f.project) || t(lang, "friction.project_all")), td(f.count, true)]),
      ),
      table(
        [[t(lang, "friction.col_file")], [t(lang, "friction.col_project")], [t(lang, "friction.col_edits"), true], [t(lang, "friction.col_span"), true]],
        episodes.map((e) => [td(e.file), td(shareableProjectName(e.project)), td(e.edits, true), td(e.span_secs, true)]),
      ),
    ),
  );

  // Usage / models / sessions
  const usage = v.usage;
  let usageTable = "";
  if (usage && usage.mode === "by_time") {
    usageTable = table(
      [[t(lang, "usage.col_bucket")], [t(lang, "usage.col_invocations"), true], [t(lang, "usage.col_tokens"), true]],
      (usage.buckets || []).map((b) => [td(b.bucket), td(b.count, true), td(b.out_tokens, true)]),
    );
  } else if (usage && usage.mode === "skills") {
    usageTable = table(
      [[t(lang, "usage.col_skill")], [t(lang, "usage.col_invocations"), true], [t(lang, "usage.col_tokens"), true]],
      (usage.skills || []).map((s) => [td(s.skill), td(s.invocations, true), td(s.out_tokens, true)]),
    );
  }
  const modelRows = [];
  for (const m of (v.models && v.models.main) || []) modelRows.push([td(m.model === "unknown" ? t(lang, "models.unknown") : m.model), td(t(lang, "models.main")), td(m.out_tokens, true)]);
  for (const m of (v.models && v.models.subagents) || []) modelRows.push([td(m.model === "unknown" ? t(lang, "models.unknown") : m.model), td(t(lang, "models.sub")), td(m.out_tokens, true)]);
  const sessionRows = ((v.sessions && v.sessions.sessions) || []).slice(0, 20).map((s) => [td(shareableProjectName(s.slug || s.project)), td(s.started_at), td(s.out_tokens, true), td(s.friction, true)]);
  out.push(
    section(
      t(lang, "usage.title"),
      usageTable,
      table([[t(lang, "models.col_model")], [t(lang, "models.title")], [t(lang, "usage.col_tokens"), true]], modelRows),
      table([[t(lang, "sessions.col_project")], [t(lang, "sessions.col_started")], [t(lang, "sessions.col_tokens"), true], [t(lang, "sessions.col_friction"), true]], sessionRows),
    ),
  );

  // Prompts
  const p = v.prompts;
  if (p && p.supported !== false && Array.isArray(p.behaviors) && p.behaviors.length > 0) {
    const total = p.behaviors.reduce((a, b) => a + Number(b.count || 0), 0) || 1;
    const behClass = (name) =>
      name === "instruct" || name === "steer" || name === "correct" || name === "question"
        ? `beh-${name}`
        : "beh-question";
    const bar = tag(
      "div",
      p.behaviors
        .map((b) =>
          tag(
            "span",
            "",
            ` class="${behClass(b.behavior)}" style="width:${Math.round((Number(b.count || 0) / total) * 100)}%"`,
          ),
        )
        .join(""),
      ' class="bar" role="img"',
    );
    out.push(
      section(
        t(lang, "prompts.title"),
        bar,
        table(
          [[t(lang, "prompts.mix_title")], [t(lang, "friction.col_count"), true]],
          p.behaviors.map((b) => [td(t(lang, `prompts.behavior_${b.behavior}`)), td(b.count, true)]),
        ),
      ),
    );
  }

  const title = t(lang, "snapshot.title");
  const generated = t(lang, "snapshot.generated", { date: now.toISOString().slice(0, 10) });
  const head = tag("h1", esc(title)) + note(`${generated} · ${filter.harness || (meta && meta.harness) || ""}`) + note(t(lang, "snapshot.note"));
  return (
    "<!doctype html>\n" +
    `<html lang="${lang}"><head><meta charset="utf-8">` +
    `<meta name="viewport" content="width=device-width, initial-scale=1">` +
    `<title>${esc(title)}</title><style>${SNAPSHOT_CSS}</style></head>` +
    `<body><main>${head}${out.join("")}</main></body></html>\n`
  );
}
