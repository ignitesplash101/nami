/** Standard `nami-chart-v1` visual renderers: PnL waterfall, risk-vs-capital scatter, sensitivity heatmap, and series bars. */
import { useMemo, type MutableRefObject } from "react";
import { fmtSignedMoney } from "../../wealthFormat";
import type { AnalysisChartSpec, SelectionContext, SensitivityHeatmapCell } from "../askApi";
import { heatmapCellStyle, type ChartSelectionEvent } from "./chartFormat";

export function StandardChartViews({
  spec,
  ccy,
  lang,
  compact,
  isExpandedView,
  svgRef,
  activeSelId,
  pick,
  makeContext
}: {
  spec: AnalysisChartSpec;
  ccy: string;
  lang: "en" | "ja";
  compact: boolean;
  isExpandedView: boolean;
  svgRef: MutableRefObject<SVGSVGElement | null>;
  activeSelId: string | null;
  pick: (ev: ChartSelectionEvent) => void;
  makeContext: (markType: string, markId: string, cell?: SensitivityHeatmapCell) => SelectionContext;
}) {
  const heatmapMaxAbs = useMemo(() => {
    const hm = spec.heatmap;
    if (!hm) return 0.02;
    return Math.max(0.02, ...hm.cells.map((c) => Math.abs(c.pnl_pct)));
  }, [spec.heatmap]);

  if (spec.chart_type === "pnl_waterfall" && spec.waterfall_bars.length > 0) {
    const bars = spec.waterfall_bars;
    const W = 640;
    const rowH = 27;
    const H = Math.max(170, bars.length * rowH + 28);
    const padL = 136;
    const padR = 148;
    const trackW = W - padL - padR;
    const lo = Math.min(0, spec.value_domain[0] ?? -0.05);
    const hi = Math.max(0.005, spec.value_domain[1] ?? 0.05);
    const span = Math.max(1e-6, hi - lo);
    const toX = (v: number) => padL + ((v - lo) / span) * trackW;
    const zeroX = toX(0);
    return (
      <svg ref={isExpandedView ? undefined : svgRef} className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={spec.title}>
        <line x1={zeroX} y1={8} x2={zeroX} y2={H - 10} stroke="var(--line-strong)" strokeDasharray="3 3" />
        {bars.map((b, idx) => {
          const y = 12 + idx * rowH;
          const x1 = toX(Math.min(b.start_pct, b.end_pct));
          const x2 = toX(Math.max(b.start_pct, b.end_pct));
          const w = Math.max(3, x2 - x1);
          const fill = b.is_total
            ? "var(--accent)"
            : b.is_residual
              ? "var(--warn)"
              : b.delta_pct < 0
                ? "var(--down)"
                : "var(--up)";
          const pct = `${b.delta_pct >= 0 ? "+" : ""}${(b.delta_pct * 100).toFixed(2)}%`;
          const valTxt =
            b.delta_reporting != null ? `${pct} · ${fmtSignedMoney(b.delta_reporting, ccy, true)}` : pct;
          const isSel = activeSelId === b.id;
          const selectBar = () =>
            pick({
              kind: "bar",
              id: b.id,
              label: b.label,
              summary: `${b.label}: ${valTxt}`,
              selectionContext: makeContext("waterfall_bar", b.id)
            });
          return (
            <g
              key={b.id}
              tabIndex={0}
              role="button"
              aria-pressed={isSel}
              aria-label={`${b.label}: ${valTxt}`}
              style={{ cursor: "pointer" }}
              onClick={selectBar}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  selectBar();
                }
              }}
            >
              <rect
                x={0}
                y={y - 3}
                width={W}
                height={rowH - 2}
                rx={4}
                fill={isSel ? "var(--surface-2)" : "transparent"}
                fillOpacity={isSel ? 0.55 : 0}
              />
              <text x={padL - 8} y={y + 13} textAnchor="end" fill="var(--text)" fontSize={11} fontWeight={isSel ? 700 : 400}>
                {b.label.slice(0, 19)}
              </text>
              <rect
                x={x1}
                y={y}
                width={w}
                height={18}
                rx={3}
                fill={fill}
                stroke={isSel ? "var(--text)" : "none"}
                strokeWidth={isSel ? 2 : 0}
              />
              <text x={W - padR + 8} y={y + 13} textAnchor="start" fill="var(--muted)" fontSize={11}>
                {valTxt}
              </text>
            </g>
          );
        })}
      </svg>
    );
  }

  if (spec.chart_type === "risk_vs_capital_scatter" && spec.scatter_points.length > 0) {
    const pts = spec.scatter_points;
    const W = 640;
    const H = 285;
    const padL = 56;
    const padR = 24;
    const padT = 18;
    const padB = 38;
    const plotW = W - padL - padR;
    const plotH = H - padT - padB;
    // Short positions and hedges have a negative weight or risk share, so the axes extend below zero.
    const coords = pts.flatMap((pt) => [pt.capital_weight, pt.risk_share]);
    const maxV = Math.max(0.05, ...coords) * 1.14;
    const minV = Math.min(0, ...coords) * 1.14;
    const toX = (v: number) => padL + ((v - minV) / (maxV - minV)) * plotW;
    const toY = (v: number) => padT + plotH - ((v - minV) / (maxV - minV)) * plotH;
    return (
      <svg ref={isExpandedView ? undefined : svgRef} className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={spec.title}>
        <rect x={padL} y={padT} width={plotW} height={plotH} fill="none" stroke="var(--line)" />
        <line
          x1={toX(minV)}
          y1={toY(minV)}
          x2={toX(maxV)}
          y2={toY(maxV)}
          stroke="var(--line-strong)"
          strokeDasharray="4 4"
        />
        {minV < 0 ? (
          <g stroke="var(--line)">
            <line x1={toX(0)} y1={padT} x2={toX(0)} y2={padT + plotH} />
            <line x1={padL} y1={toY(0)} x2={padL + plotW} y2={toY(0)} />
          </g>
        ) : null}
        <text x={padL + plotW / 2} y={H - 8} textAnchor="middle" fill="var(--muted)" fontSize={11}>
          {lang === "ja" ? "構成比 (%)" : "Capital Weight (%)"}
        </text>
        <text
          x={14}
          y={padT + plotH / 2}
          textAnchor="middle"
          fill="var(--muted)"
          fontSize={11}
          transform={`rotate(-90 14 ${padT + plotH / 2})`}
        >
          {lang === "ja" ? "リスク寄与 (%)" : "Risk Share (%)"}
        </text>
        {pts.map((pt) => {
          const cx = toX(pt.capital_weight);
          const cy = toY(pt.risk_share);
          const isSel = activeSelId === pt.ticker || activeSelId === pt.id;
          const fill =
            pt.risk_to_capital_ratio > 1.15
              ? "var(--down)"
              : pt.risk_to_capital_ratio < 0.85
                ? "var(--up)"
                : "var(--accent)";
          const summary = `${pt.ticker}: ${(pt.capital_weight * 100).toFixed(2)}% wt → ${(pt.risk_share * 100).toFixed(2)}% risk (${pt.risk_to_capital_ratio.toFixed(2)}×)`;
          const selectPt = () =>
            pick({
              kind: "ticker",
              id: pt.ticker,
              label: pt.ticker,
              summary,
              selectionContext: makeContext("scatter_point", pt.ticker)
            });
          return (
            <g
              key={pt.id}
              tabIndex={0}
              role="button"
              aria-pressed={isSel}
              aria-label={summary}
              style={{ cursor: "pointer" }}
              onClick={selectPt}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  selectPt();
                }
              }}
            >
              <circle
                cx={cx}
                cy={cy}
                r={isSel ? 8 : 6}
                fill={fill}
                stroke={isSel ? "var(--text)" : "var(--bg)"}
                strokeWidth={isSel ? 2.5 : 1.5}
              />
              <text x={cx + 9} y={cy + 4} fill="var(--text)" fontSize={10.5} fontWeight={isSel ? 700 : 500}>
                {pt.ticker}
              </text>
            </g>
          );
        })}
      </svg>
    );
  }

  if (spec.chart_type === "sensitivity_heatmap" && spec.heatmap) {
    const hm = spec.heatmap;
    const cols = hm.x_steps_label.length;
    const rows = hm.y_steps_label.length;
    const narrow = compact && !isExpandedView;
    const cellW = narrow ? 66 : 100;
    const cellH = narrow ? 38 : 48;
    const padL = narrow ? 72 : 96;
    const padT = 44;
    const W = padL + cols * cellW + 16;
    const H = padT + rows * cellH + 22;
    const maxAbs = heatmapMaxAbs;
    const parentHasMarkedCell = hm.cells.some((c) => c.is_exact_parent || c.is_nearest_parent);

    const selectCell = (c: SensitivityHeatmapCell) => {
      const pct = `${c.pnl_pct >= 0 ? "+" : ""}${(c.pnl_pct * 100).toFixed(2)}%`;
      const money = c.pnl_reporting != null ? fmtSignedMoney(c.pnl_reporting, ccy, true) : "";
      const badges = [
        c.is_worst ? "★ Worst" : "",
        c.is_best ? "◆ Best" : "",
        c.is_exact_parent ? "● Parent" : c.is_nearest_parent ? "◎ Nearest" : ""
      ]
        .filter(Boolean)
        .join(" ");
      const id = `cell_${c.row_idx}_${c.col_idx}`;
      const label = `${c.x_factor} ${c.x_label} / ${c.y_factor} ${c.y_label}`;
      pick({
        kind: "heatmap_cell",
        id,
        label,
        summary: `${label}: ${pct}${money ? ` (${money})` : ""}${badges ? ` [${badges}]` : ""}`,
        cell: c,
        selectionContext: makeContext("heatmap_cell", id, c)
      });
    };

    const moveGridSelection = (r: number, c: number) => {
      const nr = Math.max(0, Math.min(rows - 1, r));
      const nc = Math.max(0, Math.min(cols - 1, c));
      const target = hm.cells.find((cell) => cell.row_idx === nr && cell.col_idx === nc);
      if (target) selectCell(target);
    };

    return (
      <div>
        {/* True parent baseline strip kept strictly distinct from nearest grid point */}
        {hm.parent_baseline_pnl_pct != null ? (
          <div className="wm-inline-row" style={{ gap: 8, flexWrap: "wrap", fontSize: "0.74rem", marginBottom: 6 }}>
            <span className="meta-pill" style={{ whiteSpace: "normal", textAlign: "left" }}>
              {lang === "ja" ? "親ベースライン:" : "True parent:"}{" "}
              <strong>
                {hm.parent_x_label ? `${hm.x_factor} ${hm.parent_x_label}` : hm.x_factor} ·{" "}
                {hm.parent_y_label ? `${hm.y_factor} ${hm.parent_y_label}` : hm.y_factor} →{" "}
                {hm.parent_baseline_pnl_pct >= 0 ? "+" : ""}
                {(hm.parent_baseline_pnl_pct * 100).toFixed(2)}%
                {hm.parent_baseline_pnl_reporting != null
                  ? ` (${fmtSignedMoney(hm.parent_baseline_pnl_reporting, ccy, true)})`
                  : ""}
              </strong>
            </span>
            {hm.parent_exact_on_grid === false && !parentHasMarkedCell ? (
              <span className="muted">
                {lang === "ja"
                  ? "親ケースではこの軸のファクターが未設定のため、対応するセルはありません"
                  : "The parent leaves an axis factor unset, so no cell stands for it"}
              </span>
            ) : hm.parent_exact_on_grid === false ? (
              <span className="muted">
                {lang === "ja"
                  ? "◎ 印はグリッド上の最近傍セル（親の厳密座標とは異なります）"
                  : "◎ marks nearest grid point (exact parent lies off-grid)"}
              </span>
            ) : null}
          </div>
        ) : null}

        {/* Scale & non-color indicator legend */}
        <div className="wm-inline-row" style={{ gap: 10, flexWrap: "wrap", fontSize: "0.71rem", marginBottom: 6 }}>
          <span style={{ display: "inline-flex", alignItems: "center", gap: 4 }}>
            <span style={{ width: 10, height: 10, borderRadius: 2, background: "var(--heatmap-deep-loss, #991b1b)", display: "inline-block" }} />
            {lang === "ja" ? "大損失" : "Deep loss"}
            <span style={{ width: 10, height: 10, borderRadius: 2, background: "var(--heatmap-mild-loss, #fee2e2)", border: "1px solid var(--line)", display: "inline-block", marginLeft: 4 }} />
            0%
            <span style={{ width: 10, height: 10, borderRadius: 2, background: "var(--heatmap-deep-gain, #065f46)", display: "inline-block", marginLeft: 4 }} />
            {lang === "ja" ? "上昇" : "Gain"}
          </span>
          <span className="muted">
            ★ {lang === "ja" ? "最悪" : "Worst"} · ◆ {lang === "ja" ? "最良" : "Best"}
            {!parentHasMarkedCell
              ? ""
              : hm.parent_exact_on_grid === false
                ? lang === "ja"
                  ? " · ◎ 最近傍"
                  : " · ◎ Nearest"
                : lang === "ja"
                  ? " · ● 親ケース"
                  : " · ● Parent"}
          </span>
        </div>

        <svg
          ref={isExpandedView ? undefined : svgRef}
          className="wm-svg"
          viewBox={`0 0 ${W} ${H}`}
          role="grid"
          aria-label={spec.title}
        >
          <text x={padL + (cols * cellW) / 2} y={14} textAnchor="middle" fill="var(--muted)" fontSize={11.5} fontWeight={600}>
            {hm.x_factor} ({hm.x_factor_label})
          </text>
          {hm.x_steps_label.map((lbl, ci) => (
            <text key={lbl} x={padL + ci * cellW + cellW / 2} y={34} textAnchor="middle" fill="var(--text)" fontSize={11}>
              {lbl}
            </text>
          ))}
          {hm.y_steps_label.map((lbl, ri) => (
            <text
              key={lbl}
              x={padL - 8}
              y={padT + ri * cellH + cellH / 2 + 4}
              textAnchor="end"
              fill="var(--text)"
              fontSize={11}
            >
              {hm.y_factor} {lbl}
            </text>
          ))}
          {hm.cells.map((c) => {
            const x = padL + c.col_idx * cellW + 2;
            const y = padT + c.row_idx * cellH + 2;
            const cellId = `cell_${c.row_idx}_${c.col_idx}`;
            const isSel = activeSelId === cellId;
            const style = heatmapCellStyle(c.pnl_pct, maxAbs);
            const stroke = isSel
              ? "var(--accent)"
              : c.is_worst
                ? "var(--heatmap-worst-stroke, #fbbf24)"
                : c.is_exact_parent || c.is_nearest_parent
                  ? "var(--heatmap-parent-stroke, #38bdf8)"
                  : "var(--line)";
            const pct = `${c.pnl_pct >= 0 ? "+" : ""}${(c.pnl_pct * 100).toFixed(2)}%`;
            const sub =
              c.pnl_reporting != null ? fmtSignedMoney(c.pnl_reporting, ccy, true) : c.top_driver_ticker ?? "";
            const badge = c.is_worst
              ? "★"
              : c.is_best
                ? "◆"
                : c.is_exact_parent
                  ? "●"
                  : c.is_nearest_parent
                    ? "◎"
                    : "";
            return (
              <g
                key={cellId}
                tabIndex={0}
                role="gridcell"
                aria-selected={isSel}
                aria-label={`Row ${c.row_idx} Col ${c.col_idx}: ${c.x_factor} ${c.x_label}, ${c.y_factor} ${c.y_label}, ${pct}${sub ? ` (${sub})` : ""}`}
                style={{ cursor: "pointer" }}
                onClick={() => selectCell(c)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    selectCell(c);
                  } else if (e.key === "ArrowRight") {
                    e.preventDefault();
                    moveGridSelection(c.row_idx, c.col_idx + 1);
                  } else if (e.key === "ArrowLeft") {
                    e.preventDefault();
                    moveGridSelection(c.row_idx, c.col_idx - 1);
                  } else if (e.key === "ArrowDown") {
                    e.preventDefault();
                    moveGridSelection(c.row_idx + 1, c.col_idx);
                  } else if (e.key === "ArrowUp") {
                    e.preventDefault();
                    moveGridSelection(c.row_idx - 1, c.col_idx);
                  }
                }}
              >
                <rect
                  x={x}
                  y={y}
                  width={cellW - 4}
                  height={cellH - 4}
                  rx={5}
                  fill={style.fill}
                  stroke={stroke}
                  strokeWidth={isSel ? 3 : c.is_worst || c.is_exact_parent || c.is_nearest_parent ? 2.2 : 1}
                  strokeDasharray={c.is_nearest_parent && !c.is_exact_parent && !isSel ? "4 2" : undefined}
                />
                <text
                  x={x + (cellW - 4) / 2}
                  y={narrow ? y + (cellH - 4) / 2 + 4 : y + 19}
                  textAnchor="middle"
                  fill={style.textColor}
                  fontSize={narrow ? 11 : 11.5}
                  fontWeight={700}
                >
                  {pct}
                  {narrow && badge ? ` ${badge}` : ""}
                </text>
                {!narrow ? (
                  <text x={x + (cellW - 4) / 2} y={y + 34} textAnchor="middle" fill={style.mutedColor} fontSize={9.8} fontWeight={500}>
                    {sub}
                    {badge ? ` ${badge}` : ""}
                  </text>
                ) : null}
              </g>
            );
          })}
        </svg>
      </div>
    );
  }

  if (spec.series.length > 0 && spec.series[0].points.length > 0) {
    const pts = spec.series[0].points;
    const W = 640;
    const rowH = 32;
    const H = Math.max(140, pts.length * rowH + 24);
    const padL = 160;
    const padR = 148;
    const trackW = W - padL - padR;
    const lo = Math.min(0, ...pts.map((pt) => pt.value));
    const hi = Math.max(0.01, ...pts.map((pt) => pt.value));
    const span = Math.max(1e-6, hi - lo);
    const toX = (v: number) => padL + ((v - lo) / span) * trackW;
    const zeroX = toX(0);
    return (
      <svg ref={isExpandedView ? undefined : svgRef} className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={spec.title}>
        <line x1={zeroX} y1={8} x2={zeroX} y2={H - 8} stroke="var(--line-strong)" />
        {pts.map((pt, idx) => {
          const y = 12 + idx * rowH;
          const x1 = Math.min(zeroX, toX(pt.value));
          const x2 = Math.max(zeroX, toX(pt.value));
          const w = Math.max(4, x2 - x1);
          const isSel = activeSelId === pt.id;
          const fill = pt.infeasible
            ? "var(--warn)"
            : pt.color_role === "loss"
              ? "var(--down)"
              : pt.color_role === "gain"
                ? "var(--up)"
                : "var(--accent)";
          const lbl = pt.detail || `${(pt.value * 100).toFixed(2)}%`;
          const selectPt = () =>
            pick({
              kind: "series",
              id: pt.id,
              label: pt.label,
              summary: `${pt.label}: ${lbl}`,
              selectionContext: makeContext("comparison_row", pt.id)
            });
          return (
            <g
              key={pt.id}
              tabIndex={0}
              role="button"
              aria-pressed={isSel}
              aria-label={`${pt.label}: ${lbl}`}
              style={{ cursor: "pointer" }}
              onClick={selectPt}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  selectPt();
                }
              }}
            >
              <text x={padL - 8} y={y + 15} textAnchor="end" fill="var(--text)" fontSize={11.5} fontWeight={isSel ? 700 : 400}>
                {pt.label.slice(0, 22)}
              </text>
              <rect
                x={x1}
                y={y}
                width={w}
                height={20}
                rx={4}
                fill={fill}
                stroke={isSel ? "var(--text)" : pt.infeasible ? "var(--down)" : "none"}
                strokeWidth={isSel ? 2 : 1}
                strokeDasharray={pt.infeasible ? "3 2" : undefined}
              />
              <text x={W - padR + 8} y={y + 15} textAnchor="start" fill="var(--muted)" fontSize={11}>
                {lbl}
              </text>
            </g>
          );
        })}
      </svg>
    );
  }

  return (
    <p className="muted" style={{ fontSize: "0.8rem" }}>
      {lang === "ja" ? "このビューに表示できるデータがありません。" : "No chartable series available for this run."}
    </p>
  );
}
