  function renderComparisonBridge(spec) {
    const bars = spec.waterfall_bars || [];
    if (!bars.length) return "";
    const W = 680, rowH = 30, H = Math.max(185, bars.length * rowH + 38);
    const padL = 152, padR = 168, trackW = W - padL - padR;
    const lo = Math.min(0, spec.value_domain[0] || -0.05);
    const hi = Math.max(0.005, spec.value_domain[1] || 0.05);
    const span = Math.max(1e-6, hi - lo);
    const toX = (v) => padL + ((v - lo) / span) * trackW;
    const zeroX = toX(0);

    let svg = '<svg class="chart-svg" id="nami-svg" viewBox="0 0 ' + W + ' ' + H + '" role="img" aria-label="' + esc(spec.title) + '">';
    svg += '<line x1="' + zeroX.toFixed(1) + '" y1="16" x2="' + zeroX.toFixed(1) + '" y2="' + (H - 10) + '" stroke="var(--line-strong)" stroke-dasharray="3 3" />';
    svg += '<text x="' + zeroX.toFixed(1) + '" y="11" text-anchor="middle" fill="var(--muted)" font-size="10">0%</text>';
    bars.forEach((b, idx) => {
      const y = 20 + idx * rowH;
      const x1 = toX(Math.min(b.start_pct, b.end_pct));
      const x2 = toX(Math.max(b.start_pct, b.end_pct));
      const w = Math.max(4, x2 - x1);
      if (!b.is_total && idx > 0) {
        const cx = toX(b.start_pct);
        svg += '<line x1="' + cx.toFixed(1) + '" y1="' + (y - 10) + '" x2="' + cx.toFixed(1) + '" y2="' + (y + 2) + '" stroke="var(--line)" stroke-dasharray="2 2" />';
      }
      const fill = b.is_total ? "var(--accent)" : b.is_residual ? "var(--warn)" : b.delta_pct > 1e-9 ? "var(--gain)" : b.delta_pct < -1e-9 ? "var(--loss)" : "var(--muted)";
      const ppTxt = b.is_total
        ? ((b.delta_pct >= 0 ? "+" : "") + (b.delta_pct * 100).toFixed(2) + "%")
        : ((b.delta_pct >= 0 ? "+" : "") + (b.delta_pct * 100).toFixed(2) + " pp");
      const valTxt = b.delta_reporting != null ? fmtExact(b.delta_reporting, spec.reporting_currency) + " (" + ppTxt + ")" : ppTxt;
      const shortLbl = b.label.length > 19 ? (b.label.slice(0, 18) + "…") : b.label;
      const lbl = shortLbl + (b.contrarian ? " ↕" : "");
      const sum = (!b.is_total && b.baseline_reporting != null && b.target_reporting != null)
        ? (b.label + ": A " + fmtExact(b.baseline_reporting, spec.reporting_currency) + " → B " + fmtExact(b.target_reporting, spec.reporting_currency) + " (Δ " + valTxt + ")" + (b.contrarian ? " [contrarian offset]" : ""))
        : (b.label + ": " + valTxt);
      if (b.is_total) {
        svg += '<g>';
      } else {
        svg += '<g class="mark" tabindex="0" role="button" aria-selected="false" data-kind="comparison_delta_bar" data-id="' + esc(b.id) + '" data-label="' + esc(b.label) + '" data-contrarian="' + (b.contrarian ? "1" : "0") + '" data-summary="' + esc(sum) + '">';
        svg += '<rect x="0" y="' + (y - 3) + '" width="' + W + '" height="' + (rowH - 2) + '" rx="4" fill="transparent" />';
      }
      svg += '<text x="' + (padL - 8) + '" y="' + (y + 14) + '" text-anchor="end" fill="' + (b.contrarian ? "var(--loss)" : "var(--ink)") + '" font-size="11" font-weight="' + ((b.is_total || b.contrarian) ? "700" : "400") + '">' + esc(lbl) + '</text>';
      svg += '<rect x="' + x1.toFixed(1) + '" y="' + y + '" width="' + w.toFixed(1) + '" height="19" rx="3" fill="' + fill + '"' + (b.contrarian ? ' stroke="var(--ink)" stroke-dasharray="3 2"' : '') + ' />';
      svg += '<text x="' + (W - padR + 8) + '" y="' + (y + 14) + '" text-anchor="start" fill="var(--muted)" font-size="10.8" font-family="var(--mono)">' + esc(valTxt) + '</text>';
      svg += '</g>';
    });
    svg += "</svg>";
    return svg;
  }

  function renderWaterfall(spec) {
    const bars = spec.waterfall_bars || [];
    if (!bars.length) return "";
    const W = 680, rowH = 26, H = Math.max(180, bars.length * rowH + 34);
    const padL = 148, padR = 142, trackW = W - padL - padR;
    const lo = Math.min(0, spec.value_domain[0] || -0.05);
    const hi = Math.max(0.005, spec.value_domain[1] || 0.05);
    const span = Math.max(1e-6, hi - lo);
    const toX = (v) => padL + ((v - lo) / span) * trackW;
    const zeroX = toX(0);

    let svg = '<svg class="chart-svg" id="nami-svg" viewBox="0 0 ' + W + ' ' + H + '" role="img" aria-label="' + esc(spec.title) + '">';
    svg += '<line x1="' + zeroX.toFixed(1) + '" y1="10" x2="' + zeroX.toFixed(1) + '" y2="' + (H - 12) + '" stroke="var(--line-strong)" stroke-dasharray="3 3" />';
    bars.forEach((b, idx) => {
      const y = 14 + idx * rowH;
      const x1 = toX(Math.min(b.start_pct, b.end_pct));
      const x2 = toX(Math.max(b.start_pct, b.end_pct));
      const w = Math.max(3, x2 - x1);
      const fill = b.is_total ? "var(--accent)" : b.is_residual ? "var(--warn)" : b.delta_pct < 0 ? "var(--loss)" : "var(--gain)";
      const pctTxt = (b.delta_pct >= 0 ? "+" : "") + (b.delta_pct * 100).toFixed(2) + "%";
      const valTxt = b.delta_reporting != null ? pctTxt + " · " + fmtShort(b.delta_reporting, spec.reporting_currency) : pctTxt;
      svg += '<g class="mark" tabindex="0" role="button" aria-selected="false" data-kind="waterfall_bar" data-id="' + esc(b.id) + '" data-label="' + esc(b.label) + '" data-summary="' + esc(b.label + ": " + valTxt) + '">';
      svg += '<rect x="0" y="' + (y - 3) + '" width="' + W + '" height="' + (rowH - 2) + '" rx="4" fill="transparent" />';
      svg += '<text x="' + (padL - 8) + '" y="' + (y + 13) + '" text-anchor="end" fill="var(--ink)" font-size="11">' + esc(b.label.slice(0, 20)) + '</text>';
      svg += '<rect x="' + x1.toFixed(1) + '" y="' + y + '" width="' + w.toFixed(1) + '" height="18" rx="3" fill="' + fill + '" />';
      svg += '<text x="' + (W - padR + 8) + '" y="' + (y + 13) + '" text-anchor="start" fill="var(--muted)" font-size="11" font-family="var(--mono)">' + esc(valTxt) + '</text>';
      svg += '</g>';
    });
    svg += "</svg>";
    return svg;
  }

  function renderScatter(spec) {
    const pts = spec.scatter_points || [];
    if (!pts.length) return "";
    const W = 680, H = 300, padL = 54, padR = 24, padT = 18, padB = 38;
    const plotW = W - padL - padR, plotH = H - padT - padB;
    // Short positions and hedges have a negative weight or risk share, so the axes extend below zero.
    const coords = pts.flatMap((p) => [p.capital_weight, p.risk_share]);
    const maxV = Math.max(0.05, ...coords) * 1.12;
    const minV = Math.min(0, ...coords) * 1.12;
    const toX = (v) => padL + ((v - minV) / (maxV - minV)) * plotW;
    const toY = (v) => padT + plotH - ((v - minV) / (maxV - minV)) * plotH;

    let svg = '<svg class="chart-svg" id="nami-svg" viewBox="0 0 ' + W + ' ' + H + '" role="img" aria-label="' + esc(spec.title) + '">';
    svg += '<rect x="' + padL + '" y="' + padT + '" width="' + plotW + '" height="' + plotH + '" fill="none" stroke="var(--line)" />';
    svg += '<line x1="' + toX(minV) + '" y1="' + toY(minV) + '" x2="' + toX(maxV) + '" y2="' + toY(maxV) + '" stroke="var(--line-strong)" stroke-dasharray="4 4" />';
    if (minV < 0) {
      svg += '<line x1="' + toX(0) + '" y1="' + padT + '" x2="' + toX(0) + '" y2="' + (padT + plotH) + '" stroke="var(--line)" />';
      svg += '<line x1="' + padL + '" y1="' + toY(0) + '" x2="' + (padL + plotW) + '" y2="' + toY(0) + '" stroke="var(--line)" />';
    }
    svg += '<text x="' + (padL + plotW / 2) + '" y="' + (H - 8) + '" text-anchor="middle" fill="var(--muted)" font-size="11">Capital Weight (%)</text>';
    svg += '<text x="14" y="' + (padT + plotH / 2) + '" text-anchor="middle" fill="var(--muted)" font-size="11" transform="rotate(-90 14 ' + (padT + plotH / 2) + ')">Risk Share (%)</text>';
    pts.forEach((p) => {
      const cx = toX(p.capital_weight), cy = toY(p.risk_share);
      const col = p.risk_to_capital_ratio > 1.15 ? "var(--loss)" : p.risk_to_capital_ratio < 0.85 ? "var(--gain)" : "var(--accent)";
      const sum = p.ticker + ": weight " + (p.capital_weight * 100).toFixed(2) + "%, risk " + (p.risk_share * 100).toFixed(2) + "% (" + p.risk_to_capital_ratio.toFixed(2) + "x)";
      svg += '<g class="mark" tabindex="0" role="button" aria-selected="false" data-kind="scatter_point" data-id="' + esc(p.ticker) + '" data-label="' + esc(p.ticker) + '" data-summary="' + esc(sum) + '">';
      svg += '<circle cx="' + cx.toFixed(1) + '" cy="' + cy.toFixed(1) + '" r="6" fill="' + col + '" fill-opacity="0.90" stroke="var(--bg)" stroke-width="1.5" />';
      svg += '<text x="' + (cx + 8).toFixed(1) + '" y="' + (cy + 4).toFixed(1) + '" fill="var(--ink)" font-size="10.5">' + esc(p.ticker) + '</text>';
      svg += '</g>';
    });
    svg += "</svg>";
    return svg;
  }

  function renderHeatmap(spec) {
    const hm = spec.heatmap;
    if (!hm || !hm.cells || !hm.cells.length) return "";
    const cols = hm.x_steps_label.length;
    const rows = hm.y_steps_label.length;
    const narrow = window.innerWidth < 460;
    const cellW = narrow ? 72 : 104;
    const cellH = narrow ? 38 : 48;
    const padL = narrow ? 74 : 96;
    const padT = 44;
    const W = padL + cols * cellW + 14;
    const H = padT + rows * cellH + 20;
    const maxAbs = Math.max(0.02, ...hm.cells.map(c => Math.abs(c.pnl_pct)));

    let svg = '<svg class="chart-svg" id="nami-svg" viewBox="0 0 ' + W + ' ' + H + '" role="grid" aria-label="' + esc(spec.title) + '">';
    svg += '<text x="' + (padL + (cols * cellW) / 2) + '" y="16" text-anchor="middle" fill="var(--ink)" font-size="11.5" font-weight="600">' + esc(hm.x_factor + " (" + hm.x_factor_label + ")") + '</text>';
    hm.x_steps_label.forEach((lbl, ci) => {
      svg += '<text x="' + (padL + ci * cellW + cellW / 2) + '" y="35" text-anchor="middle" fill="var(--ink)" font-size="11" font-family="var(--mono)">' + esc(lbl) + '</text>';
    });
    hm.y_steps_label.forEach((lbl, ri) => {
      svg += '<text x="' + (padL - 8) + '" y="' + (padT + ri * cellH + cellH / 2 + 4) + '" text-anchor="end" fill="var(--ink)" font-size="11" font-family="var(--mono)">' + esc(hm.y_factor + " " + lbl) + '</text>';
    });
    hm.cells.forEach((c) => {
      const x = padL + c.col_idx * cellW + 2;
      const y = padT + c.row_idx * cellH + 2;
      const pal = heatmapCellPalette(c.pnl_pct, maxAbs);
      const isSel = selectedItem && selectedItem.kind === "heatmap_cell" && selectedItem.row === c.row_idx && selectedItem.col === c.col_idx;
      const stroke = isSel ? "var(--accent)" : c.is_worst ? "#fbbf24" : c.is_exact_parent ? "var(--ref)" : c.is_nearest_parent ? "var(--accent)" : "var(--line)";
      const sw = isSel ? 2.8 : (c.is_worst || c.is_exact_parent || c.is_nearest_parent) ? 2.2 : 1;
      const dash = (c.is_nearest_parent && !c.is_exact_parent) ? ' stroke-dasharray="4 2"' : "";
      const pct = (c.pnl_pct >= 0 ? "+" : "") + (c.pnl_pct * 100).toFixed(2) + "%";
      const sub = c.pnl_reporting != null ? fmtShort(c.pnl_reporting, spec.reporting_currency) : "";
      const marker = c.is_worst ? " ★" : c.is_best ? " ◆" : c.is_exact_parent ? " ●" : c.is_nearest_parent ? " ◎" : "";
      const badge = c.is_worst ? " [WORST]" : c.is_best ? " [BEST]" : c.is_exact_parent ? " [PARENT]" : c.is_nearest_parent ? " [NEAREST GRID PT]" : "";
      const sum = "Cell (" + c.row_idx + ", " + c.col_idx + ") · " + hm.x_factor + " " + c.x_label + ", " + hm.y_factor + " " + c.y_label + ": " + pct + (sub ? " (" + sub + ")" : "") + badge;
      let driversStr = "";
      if (c.holding_impacts_pct && typeof c.holding_impacts_pct === "object") {
        const entries = Object.entries(c.holding_impacts_pct).sort((a, b) => Math.abs(b[1]) - Math.abs(a[1])).slice(0, 4);
        if (entries.length) {
          driversStr = "Top drivers: " + entries.map(([tk, v]) => tk + " " + (v >= 0 ? "+" : "") + (v * 100).toFixed(2) + "pp").join(" · ");
        }
      }
      svg += '<g class="hm-cell mark" tabindex="0" role="gridcell" aria-selected="' + (isSel ? "true" : "false") + '" aria-label="' + esc(sum) + '" data-kind="heatmap_cell" data-id="cell_' + c.row_idx + '_' + c.col_idx + '" data-row="' + c.row_idx + '" data-col="' + c.col_idx + '" data-rows="' + rows + '" data-cols="' + cols + '" data-xf="' + esc(c.x_factor) + '" data-xv="' + c.x_shock_native + '" data-yf="' + esc(c.y_factor) + '" data-yv="' + c.y_shock_native + '" data-summary="' + esc(sum) + '" data-drivers="' + esc(driversStr) + '">';
      svg += '<rect x="' + x + '" y="' + y + '" width="' + (cellW - 4) + '" height="' + (cellH - 4) + '" rx="5" fill="' + pal.fill + '" stroke="' + stroke + '" stroke-width="' + sw + '"' + dash + ' />';
      if (narrow) {
        svg += '<text x="' + (x + (cellW - 4) / 2) + '" y="' + (y + (cellH - 4) / 2 + 4) + '" text-anchor="middle" fill="' + pal.fg + '" font-size="11" font-weight="700" font-family="var(--mono)">' + esc(pct + marker) + '</text>';
      } else {
        svg += '<text x="' + (x + (cellW - 4) / 2) + '" y="' + (y + 19) + '" text-anchor="middle" fill="' + pal.fg + '" font-size="11.5" font-weight="700" font-family="var(--mono)">' + esc(pct + marker) + '</text>';
        svg += '<text x="' + (x + (cellW - 4) / 2) + '" y="' + (y + 34) + '" text-anchor="middle" fill="' + pal.fg + '" font-size="10" opacity="0.92" font-family="var(--mono)">' + esc(sub) + '</text>';
      }
      svg += '</g>';
    });
    svg += "</svg>";
    return svg;
  }

  function renderSeriesBars(spec, svgId) {
    const ser = (spec.series && spec.series[0]) || null;
    const pts = ser ? ser.points : [];
    if (!pts.length) return "";
    const W = 680, rowH = 32, H = Math.max(160, pts.length * rowH + 30);
    const padL = 172, padR = 148, trackW = W - padL - padR;
    const lo = Math.min(0, ...pts.map(p => p.value));
    const hi = Math.max(0.01, ...pts.map(p => p.value));
    const span = Math.max(1e-6, hi - lo);
    const toX = (v) => padL + ((v - lo) / span) * trackW;
    const zeroX = toX(0);
    const markKind = spec.chart_type === "risk_turnover_frontier" ? "frontier_point"
      : spec.chart_type === "loss_distribution" ? "distribution_bin"
      : "comparison_row";

    let svg = '<svg class="chart-svg" id="' + esc(svgId || "nami-svg") + '" viewBox="0 0 ' + W + ' ' + H + '" role="img" aria-label="' + esc(spec.title) + '">';
    svg += '<line x1="' + zeroX.toFixed(1) + '" y1="8" x2="' + zeroX.toFixed(1) + '" y2="' + (H - 10) + '" stroke="var(--line-strong)" />';
    pts.forEach((p, idx) => {
      const y = 14 + idx * rowH;
      const x1 = Math.min(zeroX, toX(p.value));
      const x2 = Math.max(zeroX, toX(p.value));
      const w = Math.max(4, x2 - x1);
      const fill = p.infeasible ? "var(--warn)" : p.is_reference ? "var(--ref)" : p.color_role === "loss" ? "var(--loss)" : p.color_role === "gain" ? "var(--gain)" : "var(--accent)";
      const label = p.detail || ((p.value * 100).toFixed(2) + "%");
      svg += '<g class="mark" tabindex="0" role="button" aria-selected="false" data-kind="' + markKind + '" data-id="' + esc(p.id) + '" data-label="' + esc(p.label) + '" data-summary="' + esc(p.label + ": " + label) + '">';
      svg += '<rect x="0" y="' + (y - 3) + '" width="' + W + '" height="' + (rowH - 2) + '" rx="4" fill="transparent" />';
      svg += '<text x="' + (padL - 8) + '" y="' + (y + 15) + '" text-anchor="end" fill="var(--ink)" font-size="11.5">' + esc(p.label.slice(0, 24)) + '</text>';
      svg += '<rect x="' + x1.toFixed(1) + '" y="' + y + '" width="' + w.toFixed(1) + '" height="20" rx="4" fill="' + fill + '"' + (p.infeasible ? ' stroke="var(--loss)" stroke-dasharray="3 2"' : '') + ' />';
      svg += '<text x="' + (W - padR + 8) + '" y="' + (y + 15) + '" text-anchor="start" fill="var(--muted)" font-size="11" font-family="var(--mono)">' + esc(label) + '</text>';
      svg += '</g>';
    });
    svg += "</svg>";
    return svg;
  }

  function renderTable(spec) {
    const cols = spec.table_columns || [];
    const rows = spec.table_rows || [];
    if (!cols.length) return "";
    let h = "<table><thead><tr>" + cols.map((c, i) => '<th class="' + (i > 0 ? "num" : "") + '">' + esc(c) + "</th>").join("") + "</tr></thead><tbody>";
    rows.forEach((r) => {
      h += "<tr>" + r.map((v, i) => '<td class="' + (i > 0 ? "num" : "") + '">' + esc(v) + "</td>").join("") + "</tr>";
    });
    h += "</tbody></table>";
    return h;
  }

  function renderViewTabs() {
    const vt = document.getElementById("view-tabs");
    if (currentSpecs.length <= 1) {
      vt.classList.add("hidden");
      vt.innerHTML = "";
      return;
    }
    vt.classList.remove("hidden");
    vt.innerHTML = currentSpecs.map((s, idx) => {
      let tabLabel = s.chart_type.replace(/_/g, " ");
      if (s.comparison_bridge) {
        tabLabel = s.comparison_bridge.active_group_by === "factor"
          ? (s.comparison_bridge.active_factor_method === "shapley" ? "Factors (Shapley)" : "Factors Bridge")
          : "Holdings Bridge";
      } else if (s.title && s.title.length <= 28) {
        tabLabel = s.title;
      }
      return '<button type="button" role="tab" aria-selected="' + (idx === activeSpecIdx ? "true" : "false") + '" class="' + (idx === activeSpecIdx ? "active" : "") + '" data-idx="' + idx + '">' + esc(tabLabel) + "</button>";
    }).join("");
    vt.querySelectorAll("button").forEach((b) => {
      b.addEventListener("click", () => {
        activeSpecIdx = Number(b.getAttribute("data-idx"));
        currentSpec = currentSpecs[activeSpecIdx];
        selectedItem = null;
        renderAll();
      });
    });
  }

