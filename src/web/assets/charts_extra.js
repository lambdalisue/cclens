/**
 * Slice 2 inline SVG charts: trend comparison, friction ranking, usage over
 * time, model split, prompt behavior mix.
 *
 * Security invariant: every node is built with `createElementNS` /
 * `textContent`; no HTML string is ever injected.
 */

import { formatTokens, t } from "/assets/i18n.js";

const SVG_NS = "http://www.w3.org/2000/svg";
/* View width matches a typical rendered chart column so 1 viewBox unit is
   ≈1 CSS pixel on desktop: label font sizes below keep their literal pixel
   size instead of being stretched ~1.7x by a narrower viewBox. */
const VIEW_W = 1080;

function svgEl(tag, attrs = {}, text = null) {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v !== null && v !== undefined) node.setAttribute(k, String(v));
  }
  if (text !== null && text !== undefined) node.textContent = String(text);
  return node;
}

function makeSvg(height, label) {
  const svg = svgEl("svg", {
    viewBox: `0 0 ${VIEW_W} ${height}`,
    class: "chart-svg",
    role: "img",
    "aria-label": label,
  });
  return svg;
}

function tip(node, text) {
  node.append(svgEl("title", {}, text));
  return node;
}

function legend(items) {
  const wrap = document.createElement("div");
  wrap.className = "chart-legend";
  for (const [color, label] of items) {
    const item = document.createElement("span");
    item.className = "legend-item";
    const sw = document.createElement("span");
    sw.className = "legend-swatch";
    sw.style.background = color;
    const txt = document.createElement("span");
    txt.textContent = label;
    item.append(sw, txt);
    wrap.append(item);
  }
  return wrap;
}

function emptyNote(container, text) {
  const p = document.createElement("p");
  p.className = "section-desc";
  p.textContent = text;
  container.append(p);
}

function truncate(text, max) {
  const s = String(text ?? "");
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

function fmtNum(n) {
  if (n === null || n === undefined || Number.isNaN(Number(n))) return "?";
  const v = Number(n);
  return Number.isInteger(v) ? String(v) : v.toFixed(1);
}

export function directionLabel(lang, direction, reason) {
  if (direction === "up") return t(lang, "trend.dir_up");
  if (direction === "down") return t(lang, "trend.dir_down");
  if (direction === "same") return t(lang, "trend.dir_same");
  return reason ? `${t(lang, "trend.dir_na")}` : t(lang, "trend.dir_na");
}

export function reasonText(lang, reason) {
  if (reason === "no_baseline") return t(lang, "trend.reason_no_baseline");
  if (reason === "not_applicable") return t(lang, "trend.reason_not_applicable");
  return "";
}

function directionTone(direction) {
  if (direction === "up") return "var(--warn-soft)";
  if (direction === "down") return "var(--good-soft)";
  return "var(--residual-soft)";
}

/** Flatten the trend payload into comparable rows (totals + per-kind events). */
export function trendRows(trend, lang) {
  const rows = [];
  const push = (label, m) => {
    if (m) {
      rows.push({
        label,
        previous: m.previous,
        current: m.current,
        direction: m.direction,
        reason: m.reason,
      });
    }
  };
  push(t(lang, "trend.metric_sessions"), trend.sessions);
  push(t(lang, "trend.metric_subagent_runs"), trend.subagent_runs);
  push(t(lang, "trend.metric_sub_tokens"), trend.sub_tokens);
  for (const k of trend.kinds || []) {
    push(`${k.kind} · ${t(lang, "trend.metric_events")}`, k.events);
    push(`${k.kind} · ${t(lang, "trend.metric_out_tokens")}`, k.out_tokens);
  }
  return rows;
}

/** Paired previous-vs-current horizontal bars with a direction badge per row. */
export function renderTrendChart(container, trend, lang) {
  container.replaceChildren();
  const rows = trend ? trendRows(trend, lang) : [];
  if (rows.length === 0) {
    emptyNote(container, t(lang, "tab.empty"));
    return;
  }
  const rowH = 46;
  const labelW = 190;
  const badgeW = 84;
  const barX = labelW + 8;
  const barMax = VIEW_W - barX - badgeW - 70;
  const svg = makeSvg(rows.length * rowH + 8, t(lang, "trend.title"));

  rows.forEach((r, i) => {
    const y = 4 + i * rowH;
    const g = svgEl("g");
    g.append(svgEl("text", { x: 0, y: y + 27, fill: "var(--ink)", "font-size": 12.5 }, truncate(r.label, 30)));
    const prev = Number(r.previous) || 0;
    const curr = Number(r.current) || 0;
    const rowMax = Math.max(1, prev, curr);
    const bars = [
      [prev, "var(--residual)", t(lang, "trend.prev"), y + 6],
      [curr, "var(--accent)", t(lang, "trend.curr"), y + 24],
    ];
    for (const [val, color, name, by] of bars) {
      const w = Math.max(val > 0 ? 2 : 0, (val / rowMax) * barMax);
      g.append(
        tip(svgEl("rect", { x: barX, y: by, width: w, height: 14, rx: 3, fill: color }), `${name}: ${fmtNum(val)}`),
        svgEl("text", { x: barX + w + 6, y: by + 11, fill: "var(--ink-muted)", "font-size": 12 }, fmtNum(val)),
      );
    }
    const bx = VIEW_W - badgeW;
    const badge = svgEl("g");
    badge.append(
      svgEl("rect", { x: bx, y: y + 12, width: badgeW, height: 22, rx: 11, fill: directionTone(r.direction) }),
      svgEl(
        "text",
        { x: bx + badgeW / 2, y: y + 27, "text-anchor": "middle", fill: "var(--ink)", "font-size": 12 },
        directionLabel(lang, r.direction, r.reason),
      ),
    );
    const why = reasonText(lang, r.reason);
    if (why) tip(badge, why);
    g.append(badge);
    svg.append(g);
  });

  container.append(
    svg,
    legend([
      ["var(--residual)", t(lang, "trend.prev")],
      ["var(--accent)", t(lang, "trend.curr")],
    ]),
  );
}

/** Ranked horizontal bars of failures by category (+ project). */
export function renderFailuresChart(container, failures, lang) {
  container.replaceChildren();
  const rows = ((failures && failures.failures) || []).slice(0, 12);
  if (rows.length === 0) {
    emptyNote(container, t(lang, "friction.failures_empty"));
    return;
  }
  const rowH = 30;
  const labelW = 230;
  const barX = labelW + 8;
  const barMax = VIEW_W - barX - 120;
  const max = Math.max(1, ...rows.map((r) => Number(r.count) || 0));
  const svg = makeSvg(rows.length * rowH + 8, t(lang, "friction.failures_title"));
  rows.forEach((r, i) => {
    const y = 4 + i * rowH;
    const label = r.project ? `${r.category} · ${r.project}` : `${r.category} · ${t(lang, "friction.project_all")}`;
    const count = Number(r.count) || 0;
    const w = Math.max(2, (count / max) * barMax);
    svg.append(
      svgEl("text", { x: 0, y: y + 17, fill: "var(--ink)", "font-size": 12.5 }, truncate(label, 36)),
      tip(svgEl("rect", { x: barX, y: y + 4, width: w, height: 16, rx: 3, fill: "var(--danger)" }), `${label}: ${count}`),
      svgEl(
        "text",
        { x: barX + w + 6, y: y + 17, fill: "var(--ink-muted)", "font-size": 12 },
        r.spread_projects === null || r.spread_projects === undefined
          ? String(count)
          : `${count} · ${t(lang, "friction.spread", { count: r.spread_projects })}`,
      ),
    );
  });
  container.append(svg);
}

/** Vertical bars per time bucket for invocations or output tokens. */
export function renderUsageTimeChart(container, usage, lang, metric = "count") {
  container.replaceChildren();
  const buckets = (usage && usage.buckets) || [];
  if (buckets.length === 0) {
    emptyNote(container, t(lang, "usage.empty"));
    return;
  }
  const key = metric === "tokens" ? "out_tokens" : "count";
  const H = 220;
  const padL = 44;
  const padB = 38;
  const plotH = H - padB - 12;
  const plotW = VIEW_W - padL - 8;
  const max = Math.max(1, ...buckets.map((b) => Number(b[key]) || 0));
  const slot = plotW / buckets.length;
  const barW = Math.max(2, Math.min(40, slot * 0.7));
  const svg = makeSvg(H, t(lang, "usage.time_chart"));
  svg.append(
    svgEl("line", { x1: padL, y1: 12 + plotH, x2: VIEW_W - 8, y2: 12 + plotH, stroke: "var(--border-strong)" }),
    svgEl("text", { x: padL - 6, y: 20, "text-anchor": "end", fill: "var(--ink-muted)", "font-size": 11 }, metric === "tokens" ? formatTokens(max) : fmtNum(max)),
    svgEl("text", { x: padL - 6, y: 12 + plotH, "text-anchor": "end", fill: "var(--ink-muted)", "font-size": 11 }, "0"),
  );
  const every = Math.max(1, Math.ceil(buckets.length / 10));
  buckets.forEach((b, i) => {
    const v = Number(b[key]) || 0;
    const h = v > 0 ? Math.max(2, (v / max) * plotH) : 0;
    const x = padL + i * slot + (slot - barW) / 2;
    svg.append(
      tip(
        svgEl("rect", { x, y: 12 + plotH - h, width: barW, height: h, rx: 2, fill: "var(--accent)" }),
        `${b.bucket}: ${t(lang, "usage.metric_count")} ${fmtNum(b.count)}, ${t(lang, "usage.metric_tokens")} ${formatTokens(b.out_tokens)}`,
      ),
    );
    if (i % every === 0) {
      svg.append(
        svgEl(
          "text",
          { x: x + barW / 2, y: H - 20, "text-anchor": "middle", fill: "var(--ink-muted)", "font-size": 11 },
          truncate(b.bucket, 13),
        ),
      );
    }
  });
  container.append(svg);
}

/** Stacked main-thread vs subagent output tokens per model. */
export function renderModelsChart(container, models, lang) {
  container.replaceChildren();
  const byModel = new Map();
  const slot = (name) => {
    if (!byModel.has(name)) byModel.set(name, { main: 0, sub: 0 });
    return byModel.get(name);
  };
  for (const m of (models && models.main) || []) slot(m.model).main += Number(m.out_tokens) || 0;
  for (const m of (models && models.subagents) || []) slot(m.model).sub += Number(m.out_tokens) || 0;
  const rows = [...byModel.entries()]
    .map(([name, v]) => ({ name, ...v, total: v.main + v.sub }))
    .sort((a, b) => b.total - a.total);
  if (rows.length === 0) {
    emptyNote(container, t(lang, "models.empty"));
    return;
  }
  const rowH = 32;
  const labelW = 210;
  const barX = labelW + 8;
  const barMax = VIEW_W - barX - 70;
  const max = Math.max(1, ...rows.map((r) => r.total));
  const svg = makeSvg(rows.length * rowH + 8, t(lang, "models.title"));
  rows.forEach((r, i) => {
    const y = 4 + i * rowH;
    const label = r.name === "unknown" ? t(lang, "models.unknown") : r.name;
    const mainW = (r.main / max) * barMax;
    const subW = (r.sub / max) * barMax;
    svg.append(svgEl("text", { x: 0, y: y + 19, fill: "var(--ink)", "font-size": 12.5 }, truncate(label, 32)));
    if (r.main > 0) {
      svg.append(tip(svgEl("rect", { x: barX, y: y + 5, width: Math.max(2, mainW), height: 18, fill: "var(--accent)" }), `${t(lang, "models.main")}: ${formatTokens(r.main)}`));
    }
    if (r.sub > 0) {
      svg.append(tip(svgEl("rect", { x: barX + (r.main > 0 ? Math.max(2, mainW) : 0), y: y + 5, width: Math.max(2, subW), height: 18, fill: "var(--residual)" }), `${t(lang, "models.sub")}: ${formatTokens(r.sub)}`));
    }
    svg.append(
      svgEl("text", { x: barX + Math.max(2, mainW) + Math.max(0, r.sub > 0 ? Math.max(2, subW) : 0) + 6, y: y + 19, fill: "var(--ink-muted)", "font-size": 12 }, formatTokens(r.total)),
    );
  });
  container.append(
    svg,
    legend([
      ["var(--accent)", t(lang, "models.main")],
      ["var(--residual)", t(lang, "models.sub")],
    ]),
  );
}

const BEHAVIOR_COLORS = {
  instruct: "var(--accent)",
  steer: "var(--good)",
  correct: "var(--warn)",
  question: "var(--residual)",
};

/** Single stacked bar of instruct / steer / correct / question shares. */
export function renderPromptsMixChart(container, prompts, lang) {
  container.replaceChildren();
  const behaviors = ((prompts && prompts.behaviors) || []).filter((b) => Number(b.count) > 0);
  const total = behaviors.reduce((acc, b) => acc + Number(b.count), 0);
  if (total === 0) {
    emptyNote(container, t(lang, "prompts.empty"));
    return;
  }
  const svg = makeSvg(56, t(lang, "prompts.mix_title"));
  let x = 0;
  const items = [];
  for (const b of behaviors) {
    const w = (Number(b.count) / total) * VIEW_W;
    const pct = b.share_pct !== undefined && b.share_pct !== null ? Number(b.share_pct) : (Number(b.count) / total) * 100;
    const color = BEHAVIOR_COLORS[b.behavior] || "var(--residual)";
    const label = t(lang, `prompts.behavior_${b.behavior}`);
    svg.append(tip(svgEl("rect", { x, y: 8, width: w, height: 36, fill: color }), `${label}: ${b.count} (${pct.toFixed(0)}%)`));
    items.push([color, `${label} ${pct.toFixed(0)}% (${b.count})`]);
    x += w;
  }
  container.append(svg, legend(items));
}
