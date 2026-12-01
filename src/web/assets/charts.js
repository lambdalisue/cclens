/**
 * Pure Inline SVG visualizations for saniwalens web.
 *
 * Security invariant: constructs every SVG node strictly with
 * `document.createElementNS(SVG_NS, ...)` and `.textContent` — zero string HTML
 * interpolation.
 */

import { formatTokens, t } from "/assets/i18n.js";

const SVG_NS = "http://www.w3.org/2000/svg";
const HEAVY_TOKENS = 800;

function svgEl(tag, attrs = {}, text = null) {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v !== null && v !== undefined) {
      el.setAttribute(k, String(v));
    }
  }
  if (text !== null && text !== undefined) {
    el.textContent = String(text);
  }
  return el;
}

function clamp(val, min, max) {
  return Math.max(min, Math.min(max, val));
}

/**
 * Render the session-start context overhead stacked bar + per-project floors.
 */
export function renderOverheadChart(container, overhead, harnessDisplay, lang) {
  container.replaceChildren();

  if (!overhead || overhead.floor === null || overhead.floor === undefined) {
    const empty = document.createElement("div");
    empty.className = "empty-state";
    const title = document.createElement("h3");
    title.className = "empty-state-title";
    title.textContent = t(lang, "overhead.floor_missing_title");
    const body = document.createElement("p");
    body.className = "empty-state-body";
    body.textContent = t(lang, "overhead.floor_missing_body", {
      sessions: overhead ? overhead.session_count : 0,
    });
    empty.append(title, body);
    container.append(empty);
    return;
  }

  const floor = Math.max(0, Number(overhead.floor));
  const rawConfig = Math.max(0, Number(overhead.config_tokens || 0));
  const residual = Math.max(0, Number(overhead.residual ?? 0));
  const configShown = floor > 0 ? Math.min(rawConfig, floor) : 0;
  const totalShown = configShown + residual;
  const denom = totalShown > 0 ? totalShown : 1;
  const configFrac = configShown / denom;
  const residualFrac = residual / denom;
  const configPct = Math.round(configFrac * 100);
  const residualPct = 100 - configPct;

  const wrap = document.createElement("div");
  wrap.className = "svg-chart-wrap";

  const rows = Array.isArray(overhead.per_project) ? overhead.per_project : [];
  const sortedRows = [...rows].sort((a, b) => b.floor - a.floor);
  const maxProjFloor = sortedRows.reduce((m, r) => Math.max(m, Number(r.floor || 0)), floor || 1);

  const width = 740;
  const barX = 16;
  const barW = width - 32;
  const barY = 34;
  const barH = 34;
  const projStartY = 120;
  const projRowH = 28;
  const height = sortedRows.length > 0 ? projStartY + sortedRows.length * projRowH + 18 : 108;

  const svg = svgEl("svg", {
    class: "chart-svg",
    viewBox: `0 0 ${width} ${height}`,
    role: "img",
    "aria-label": t(lang, "overhead.title"),
  });

  svg.append(
    svgEl(
      "text",
      {
        x: barX,
        y: 22,
        fill: "currentColor",
        "font-size": "13",
        "font-weight": "700",
      },
      `${formatTokens(floor)} tok (${harnessDisplay})`,
    ),
  );

  // Background track
  svg.append(
    svgEl("rect", {
      x: barX,
      y: barY,
      width: barW,
      height: barH,
      rx: 6,
      fill: "var(--bg-muted)",
      stroke: "var(--border)",
    }),
  );

  const cfgW = Math.max(configShown > 0 ? 4 : 0, Math.round(barW * configFrac));
  const resW = Math.max(0, barW - cfgW);

  if (cfgW > 0) {
    svg.append(
      svgEl("rect", {
        x: barX,
        y: barY,
        width: cfgW,
        height: barH,
        rx: residual === 0 ? 6 : 0,
        fill: "var(--accent)",
      }),
    );
    if (cfgW >= 82) {
      svg.append(
        svgEl(
          "text",
          {
            x: barX + cfgW / 2,
            y: barY + 21,
            fill: "var(--on-accent)",
            "text-anchor": "middle",
            "font-size": "12.5",
            "font-weight": "700",
          },
          `${formatTokens(configShown)} (${configPct}%)`,
        ),
      );
    }
  }

  if (resW > 0 && residual > 0) {
    svg.append(
      svgEl("rect", {
        x: barX + cfgW,
        y: barY,
        width: resW,
        height: barH,
        rx: configShown === 0 ? 6 : 0,
        fill: "var(--residual)",
      }),
    );
    if (resW >= 95) {
      svg.append(
        svgEl(
          "text",
          {
            x: barX + cfgW + resW / 2,
            y: barY + 21,
            fill: "var(--on-residual)",
            "text-anchor": "middle",
            "font-size": "12.5",
            "font-weight": "700",
          },
          `${formatTokens(residual)} (${residualPct}%)`,
        ),
      );
    }
  }

  if (sortedRows.length > 0) {
    svg.append(
      svgEl(
        "text",
        {
          x: barX,
          y: projStartY - 12,
          fill: "var(--ink-muted)",
          "font-size": "12.5",
          "font-weight": "700",
        },
        t(lang, "overhead.per_project_title"),
      ),
    );

    const labelW = 190;
    const trackX = barX + labelW + 10;
    const trackW = width - trackX - 110;

    sortedRows.forEach((row, idx) => {
      const y = projStartY + idx * projRowH;
      const projFloor = Math.max(0, Number(row.floor || 0));
      const frac = maxProjFloor > 0 ? clamp(projFloor / maxProjFloor, 0, 1) : 0;
      const fillW = Math.max(projFloor > 0 ? 4 : 0, Math.round(trackW * frac));
      const minFloor = sortedRows[sortedRows.length - 1].floor;
      const isElevated = sortedRows.length > 1 && projFloor > minFloor * 1.15;

      const labelText =
        row.project.length > 24 ? `${row.project.slice(0, 22)}...` : row.project;
      svg.append(
        svgEl(
          "text",
          {
            x: barX,
            y: y + 15,
            fill: "var(--ink)",
            "font-size": "12.5",
          },
          labelText,
        ),
      );

      svg.append(
        svgEl("rect", {
          x: trackX,
          y: y + 3,
          width: trackW,
          height: 14,
          rx: 4,
          fill: "var(--bg-muted)",
        }),
      );

      if (fillW > 0) {
        svg.append(
          svgEl("rect", {
            x: trackX,
            y: y + 3,
            width: fillW,
            height: 14,
            rx: 4,
            fill: isElevated ? "var(--warn)" : "var(--good)",
          }),
        );
      }

      svg.append(
        svgEl(
          "text",
          {
            x: trackX + trackW + 10,
            y: y + 14,
            fill: "var(--ink-muted)",
            "font-size": "12",
            "font-family": "var(--font-mono)",
          },
          `${formatTokens(projFloor)} (${t(lang, "overhead.project_sessions", { sessions: row.sessions })})`,
        ),
      );
    });
  }

  wrap.append(svg);

  const legend = document.createElement("div");
  legend.className = "chart-legend";
  legend.append(
    buildLegendItem("var(--accent)", t(lang, "overhead.legend_config", { tokens: formatTokens(rawConfig) })),
    buildLegendItem("var(--residual)", t(lang, "overhead.legend_residual", { tokens: formatTokens(residual) })),
  );
  if (rawConfig > floor && floor > 0) {
    const clamped = document.createElement("span");
    clamped.className = "pill pill-neutral";
    clamped.textContent = t(lang, "overhead.clamped_note", {
      config: formatTokens(rawConfig),
      floor: formatTokens(floor),
    });
    legend.append(clamped);
  }
  wrap.append(legend);
  container.append(wrap);
}

function buildLegendItem(colorVar, label) {
  const item = document.createElement("span");
  item.className = "legend-item";
  const swatch = document.createElement("span");
  swatch.className = "legend-swatch";
  swatch.style.background = colorVar;
  const txt = document.createElement("span");
  txt.textContent = label;
  item.append(swatch, txt);
  return item;
}

/**
 * Render the 2x2 Config x Usage scatter map (measurable catalog surfaces).
 */
export function renderConfigUsageMap(container, { items, selectedKey, lang, onSelect }) {
  container.replaceChildren();

  const plottable = items.filter((item) => item.plottable);
  if (plottable.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty-state";
    const p = document.createElement("p");
    p.className = "empty-state-body";
    p.textContent = t(lang, "map.no_plottable");
    empty.append(p);
    container.append(empty);
    return;
  }

  const wrap = document.createElement("div");
  wrap.className = "svg-chart-wrap";

  const width = 700;
  const height = 390;
  const padL = 68;
  const padR = 26;
  const padT = 26;
  const padB = 52;
  const plotW = width - padL - padR;
  const plotH = height - padT - padB;

  const maxUses = Math.max(10, ...plottable.map((d) => Number(d.uses || 0)));
  const maxWeight = Math.max(HEAVY_TOKENS * 1.35, ...plottable.map((d) => d.weight));

  // Piecewise log1p X-axis: 0 sits cleanly at the left edge, 1..2 stays visible,
  // and high counts don't crush low-use points.
  const zeroLaneOffset = 22;
  const xMaxLog = Math.log1p(maxUses);
  const mapX = (uses) => {
    const u = Math.max(0, Number(uses || 0));
    if (u === 0) return padL + zeroLaneOffset;
    const usableW = plotW - zeroLaneOffset;
    return padL + zeroLaneOffset + (Math.log1p(u) / xMaxLog) * usableW;
  };

  // Sqrt Y-axis so 0..800 tok and 800..4000+ tok remain clearly separated.
  const yMaxSqrt = Math.sqrt(maxWeight);
  const mapY = (weight) => {
    const w = Math.max(0, Number(weight || 0));
    const frac = yMaxSqrt > 0 ? Math.sqrt(w) / yMaxSqrt : 0;
    return padT + plotH - frac * plotH;
  };

  const heavyY = mapY(HEAVY_TOKENS);
  const activeBoundaryX = mapX(2.5);

  const svg = svgEl("svg", {
    class: "chart-svg",
    viewBox: `0 0 ${width} ${height}`,
    role: "region",
    "aria-label": t(lang, "map.title"),
  });

  // 2x2 Quadrant background zones
  // Top-left: Prune / Trim Zone (high cost, 0..2 uses)
  svg.append(
    svgEl("rect", {
      x: padL,
      y: padT,
      width: Math.max(0, activeBoundaryX - padL),
      height: Math.max(0, heavyY - padT),
      fill: "var(--bg-zone-prune)",
    }),
  );
  // Bottom-left: Declutter Zone (low startup cost, 0..2 uses)
  svg.append(
    svgEl("rect", {
      x: padL,
      y: heavyY,
      width: Math.max(0, activeBoundaryX - padL),
      height: Math.max(0, padT + plotH - heavyY),
      fill: "var(--bg-zone-declutter)",
    }),
  );
  // Right: Healthy Core Zone (3+ uses)
  svg.append(
    svgEl("rect", {
      x: activeBoundaryX,
      y: padT,
      width: Math.max(0, padL + plotW - activeBoundaryX),
      height: plotH,
      fill: "var(--bg-zone-healthy)",
    }),
  );

  // Zone Labels
  svg.append(
    svgEl(
      "text",
      {
        x: padL + 10,
        y: padT + 18,
        fill: "var(--danger)",
        "font-size": "12",
        "font-weight": "700",
      },
      t(lang, "map.zone_prune"),
    ),
  );
  svg.append(
    svgEl(
      "text",
      {
        x: padL + 10,
        y: heavyY + 18,
        fill: "var(--warn)",
        "font-size": "12",
        "font-weight": "700",
      },
      t(lang, "map.zone_declutter"),
    ),
  );
  svg.append(
    svgEl(
      "text",
      {
        x: padL + plotW - 10,
        y: padT + 18,
        "text-anchor": "end",
        fill: "var(--good)",
        "font-size": "12",
        "font-weight": "700",
      },
      t(lang, "map.zone_healthy"),
    ),
  );

  // Y gridlines & ticks
  const yTicks = [0, 100, 400, HEAVY_TOKENS];
  if (maxWeight > 1500) yTicks.push(Math.round(maxWeight * 0.75));
  yTicks.push(Math.round(maxWeight));
  const seenY = new Set();
  for (const val of yTicks) {
    if (val > maxWeight || seenY.has(val)) continue;
    seenY.add(val);
    const y = mapY(val);
    const isHeavy = val === HEAVY_TOKENS;
    svg.append(
      svgEl("line", {
        x1: padL,
        y1: y,
        x2: padL + plotW,
        y2: y,
        stroke: isHeavy ? "var(--danger)" : "var(--border)",
        "stroke-dasharray": isHeavy ? "5 4" : "2 3",
        "stroke-width": isHeavy ? "1.3" : "1",
      }),
    );
    svg.append(
      svgEl(
        "text",
        {
          x: padL - 8,
          y: y + 4,
          "text-anchor": "end",
          fill: isHeavy ? "var(--danger)" : "var(--ink-subtle)",
          "font-size": "12",
          "font-family": "var(--font-mono)",
        },
        formatTokens(val),
      ),
    );
  }

  svg.append(
    svgEl(
      "text",
      {
        x: padL + plotW - 6,
        y: heavyY - 5,
        "text-anchor": "end",
        fill: "var(--danger)",
        "font-size": "11",
        "font-weight": "600",
      },
      t(lang, "map.heavy_line"),
    ),
  );

  // X ticks
  const xTickCandidates = [0, 1, 2, 5, 10, 25, 50, 100, 250, 500, 1000];
  const xTicks = xTickCandidates.filter((v) => v <= maxUses);
  if (!xTicks.includes(maxUses) && maxUses > 0) {
    xTicks.push(maxUses);
  }
  let lastTickX = -999;
  for (const val of xTicks) {
    const x = mapX(val);
    if (x - lastTickX < 28) continue;
    lastTickX = x;
    svg.append(
      svgEl("line", {
        x1: x,
        y1: padT,
        x2: x,
        y2: padT + plotH,
        stroke: "var(--border)",
        "stroke-dasharray": "2 3",
      }),
    );
    svg.append(
      svgEl(
        "text",
        {
          x,
          y: padT + plotH + 17,
          "text-anchor": "middle",
          fill: "var(--ink-subtle)",
          "font-size": "12",
          "font-family": "var(--font-mono)",
        },
        String(val),
      ),
    );
  }

  // Axes borders & labels
  svg.append(
    svgEl("rect", {
      x: padL,
      y: padT,
      width: plotW,
      height: plotH,
      fill: "none",
      stroke: "var(--border-strong)",
    }),
  );
  svg.append(
    svgEl(
      "text",
      {
        x: padL + plotW / 2,
        y: height - 8,
        "text-anchor": "middle",
        fill: "var(--ink-muted)",
        "font-size": "12.5",
        "font-weight": "600",
      },
      t(lang, "map.axis_x"),
    ),
  );
  svg.append(
    svgEl(
      "text",
      {
        x: 16,
        y: padT + plotH / 2,
        transform: `rotate(-90 16 ${padT + plotH / 2})`,
        "text-anchor": "middle",
        fill: "var(--ink-muted)",
        "font-size": "12.5",
        "font-weight": "600",
      },
      t(lang, "map.axis_y"),
    ),
  );

  // Tooltip element inside wrap
  const tooltip = document.createElement("div");
  tooltip.className = "map-tooltip";
  tooltip.hidden = true;

  // Deterministic spiral offset for overlapping items at same (uses, weight)
  const bucketCounts = new Map();
  for (const item of plottable) {
    const baseX = mapX(item.uses);
    const baseY = mapY(item.weight);
    const bucketKey = `${Math.round(baseX)}:${Math.round(baseY)}`;
    const idx = bucketCounts.get(bucketKey) || 0;
    bucketCounts.set(bucketKey, idx + 1);

    const angle = idx * 2.39996; // golden angle
    const radius = idx === 0 ? 0 : Math.min(18, 5 + idx * 2.5);
    const cx = clamp(baseX + Math.cos(angle) * radius, padL + 8, padL + plotW - 8);
    const cy = clamp(baseY + Math.sin(angle) * radius, padT + 8, padT + plotH - 8);

    const isSelected = item.key === selectedKey;
    const style = pointStyle(item);
    const g = svgEl("g", {
      class: "map-node",
      tabindex: "0",
      role: "button",
      "aria-label": `${item.kind}/${item.id}: ${formatTokens(item.weight)} tok, ${item.uses} uses`,
    });

    if (isSelected) {
      g.append(
        svgEl("circle", {
          cx,
          cy,
          r: style.r + 5,
          fill: "none",
          stroke: "var(--accent)",
          "stroke-width": "2.2",
        }),
      );
    }

    g.append(
      svgEl("circle", {
        cx,
        cy,
        r: style.r,
        fill: style.fill,
        "fill-opacity": style.unweighed ? "0.28" : "0.86",
        stroke: isSelected ? "var(--ink)" : style.stroke,
        "stroke-width": isSelected ? "2" : "1.4",
        "stroke-dasharray": style.unweighed ? "3 2" : null,
      }),
    );

    const showTip = () => {
      tooltip.replaceChildren();
      const head = document.createElement("strong");
      head.textContent = `${item.kind}/${item.id}`;
      const br1 = document.createElement("br");
      const line1 = document.createElement("span");
      line1.textContent = `${item.scopeLabel} · ${item.uses ?? "-"} uses · ${
        item.unweighed ? "schema?" : `${formatTokens(item.weight)} tok`
      }`;
      tooltip.append(head, br1, line1);
      if (item.primaryWedge) {
        const br2 = document.createElement("br");
        const tag = document.createElement("span");
        tag.style.color = "var(--danger)";
        tag.textContent = item.primaryWedge;
        tooltip.append(br2, tag);
      }
      tooltip.hidden = false;
      const leftPct = clamp((cx / width) * 100, 4, 65);
      const topPct = clamp((cy / height) * 100 - 14, 2, 74);
      tooltip.style.left = `${leftPct}%`;
      tooltip.style.top = `${topPct}%`;
    };
    const hideTip = () => {
      tooltip.hidden = true;
    };

    g.addEventListener("mouseenter", showTip);
    g.addEventListener("focus", showTip);
    g.addEventListener("mouseleave", hideTip);
    g.addEventListener("blur", hideTip);
    g.addEventListener("click", () => onSelect(item.key));
    g.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter" || ev.key === " ") {
        ev.preventDefault();
        onSelect(item.key);
      }
    });

    svg.append(g);
  }

  wrap.append(svg, tooltip);

  const legend = document.createElement("div");
  legend.className = "chart-legend";
  legend.append(
    buildLegendItem("var(--danger)", t(lang, "map.legend_critical")),
    buildLegendItem("var(--warn)", t(lang, "map.legend_caution")),
    buildLegendItem("var(--good)", t(lang, "map.legend_healthy")),
    buildLegendItem("var(--residual)", t(lang, "map.legend_unweighed")),
  );
  wrap.append(legend);
  container.append(wrap);
}

function pointStyle(item) {
  const unweighed = item.unweighed;
  const wedge = item.primaryWedge;
  let fill = "var(--good)";
  let stroke = "#ffffff";
  let r = 6;
  if (wedge === "ALWAYS-ON HEAVY" || wedge === "UNUSED") {
    fill = "var(--danger)";
    r = wedge === "ALWAYS-ON HEAVY" ? 8 : 6.5;
  } else if (wedge === "COSTLY+RARE" || wedge === "REDUNDANT" || wedge === "NEVER-FIRES") {
    fill = "var(--warn)";
    r = 7;
  } else if (unweighed) {
    fill = "var(--residual)";
    stroke = "var(--residual)";
    r = 6.5;
  }
  return { fill, stroke, r, unweighed };
}
