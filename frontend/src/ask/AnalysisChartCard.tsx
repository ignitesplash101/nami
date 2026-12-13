/** Shared interactive SVG chart renderer for `nami-chart-v1` specs inside Nami Web. */
import { Download, Table as TableIcon } from "lucide-react";
import { useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import { fmtCoveragePct, fmtSignedMoney } from "../wealthFormat";
import type { AnalysisChartSpec, SensitivityHeatmapCell } from "./askApi";
import { exportChartSpecToCsv, exportChartSvgToPng } from "./exportChartPng";

export interface ChartSelectionEvent {
  kind: "bar" | "ticker" | "heatmap_cell" | "series";
  id: string;
  label: string;
  summary: string;
  cell?: SensitivityHeatmapCell;
}

export function AnalysisChartCard({
  spec,
  onSelectMark,
  onBranchFromCell
}: {
  spec: AnalysisChartSpec;
  onSelectMark?: (sel: ChartSelectionEvent) => void;
  onBranchFromCell?: (cell: SensitivityHeatmapCell) => void;
}) {
  const { lang } = useLanguage();
  const svgRef = useRef<SVGSVGElement | null>(null);
  const [showTable, setShowTable] = useState(false);
  const [selected, setSelected] = useState<ChartSelectionEvent | null>(null);
  const [exportErr, setExportErr] = useState<string | null>(null);

  function pick(ev: ChartSelectionEvent) {
    setSelected(ev);
    onSelectMark?.(ev);
  }

  async function handlePng() {
    setExportErr(null);
    if (!svgRef.current) return;
    try {
      await exportChartSvgToPng(svgRef.current, `${spec.run_id}-${spec.chart_type}`);
    } catch (e) {
      setExportErr(e instanceof Error ? e.message : "PNG export failed.");
    }
  }

  const p = spec.provenance;
  const ccy = spec.reporting_currency;

  return (
    <div className="result-card" style={{ marginTop: 10 }}>
      <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "flex-start", gap: 8 }}>
        <div>
          <h4 style={{ margin: 0 }}>{spec.title}</h4>
          <p className="muted" style={{ margin: "2px 0 6px", fontSize: "0.78rem" }}>
            {spec.subtitle}
          </p>
        </div>
        <div className="wm-inline-row" style={{ gap: 6 }}>
          <button
            type="button"
            className={`wm-tab${showTable ? " is-active" : ""}`}
            onClick={() => setShowTable((v) => !v)}
          >
            <TableIcon size={13} aria-hidden="true" /> {lang === "ja" ? "表" : "Table"}
          </button>
          <button type="button" className="ghost-button" onClick={() => void handlePng()}>
            <Download size={13} aria-hidden="true" /> PNG
          </button>
          <button type="button" className="ghost-button" onClick={() => exportChartSpecToCsv(spec)}>
            <Download size={13} aria-hidden="true" /> CSV
          </button>
        </div>
      </div>

      <div className="wm-inline-row" style={{ gap: 6, marginBottom: 8, flexWrap: "wrap", fontSize: "0.72rem" }}>
        <span className="meta-pill">{p.scope_label}</span>
        <span className="meta-pill">
          {ccy}
          {p.presentation_only_fx_translated ? (lang === "ja" ? " (為替換算)" : " (FX translated)") : ""}
        </span>
        {p.effective_pricing_date ? <span className="meta-pill">Px {p.effective_pricing_date}</span> : null}
        {p.effective_factor_date ? <span className="meta-pill">Factor {p.effective_factor_date}</span> : null}
        {p.proxy_coverage_pct != null && p.proxy_coverage_pct > 0 ? (
          <span className="meta-pill">Proxy {fmtCoveragePct(p.proxy_coverage_pct)}</span>
        ) : null}
        {p.valuation_unresolved ? (
          <span className="meta-pill down">{lang === "ja" ? "未解決重複あり" : "Unresolved overlap"}</span>
        ) : null}
        {p.unknown_value_count > 0 ? (
          <span className="meta-pill down">{p.unknown_value_count} unknown-value</span>
        ) : null}
      </div>

      {spec.chart_type === "pnl_waterfall" && spec.waterfall_bars.length > 0 ? (
        (() => {
          const bars = spec.waterfall_bars;
          const W = 640;
          const rowH = 26;
          const H = Math.max(170, bars.length * rowH + 28);
          const padL = 136;
          const padR = 136;
          const trackW = W - padL - padR;
          const lo = Math.min(0, spec.value_domain[0] ?? -0.05);
          const hi = Math.max(0.005, spec.value_domain[1] ?? 0.05);
          const span = Math.max(1e-6, hi - lo);
          const toX = (v: number) => padL + ((v - lo) / span) * trackW;
          const zeroX = toX(0);
          return (
            <svg ref={svgRef} className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={spec.title}>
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
                return (
                  <g
                    key={b.id}
                    tabIndex={0}
                    style={{ cursor: "pointer" }}
                    onClick={() => pick({ kind: "bar", id: b.id, label: b.label, summary: `${b.label}: ${valTxt}` })}
                  >
                    <text x={padL - 8} y={y + 13} textAnchor="end" fill="var(--ink)" fontSize={11}>
                      {b.label.slice(0, 19)}
                    </text>
                    <rect x={x1} y={y} width={w} height={18} rx={3} fill={fill} />
                    <text x={W - padR + 8} y={y + 13} textAnchor="start" fill="var(--ink-muted)" fontSize={11}>
                      {valTxt}
                    </text>
                  </g>
                );
              })}
            </svg>
          );
        })()
      ) : spec.chart_type === "risk_vs_capital_scatter" && spec.scatter_points.length > 0 ? (
        (() => {
          const pts = spec.scatter_points;
          const W = 640;
          const H = 280;
          const padL = 52;
          const padR = 24;
          const padT = 16;
          const padB = 34;
          const plotW = W - padL - padR;
          const plotH = H - padT - padB;
          const maxV =
            Math.max(0.05, ...pts.map((pt) => Math.max(Math.abs(pt.capital_weight), Math.abs(pt.risk_share)))) * 1.12;
          const toX = (v: number) => padL + (Math.max(0, v) / maxV) * plotW;
          const toY = (v: number) => padT + plotH - (Math.max(0, v) / maxV) * plotH;
          return (
            <svg ref={svgRef} className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={spec.title}>
              <rect x={padL} y={padT} width={plotW} height={plotH} fill="none" stroke="var(--line)" />
              <line
                x1={toX(0)}
                y1={toY(0)}
                x2={toX(maxV)}
                y2={toY(maxV)}
                stroke="var(--line-strong)"
                strokeDasharray="4 4"
              />
              <text x={padL + plotW / 2} y={H - 8} textAnchor="middle" fill="var(--ink-muted)" fontSize={11}>
                {lang === "ja" ? "構成比 (%)" : "Capital Weight (%)"}
              </text>
              {pts.map((pt) => {
                const cx = toX(pt.capital_weight);
                const cy = toY(pt.risk_share);
                const fill =
                  pt.risk_to_capital_ratio > 1.15
                    ? "var(--down)"
                    : pt.risk_to_capital_ratio < 0.85
                      ? "var(--up)"
                      : "var(--accent)";
                return (
                  <g
                    key={pt.id}
                    tabIndex={0}
                    style={{ cursor: "pointer" }}
                    onClick={() =>
                      pick({
                        kind: "ticker",
                        id: pt.ticker,
                        label: pt.ticker,
                        summary: `${pt.ticker}: ${(pt.capital_weight * 100).toFixed(2)}% wt → ${(pt.risk_share * 100).toFixed(2)}% risk (${pt.risk_to_capital_ratio.toFixed(2)}×)`
                      })
                    }
                  >
                    <circle cx={cx} cy={cy} r={6} fill={fill} stroke="var(--bg)" strokeWidth={1.5} />
                    <text x={cx + 8} y={cy + 4} fill="var(--ink)" fontSize={10.5}>
                      {pt.ticker}
                    </text>
                  </g>
                );
              })}
            </svg>
          );
        })()
      ) : spec.chart_type === "sensitivity_heatmap" && spec.heatmap ? (
        (() => {
          const hm = spec.heatmap;
          const cols = hm.x_steps_label.length;
          const rows = hm.y_steps_label.length;
          const cellW = 92;
          const cellH = 44;
          const padL = 86;
          const padT = 40;
          const W = padL + cols * cellW + 14;
          const H = padT + rows * cellH + 18;
          const maxAbs = Math.max(0.02, ...hm.cells.map((c) => Math.abs(c.pnl_pct)));
          return (
            <svg ref={svgRef} className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={spec.title}>
              <text x={padL + (cols * cellW) / 2} y={14} textAnchor="middle" fill="var(--ink-muted)" fontSize={11.5}>
                {hm.x_factor} ({hm.x_factor_label})
              </text>
              {hm.x_steps_label.map((lbl, ci) => (
                <text key={lbl} x={padL + ci * cellW + cellW / 2} y={32} textAnchor="middle" fill="var(--ink)" fontSize={11}>
                  {lbl}
                </text>
              ))}
              {hm.y_steps_label.map((lbl, ri) => (
                <text
                  key={lbl}
                  x={padL - 8}
                  y={padT + ri * cellH + cellH / 2 + 4}
                  textAnchor="end"
                  fill="var(--ink)"
                  fontSize={11}
                >
                  {hm.y_factor} {lbl}
                </text>
              ))}
              {hm.cells.map((c) => {
                const x = padL + c.col_idx * cellW + 2;
                const y = padT + c.row_idx * cellH + 2;
                const intensity = Math.min(0.82, 0.14 + (Math.abs(c.pnl_pct) / maxAbs) * 0.65);
                const fill =
                  c.pnl_pct < 0
                    ? `rgba(220, 38, 38, ${intensity.toFixed(2)})`
                    : `rgba(5, 150, 105, ${intensity.toFixed(2)})`;
                const stroke = c.is_worst ? "var(--down)" : c.is_reference ? "var(--accent)" : "var(--line)";
                const pct = `${c.pnl_pct >= 0 ? "+" : ""}${(c.pnl_pct * 100).toFixed(2)}%`;
                const sub =
                  c.pnl_reporting != null ? fmtSignedMoney(c.pnl_reporting, ccy, true) : c.top_driver_ticker ?? "";
                return (
                  <g
                    key={`${c.row_idx}_${c.col_idx}`}
                    tabIndex={0}
                    style={{ cursor: "pointer" }}
                    onClick={() =>
                      pick({
                        kind: "heatmap_cell",
                        id: `cell_${c.row_idx}_${c.col_idx}`,
                        label: `${c.x_factor} ${c.x_label} / ${c.y_factor} ${c.y_label}`,
                        summary: `${c.x_factor} ${c.x_label}, ${c.y_factor} ${c.y_label}: ${pct}${sub ? ` (${sub})` : ""}${c.is_worst ? " [WORST]" : c.is_reference ? " [REF]" : ""}`,
                        cell: c
                      })
                    }
                  >
                    <rect
                      x={x}
                      y={y}
                      width={cellW - 4}
                      height={cellH - 4}
                      rx={5}
                      fill={fill}
                      stroke={stroke}
                      strokeWidth={c.is_worst || c.is_reference ? 2.2 : 1}
                    />
                    <text
                      x={x + (cellW - 4) / 2}
                      y={y + 18}
                      textAnchor="middle"
                      fill="var(--ink)"
                      fontSize={11.5}
                      fontWeight={600}
                    >
                      {pct}
                    </text>
                    <text x={x + (cellW - 4) / 2} y={y + 32} textAnchor="middle" fill="var(--ink)" fontSize={9.5}>
                      {sub}
                      {c.is_worst ? " ★" : c.is_reference ? " ●" : ""}
                    </text>
                  </g>
                );
              })}
            </svg>
          );
        })()
      ) : spec.series.length > 0 && spec.series[0].points.length > 0 ? (
        (() => {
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
            <svg ref={svgRef} className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={spec.title}>
              <line x1={zeroX} y1={8} x2={zeroX} y2={H - 8} stroke="var(--line-strong)" />
              {pts.map((pt, idx) => {
                const y = 12 + idx * rowH;
                const x1 = Math.min(zeroX, toX(pt.value));
                const x2 = Math.max(zeroX, toX(pt.value));
                const w = Math.max(4, x2 - x1);
                const fill = pt.infeasible
                  ? "var(--warn)"
                  : pt.color_role === "loss"
                    ? "var(--down)"
                    : pt.color_role === "gain"
                      ? "var(--up)"
                      : "var(--accent)";
                const lbl = pt.detail || `${(pt.value * 100).toFixed(2)}%`;
                return (
                  <g
                    key={pt.id}
                    tabIndex={0}
                    style={{ cursor: "pointer" }}
                    onClick={() => pick({ kind: "series", id: pt.id, label: pt.label, summary: `${pt.label}: ${lbl}` })}
                  >
                    <text x={padL - 8} y={y + 15} textAnchor="end" fill="var(--ink)" fontSize={11.5}>
                      {pt.label.slice(0, 22)}
                    </text>
                    <rect
                      x={x1}
                      y={y}
                      width={w}
                      height={20}
                      rx={4}
                      fill={fill}
                      stroke={pt.infeasible ? "var(--down)" : "none"}
                      strokeDasharray={pt.infeasible ? "3 2" : undefined}
                    />
                    <text x={W - padR + 8} y={y + 15} textAnchor="start" fill="var(--ink-muted)" fontSize={11}>
                      {lbl}
                    </text>
                  </g>
                );
              })}
            </svg>
          );
        })()
      ) : null}

      {selected ? (
        <div className="wm-mtm-bar" style={{ marginTop: 8, justifyContent: "space-between", fontSize: "0.78rem" }}>
          <span>
            <strong>{lang === "ja" ? "選択中:" : "Selected:"}</strong> {selected.summary}
          </span>
          {selected.cell && onBranchFromCell ? (
            <button type="button" className="ghost-button" onClick={() => onBranchFromCell(selected.cell!)}>
              {lang === "ja" ? "このセルで分岐作成" : "Branch from cell"}
            </button>
          ) : null}
        </div>
      ) : null}

      {exportErr ? <p className="down" style={{ fontSize: "0.76rem", marginTop: 6 }}>{exportErr}</p> : null}

      {showTable && spec.table_columns.length > 0 ? (
        <div style={{ marginTop: 10 }}>
          <TableScroll>
            <table className="data-table">
              <thead>
                <tr>
                  {spec.table_columns.map((c, idx) => (
                    <th key={c} className={idx > 0 ? "num" : undefined}>
                      {c}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {spec.table_rows.map((r, ridx) => (
                  <tr key={ridx}>
                    {r.map((cell, cidx) => (
                      <td key={cidx} className={cidx > 0 ? "num" : undefined}>
                        {cell}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
        </div>
      ) : null}

      <p className="muted" style={{ margin: "8px 0 0", fontSize: "0.7rem" }}>
        {p.disclaimer} · <code>{spec.run_id}</code> ({spec.spec_version})
      </p>
    </div>
  );
}
