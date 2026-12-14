/** Shared interactive SVG chart renderer for `nami-chart-v1` specs inside Nami Web (Phase 74). */
import { ArrowLeftRight, Download, GitBranch, Maximize2, MessageSquare, ShieldAlert, Table as TableIcon, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import { fmtCoveragePct, fmtSignedMoney } from "../wealthFormat";
import type {
  AnalysisChartSpec,
  AnalysisComparisonResponse,
  MissingCaseOffer,
  SelectionContext,
  SensitivityHeatmapCell,
  WaterfallBarPoint
} from "./askApi";
import { exportChartSpecToCsv, exportChartSvgToPng } from "./exportChartPng";

export interface ChartSelectionEvent {
  kind: "bar" | "ticker" | "heatmap_cell" | "series" | "comparison_delta_bar";
  id: string;
  label: string;
  summary: string;
  contrarian?: boolean;
  isOther?: boolean;
  cell?: SensitivityHeatmapCell;
  bar?: WaterfallBarPoint;
  selectionContext: SelectionContext;
}

export interface ComparisonViewChange {
  groupBy?: "holding" | "factor";
  factorMethod?: "direct" | "shapley";
  swap?: boolean;
  expandOther?: boolean;
  currency?: string;
  baselineRunId?: string;
  targetRunId?: string;
  comparisonMode?: "pairwise" | "multi_case" | "matrix_2x2";
  sortMetric?: "smallest_loss" | "largest_loss" | "signed_pnl";
}

const ALL_NINE_CURRENCIES = ["USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF"] as const;

/** Adaptive AA-contrast heatmap palette: always pairs dark saturated fills with #ffffff text
 * and light pastel fills with #0f172a text — never dark labels on dark red in either theme. */
export function heatmapCellStyle(pnlPct: number, maxAbs: number): { fill: string; textColor: string; mutedColor: string } {
  const ratio = Math.min(1, Math.abs(pnlPct) / Math.max(0.02, maxAbs));
  if (pnlPct < 0) {
    if (ratio >= 0.68) return { fill: "#991b1b", textColor: "#ffffff", mutedColor: "#fecaca" };
    if (ratio >= 0.42) return { fill: "#b91c1c", textColor: "#ffffff", mutedColor: "#fee2e2" };
    if (ratio >= 0.22) return { fill: "#dc2626", textColor: "#ffffff", mutedColor: "#fee2e2" };
    if (ratio >= 0.08) return { fill: "#fecaca", textColor: "#0f172a", mutedColor: "#450a0a" };
    return { fill: "#fee2e2", textColor: "#0f172a", mutedColor: "#450a0a" };
  }
  if (pnlPct > 0) {
    if (ratio >= 0.68) return { fill: "#065f46", textColor: "#ffffff", mutedColor: "#d1fae5" };
    if (ratio >= 0.42) return { fill: "#047857", textColor: "#ffffff", mutedColor: "#d1fae5" };
    if (ratio >= 0.22) return { fill: "#059669", textColor: "#ffffff", mutedColor: "#ecfdf5" };
    if (ratio >= 0.08) return { fill: "#bbf7d0", textColor: "#0f172a", mutedColor: "#064e3b" };
    return { fill: "#dcfce7", textColor: "#0f172a", mutedColor: "#064e3b" };
  }
  return { fill: "#e2e8f0", textColor: "#0f172a", mutedColor: "#334155" };
}

export function AnalysisChartCard({
  spec,
  analysisId,
  comparison = null,
  compact = false,
  selectedMarkId,
  onSelectMark,
  onExplainSelection,
  onBranchFromCell,
  onCompareSelection,
  onReviewSelection,
  onChangeComparisonView,
  onRunMissingCase,
  onAskInteraction
}: {
  spec: AnalysisChartSpec;
  analysisId?: string | null;
  comparison?: AnalysisComparisonResponse | null;
  compact?: boolean;
  selectedMarkId?: string | null;
  onSelectMark?: (sel: ChartSelectionEvent) => void;
  onExplainSelection?: (sel: ChartSelectionEvent) => void;
  onBranchFromCell?: (cell: SensitivityHeatmapCell, ctx: SelectionContext) => void;
  onCompareSelection?: (sel: ChartSelectionEvent) => void;
  onReviewSelection?: (sel: ChartSelectionEvent) => void;
  onChangeComparisonView?: (change: ComparisonViewChange) => void;
  onRunMissingCase?: (offer: MissingCaseOffer) => void;
  onAskInteraction?: () => void;
}) {
  const { lang } = useLanguage();
  const svgRef = useRef<SVGSVGElement | null>(null);
  const [showTable, setShowTable] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [selected, setSelected] = useState<ChartSelectionEvent | null>(null);
  const [exportErr, setExportErr] = useState<string | null>(null);
  const [showInteraction, setShowInteraction] = useState(false);
  const [showFullPrecision, setShowFullPrecision] = useState(false);
  const [multiSubView, setMultiSubView] = useState<"matrix" | "ranked" | "bars">("matrix");

  // Clear local selection when the chart or run changes so stale marks never bleed across runs.
  useEffect(() => {
    setSelected(null);
  }, [spec.chart_id, spec.run_id]);

  function makeContext(
    markType: string,
    markId: string,
    cell?: SensitivityHeatmapCell
  ): SelectionContext {
    const br = spec.comparison_bridge;
    return {
      analysis_id: analysisId ?? null,
      run_id: spec.run_id,
      chart_id: spec.chart_id,
      chart_version: typeof spec.chart_version === "number" ? spec.chart_version : 1,
      mark_type: markType,
      mark_id: markId,
      row_idx: cell ? cell.row_idx : null,
      col_idx: cell ? cell.col_idx : null,
      x_factor: cell ? cell.x_factor : null,
      x_shock_native: cell ? cell.x_shock_native : null,
      y_factor: cell ? cell.y_factor : null,
      y_shock_native: cell ? cell.y_shock_native : null,
      comparison_id: br?.comparison_id ?? comparison?.comparison_id ?? null,
      baseline_run_id: br?.baseline_run_id ?? comparison?.baseline_run_id ?? null,
      target_run_id: br?.target_run_id ?? comparison?.target_run_id ?? null
    };
  }

  function pick(ev: ChartSelectionEvent) {
    setSelected(ev);
    onSelectMark?.(ev);
  }

  async function handlePng() {
    setExportErr(null);
    if (!svgRef.current) return;
    try {
      await exportChartSvgToPng(svgRef.current, `${spec.run_id}-${spec.chart_type}`, spec);
    } catch (e) {
      setExportErr(e instanceof Error ? e.message : "PNG export failed.");
    }
  }

  const p = spec.provenance;
  const ccy = spec.reporting_currency;
  const activeSelId = selected?.id ?? selectedMarkId ?? null;

  function renderChartVisual(isExpandedView: boolean) {
    if (spec.data_requirement) {
      return (
        <div className="wm-alert" role="status" style={{ marginTop: 8, fontSize: "0.8rem" }}>
          <strong>{lang === "ja" ? "データ要件" : "Data required"}:</strong> {spec.data_requirement}
        </div>
      );
    }

    if (spec.comparison_bridge && spec.waterfall_bars.length > 0) {
      const br = spec.comparison_bridge;
      const matrix = comparison?.matrix ?? br.matrix ?? null;
      const ranking = comparison?.ranking ?? br.ranking ?? null;
      const missingOffers = comparison?.missing_case_offers ?? br.missing_case_offers ?? [];
      const staleIds = comparison?.stale_or_missing_run_ids ?? [];
      const seriesPts = spec.series[0]?.points ?? [];
      const isMultiCase = Boolean(matrix || (ranking && ranking.rows.length >= 3));
      const effectiveSubView: "matrix" | "ranked" | "bars" =
        multiSubView === "matrix" && !matrix ? "ranked" : multiSubView;
      const bars = spec.waterfall_bars;
      const W = 660;
      const rowH = 30;
      const H = Math.max(185, bars.length * rowH + 38);
      const padL = 148;
      const padR = 164;
      const trackW = W - padL - padR;
      const lo = Math.min(0, spec.value_domain[0] ?? -0.05);
      const hi = Math.max(0.005, spec.value_domain[1] ?? 0.05);
      const span = Math.max(1e-6, hi - lo);
      const toX = (v: number) => padL + ((v - lo) / span) * trackW;
      const zeroX = toX(0);
      const fmtVal = (rep: number | null | undefined, pct: number | null | undefined, signed = true) => {
        const ppDigits = showFullPrecision ? 4 : 2;
        if (rep != null) {
          const m = signed ? fmtSignedMoney(rep, ccy, false) : fmtSignedMoney(rep, ccy, false);
          if (pct != null) {
            return `${m} (${pct >= 0 && signed ? "+" : ""}${(pct * 100).toFixed(ppDigits)}%)`;
          }
          return m;
        }
        return pct != null ? `${pct >= 0 && signed ? "+" : ""}${(pct * 100).toFixed(ppDigits)}%` : "—";
      };

      const renderSharedScaleBars = () => {
        if (seriesPts.length < 2) return null;
        const maxMag = Math.max(...seriesPts.map((pt) => Math.abs(pt.value)), 0.02);
        const minV = Math.min(0, ...seriesPts.map((pt) => pt.value)) * 1.15;
        const maxV = Math.max(0.005, ...seriesPts.map((pt) => pt.value)) * 1.15;
        const sp = Math.max(1e-6, maxV - minV);
        const bw = 640;
        const bh = Math.max(120, seriesPts.length * 32 + 32);
        const bPadL = 178;
        const bPadR = 148;
        const bTrack = bw - bPadL - bPadR;
        const bx = (v: number) => bPadL + ((v - minV) / sp) * bTrack;
        const zX = bx(0);
        return (
          <svg
            className="wm-svg"
            viewBox={`0 0 ${bw} ${bh}`}
            role="img"
            aria-label={lang === "ja" ? "全ケース共通スケール比較バー" : "Shared-scale paired case comparison"}
            style={{ marginBottom: 8 }}
          >
            <line x1={zX} y1={14} x2={zX} y2={bh - 8} stroke="var(--line-strong)" strokeDasharray="3 3" />
            <text x={zX} y={10} textAnchor="middle" fill="var(--muted)" fontSize={9.5}>
              0%
            </text>
            {seriesPts.map((pt, idx) => {
              const y = 18 + idx * 32;
              const x1 = Math.min(zX, bx(pt.value));
              const x2 = Math.max(zX, bx(pt.value));
              const w = Math.max(4, x2 - x1);
              const isWinner = ranking?.winner_run_id === pt.id;
              const isActiveSide = pt.id === br.baseline_run_id || pt.id === br.target_run_id;
              const fill = isWinner ? "var(--accent)" : pt.value < 0 ? "var(--down)" : "var(--up)";
              const valStr =
                pt.secondary_value != null
                  ? `${fmtSignedMoney(pt.secondary_value, ccy, false)} (${(pt.value * 100).toFixed(showFullPrecision ? 4 : 2)}%)`
                  : `${(pt.value * 100).toFixed(showFullPrecision ? 4 : 2)}%`;
              const shortL = pt.label.length > 26 ? `${pt.label.slice(0, 25)}…` : pt.label;
              const activate = () => {
                if (onChangeComparisonView && pt.id !== br.baseline_run_id) {
                  onChangeComparisonView({ baselineRunId: br.baseline_run_id, targetRunId: pt.id });
                }
              };
              return (
                <g
                  key={pt.id}
                  tabIndex={0}
                  role="button"
                  aria-label={`${pt.label}: ${valStr}`}
                  style={{ cursor: "pointer" }}
                  onClick={activate}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      activate();
                    }
                  }}
                >
                  <rect
                    x={0}
                    y={y - 3}
                    width={bw}
                    height={28}
                    rx={4}
                    fill={isActiveSide ? "var(--surface-2)" : "transparent"}
                    fillOpacity={isActiveSide ? 0.45 : 0}
                  />
                  <text
                    x={bPadL - 8}
                    y={y + 15}
                    textAnchor="end"
                    fill="var(--text)"
                    fontSize={10.8}
                    fontWeight={isWinner || isActiveSide ? 700 : 400}
                  >
                    {shortL}
                  </text>
                  <rect
                    x={x1}
                    y={y + 1}
                    width={w}
                    height={19}
                    rx={3}
                    fill={fill}
                    opacity={maxMag > 0 ? 0.92 : 0.7}
                  />
                  <text x={bw - bPadR + 8} y={y + 15} textAnchor="start" fill="var(--muted)" fontSize={10.5}>
                    {valStr}
                  </text>
                </g>
              );
            })}
          </svg>
        );
      };

      return (
        <div>
          {staleIds.length > 0 ? (
            <div className="wm-alert" role="status" style={{ marginBottom: 8, fontSize: "0.75rem" }}>
              <strong>{lang === "ja" ? "一部の保存ケースが欠落:" : "Stale / missing comparison member(s):"}</strong>{" "}
              <code>{staleIds.join(", ")}</code>{" "}
              {lang === "ja"
                ? "（別のケースへ自動置換していません）"
                : "(reported explicitly without substituting another run)."}
            </div>
          ) : null}

          {isMultiCase ? (
            <div
              className="ask-multi-card"
              data-testid="phase76-multi-comparison"
            >
              {/* Direct answer banner above the compact matrix / ranking */}
              <div className="wm-inline-row" style={{ justifyContent: "space-between", flexWrap: "wrap", gap: 6 }}>
                <div style={{ fontSize: "0.82rem" }}>
                  <span className="meta-pill" style={{ marginRight: 6, fontSize: "0.68rem" }}>
                    {lang === "ja" ? "仮説試算" : "Hypothetical"}
                  </span>
                  {matrix ? (
                    <strong>
                      {lang === "ja"
                        ? `${matrix.rows.length}×${matrix.cols.length} マッチド比較（${ccy}）`
                        : `${matrix.rows.length}×${matrix.cols.length} Matched Portfolio × Assumptions (${ccy})`}
                    </strong>
                  ) : ranking ? (
                    <strong>
                      {lang === "ja"
                        ? `最小損失ケース: ${ranking.winner_label}`
                        : `Smallest loss: ${ranking.winner_label}`}
                    </strong>
                  ) : null}
                </div>
                <div className="wm-inline-row" style={{ gap: 5, flexWrap: "wrap" }}>
                  {matrix ? (
                    <button
                      type="button"
                      className={`wm-tab${effectiveSubView === "matrix" ? " is-active" : ""}`}
                      style={{ fontSize: "0.72rem", padding: "2px 7px" }}
                      onClick={() => setMultiSubView("matrix")}
                    >
                      {lang === "ja" ? "マトリクス" : "Matrix"}
                    </button>
                  ) : null}
                  {ranking ? (
                    <button
                      type="button"
                      className={`wm-tab${effectiveSubView === "ranked" ? " is-active" : ""}`}
                      style={{ fontSize: "0.72rem", padding: "2px 7px" }}
                      onClick={() => setMultiSubView("ranked")}
                    >
                      {lang === "ja" ? "順位表" : "Ranked"}
                    </button>
                  ) : null}
                  {seriesPts.length >= 2 ? (
                    <button
                      type="button"
                      className={`wm-tab${effectiveSubView === "bars" ? " is-active" : ""}`}
                      style={{ fontSize: "0.72rem", padding: "2px 7px" }}
                      onClick={() => setMultiSubView("bars")}
                    >
                      {lang === "ja" ? "比較バー" : "Paired Bars"}
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="ghost-button"
                    style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                    onClick={() => setShowFullPrecision((v) => !v)}
                  >
                    {showFullPrecision
                      ? lang === "ja"
                        ? "簡易桁"
                        : "2dp"
                      : lang === "ja"
                        ? "高精度"
                        : "Full precision"}
                  </button>
                </div>
              </div>

              {/* Direct matched answer pills */}
              {matrix && matrix.portfolio_effects_by_col.length > 0 ? (
                <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", fontSize: "0.76rem" }}>
                  {matrix.portfolio_effects_by_col.map((ef) => (
                    <button
                      key={ef.key}
                      type="button"
                      className={`meta-pill ${ef.available ? ((ef.delta_pct ?? 0) >= 0 ? "up" : "down") : ""}`}
                      style={{ cursor: ef.available && ef.from_run_id && ef.to_run_id ? "pointer" : "default", fontWeight: 600 }}
                      disabled={!ef.available || !ef.from_run_id || !ef.to_run_id || !onChangeComparisonView}
                      onClick={() => {
                        if (ef.from_run_id && ef.to_run_id && onChangeComparisonView) {
                          onChangeComparisonView({ baselineRunId: ef.from_run_id, targetRunId: ef.to_run_id });
                        }
                      }}
                    >
                      {ef.label}:{" "}
                      {ef.available
                        ? ef.delta_reporting != null
                          ? fmtSignedMoney(ef.delta_reporting, ccy, false)
                          : `${(ef.delta_pct ?? 0) >= 0 ? "+" : ""}${((ef.delta_pct ?? 0) * 100).toFixed(showFullPrecision ? 4 : 2)} pp`
                        : lang === "ja"
                          ? "未計算"
                          : "Unavailable"}
                    </button>
                  ))}
                  {matrix.interaction ? (
                    <button
                      type="button"
                      className="ghost-button"
                      data-testid="btn-why-interaction"
                      style={{ fontSize: "0.73rem", padding: "3px 8px" }}
                      onClick={() => {
                        setShowInteraction((v) => !v);
                        onAskInteraction?.();
                      }}
                    >
                      {lang === "ja"
                        ? `なぜ変更後の前提では効果が小さい？（$0 · ${matrix.interaction.delta_reporting != null ? fmtSignedMoney(matrix.interaction.delta_reporting, ccy, false) : `${(matrix.interaction.delta_pct * 100).toFixed(2)} pp`}）`
                        : `Why is the trim less effective here? ($0 · ${matrix.interaction.delta_reporting != null ? fmtSignedMoney(matrix.interaction.delta_reporting, ccy, false) : `${(matrix.interaction.delta_pct * 100).toFixed(2)} pp`})`}
                    </button>
                  ) : null}
                </div>
              ) : null}

              {/* Expandable interaction explanation (-S$14.83 + underlying PLTR contributions) */}
              {showInteraction && matrix?.interaction ? (
                <div
                  role="region"
                  aria-label={lang === "ja" ? "交互作用の詳細説明" : "Interaction explanation"}
                  data-testid="interaction-detail-panel"
                  style={{
                    fontSize: "0.76rem",
                    padding: "7px 9px",
                    border: "1px solid var(--line)",
                    borderRadius: 6,
                    background: "var(--surface)"
                  }}
                >
                  <p style={{ margin: "0 0 4px" }}>
                    <strong>
                      {lang === "ja" ? "交互作用 (D−B) − (C−A):" : "Interaction (D−B) − (C−A):"}
                    </strong>{" "}
                    {matrix.interaction.delta_reporting != null
                      ? fmtSignedMoney(matrix.interaction.delta_reporting, ccy, false)
                      : ""}{" "}
                    ({`${matrix.interaction.delta_pct >= 0 ? "+" : ""}${(matrix.interaction.delta_pct * 100).toFixed(showFullPrecision ? 6 : 4)} pp`})
                    {" · "}
                    {lang === "ja" ? "合算効果 (D−A):" : "Combined (D−A):"}{" "}
                    {matrix.interaction.combined_reporting != null
                      ? fmtSignedMoney(matrix.interaction.combined_reporting, ccy, false)
                      : `${(matrix.interaction.combined_pct * 100).toFixed(2)} pp`}
                  </p>
                  <p style={{ margin: "0 0 4px" }}>{matrix.interaction.explanation_markdown}</p>
                  {matrix.interaction.key_ticker ? (
                    <p className="muted" style={{ margin: 0 }}>
                      <code>{matrix.interaction.key_ticker}</code>:{" "}
                      {fmtVal(matrix.interaction.key_ticker_col0_reporting, matrix.interaction.key_ticker_col0_pct)} →{" "}
                      {fmtVal(matrix.interaction.key_ticker_col1_reporting, matrix.interaction.key_ticker_col1_pct)}
                    </p>
                  ) : null}
                </div>
              ) : null}

              {/* Compact 2×2 Matrix View */}
              {effectiveSubView === "matrix" && matrix ? (
                <TableScroll>
                  <table className="data-table" style={{ fontSize: "0.75rem" }}>
                    <thead>
                      <tr>
                        <th>
                          {matrix.row_dimension_label} \ {matrix.col_dimension_label}
                        </th>
                        {matrix.cols.map((col) => (
                          <th key={col.key} className="num">
                            {col.label}
                          </th>
                        ))}
                        <th className="num">{lang === "ja" ? "ショック差 (列差)" : "Shock effect"}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {matrix.rows.map((row, rowIdx) => {
                        const rowDiff = matrix.shock_effects_by_row[rowIdx];
                        return (
                          <tr key={row.key}>
                            <td>
                              <strong>{row.label}</strong>
                            </td>
                            {matrix.cols.map((col, colIdx) => {
                              const cell = matrix.cells.find(
                                (c) => c.row_idx === rowIdx && c.col_idx === colIdx
                              );
                              if (!cell || !cell.available) {
                                const offer = cell?.missing_offer ?? missingOffers[0];
                                return (
                                  <td key={col.key} className="num">
                                    <span className="meta-pill" style={{ marginRight: 4 }}>
                                      {lang === "ja" ? "未計算" : "Missing"}
                                    </span>
                                    {offer && onRunMissingCase ? (
                                      <button
                                        type="button"
                                        className="primary-button"
                                        data-testid="btn-run-missing-case"
                                        style={{ fontSize: "0.7rem", padding: "3px 7px", marginTop: 3 }}
                                        onClick={() => onRunMissingCase(offer)}
                                        title={`${offer.position_diff_summary} · Locks: ${offer.preserved_locks.join(", ") || "none"} · $0`}
                                      >
                                        {lang === "ja" ? "不足ケースを実行 ($0)" : "Run missing case ($0)"}
                                      </button>
                                    ) : null}
                                  </td>
                                );
                              }
                              const isActiveCell =
                                cell.run_id === br.baseline_run_id || cell.run_id === br.target_run_id;
                              return (
                                <td key={col.key} className="num">
                                  <button
                                    type="button"
                                    className="ghost-button"
                                    style={{
                                      fontSize: "0.74rem",
                                      padding: "2px 5px",
                                      fontWeight: isActiveCell ? 700 : 500,
                                      borderColor: isActiveCell ? "var(--accent)" : undefined
                                    }}
                                    onClick={() => {
                                      if (cell.run_id && onChangeComparisonView && cell.run_id !== br.baseline_run_id) {
                                        onChangeComparisonView({
                                          baselineRunId: br.baseline_run_id,
                                          targetRunId: cell.run_id
                                        });
                                      }
                                    }}
                                  >
                                    {fmtVal(cell.pnl_reporting, cell.pnl_pct)}
                                  </button>
                                </td>
                              );
                            })}
                            <td className="num">
                              {rowDiff?.available ? (
                                <button
                                  type="button"
                                  className="ghost-button"
                                  style={{ fontSize: "0.73rem", padding: "2px 5px" }}
                                  onClick={() => {
                                    if (rowDiff.from_run_id && rowDiff.to_run_id && onChangeComparisonView) {
                                      onChangeComparisonView({
                                        baselineRunId: rowDiff.from_run_id,
                                        targetRunId: rowDiff.to_run_id
                                      });
                                    }
                                  }}
                                >
                                  {rowDiff.delta_reporting != null
                                    ? fmtSignedMoney(rowDiff.delta_reporting, ccy, false)
                                    : `${((rowDiff.delta_pct ?? 0) * 100).toFixed(2)} pp`}
                                </button>
                              ) : (
                                <span className="muted">—</span>
                              )}
                            </td>
                          </tr>
                        );
                      })}
                      <tr>
                        <td>
                          <strong>{lang === "ja" ? "ポートフォリオ差 (行差)" : "Trim / allocation effect"}</strong>
                        </td>
                        {matrix.cols.map((col, colIdx) => {
                          const colDiff = matrix.portfolio_effects_by_col[colIdx];
                          return (
                            <td key={col.key} className="num">
                              {colDiff?.available ? (
                                <button
                                  type="button"
                                  className="ghost-button"
                                  style={{ fontSize: "0.73rem", padding: "2px 5px", fontWeight: 700 }}
                                  onClick={() => {
                                    if (colDiff.from_run_id && colDiff.to_run_id && onChangeComparisonView) {
                                      onChangeComparisonView({
                                        baselineRunId: colDiff.from_run_id,
                                        targetRunId: colDiff.to_run_id
                                      });
                                    }
                                  }}
                                >
                                  {colDiff.delta_reporting != null
                                    ? fmtSignedMoney(colDiff.delta_reporting, ccy, false)
                                    : `${((colDiff.delta_pct ?? 0) * 100).toFixed(2)} pp`}
                                </button>
                              ) : (
                                <span className="muted">{lang === "ja" ? "未計算" : "Unavailable"}</span>
                              )}
                            </td>
                          );
                        })}
                        <td className="num">
                          {matrix.interaction ? (
                            <strong>
                              {matrix.interaction.delta_reporting != null
                                ? fmtSignedMoney(matrix.interaction.delta_reporting, ccy, false)
                                : `${(matrix.interaction.delta_pct * 100).toFixed(2)} pp`}
                            </strong>
                          ) : (
                            <span className="muted">—</span>
                          )}
                        </td>
                      </tr>
                    </tbody>
                  </table>
                </TableScroll>
              ) : null}

              {/* Ranked Comparison Table View */}
              {effectiveSubView === "ranked" && ranking ? (
                <div>
                  <p style={{ margin: "0 0 6px", fontSize: "0.76rem" }}>
                    <strong>
                      {ranking.has_tie_for_first
                        ? lang === "ja"
                          ? `同率1位 (${ranking.tied_winner_ids.length}ケース)`
                          : `Tied for #1 (${ranking.tied_winner_ids.length} cases)`
                        : lang === "ja"
                          ? `#1 ${ranking.winner_label} が2位（${ranking.runner_up_label ?? "—"}）を ${ranking.lead_over_runner_up_reporting != null ? fmtSignedMoney(ranking.lead_over_runner_up_reporting, ccy, false) : `${((ranking.lead_over_runner_up_pct ?? 0) * 100).toFixed(2)} pp`} 上回る`
                          : `#1 ${ranking.winner_label} leads #2 ${ranking.runner_up_label ?? "—"} by ${ranking.lead_over_runner_up_reporting != null ? fmtSignedMoney(ranking.lead_over_runner_up_reporting, ccy, false) : `${((ranking.lead_over_runner_up_pct ?? 0) * 100).toFixed(2)} pp`}`}
                    </strong>
                    {ranking.winner_vs_runner_up_diff_summary ? (
                      <span className="muted"> — {ranking.winner_vs_runner_up_diff_summary}</span>
                    ) : null}
                  </p>
                  <TableScroll>
                    <table className="data-table" style={{ fontSize: "0.75rem" }}>
                      <thead>
                        <tr>
                          <th>#</th>
                          <th>{lang === "ja" ? "ケース" : "Case"}</th>
                          <th className="num">{lang === "ja" ? `損益 (${ccy})` : `P&L (${ccy})`}</th>
                          <th className="num">{lang === "ja" ? "1位との差" : "Gap vs #1"}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {ranking.rows.map((r) => (
                          <tr key={r.run_id}>
                            <td>
                              {r.rank}
                              {r.is_tied_with_prev ? "=" : ""}
                            </td>
                            <td>
                              <button
                                type="button"
                                className="ghost-button"
                                style={{ fontSize: "0.74rem", padding: "1px 4px", textAlign: "left" }}
                                onClick={() => {
                                  if (onChangeComparisonView && r.run_id !== br.baseline_run_id) {
                                    onChangeComparisonView({
                                      baselineRunId: br.baseline_run_id,
                                      targetRunId: r.run_id
                                    });
                                  }
                                }}
                              >
                                {r.distinguishable_label}
                              </button>
                            </td>
                            <td className="num">{fmtVal(r.pnl_reporting, r.pnl_pct)}</td>
                            <td className="num">
                              {r.rank === 1
                                ? lang === "ja"
                                  ? "最良"
                                  : "Best"
                                : r.gap_vs_best_reporting != null
                                  ? fmtSignedMoney(r.gap_vs_best_reporting, ccy, false)
                                  : `${((r.gap_vs_best_pct ?? 0) * 100).toFixed(2)} pp`}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </TableScroll>
                </div>
              ) : null}

              {/* Shared-Scale Paired Bar View */}
              {effectiveSubView === "bars" ? renderSharedScaleBars() : null}

              {/* Missing case details banner */}
              {missingOffers.length > 0 && effectiveSubView !== "matrix" && onRunMissingCase ? (
                <div className="wm-inline-row" style={{ justifyContent: "space-between", flexWrap: "wrap", gap: 6, fontSize: "0.74rem" }}>
                  <span className="muted">
                    {lang === "ja"
                      ? `欠損ケース: ${missingOffers[0].label}（ロック維持: ${missingOffers[0].preserved_locks.join(", ") || "なし"} · $0）`
                      : `Missing cell: ${missingOffers[0].label} (locks: ${missingOffers[0].preserved_locks.join(", ") || "none"} · $0)`}
                  </span>
                  <button
                    type="button"
                    className="primary-button"
                    style={{ fontSize: "0.72rem", padding: "3px 8px" }}
                    onClick={() => onRunMissingCase(missingOffers[0])}
                  >
                    {lang === "ja" ? "不足ケースを実行 ($0)" : "Run the missing case ($0)"}
                  </button>
                </div>
              ) : null}
            </div>
          ) : null}

          <div
            className="wm-mtm-bar"
            style={{
              marginBottom: 8,
              padding: "8px 10px",
              flexDirection: "column",
              alignItems: "stretch",
              gap: 6
            }}
          >
            <div className="wm-inline-row" style={{ justifyContent: "space-between", flexWrap: "wrap", gap: 6 }}>
              <div style={{ fontSize: "0.82rem" }}>
                <strong>{br.baseline_label}</strong>{" "}
                <span className="muted">
                  ({br.baseline_pnl_reporting != null
                    ? fmtSignedMoney(br.baseline_pnl_reporting, ccy, false)
                    : `${(br.baseline_pnl_pct * 100).toFixed(2)}%`})
                </span>{" "}
                → <strong>{br.target_label}</strong>{" "}
                <span className="muted">
                  ({br.target_pnl_reporting != null
                    ? fmtSignedMoney(br.target_pnl_reporting, ccy, false)
                    : `${(br.target_pnl_pct * 100).toFixed(2)}%`})
                </span>
              </div>
              <span
                className={`meta-pill ${br.delta_pnl_pct > 1e-8 ? "up" : br.delta_pnl_pct < -1e-8 ? "down" : ""}`}
                style={{ fontWeight: 700, fontSize: "0.78rem" }}
              >
                {br.delta_pnl_reporting != null ? `${fmtSignedMoney(br.delta_pnl_reporting, ccy, false)} · ` : ""}
                {`${br.delta_pnl_pct >= 0 ? "+" : ""}${(br.delta_pnl_pct * 100).toFixed(4)} pp`}
              </span>
            </div>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", flexWrap: "wrap", gap: 6, fontSize: "0.73rem" }}>
              <span className="muted">{br.direction_note}</span>
              {br.only_shocks_changed ? (
                <span className="meta-pill">
                  {lang === "ja" ? "ショックのみ変更（保有・日付・為替同一）" : "Only shocks changed (scope, dates & FX fixed)"}
                </span>
              ) : null}
            </div>

            {onChangeComparisonView ? (
              <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", marginTop: 2 }}>
                <button
                  type="button"
                  className={`wm-tab${br.active_group_by !== "factor" ? " is-active" : ""}`}
                  style={{ fontSize: "0.74rem", padding: "3px 8px" }}
                  onClick={() => onChangeComparisonView({ groupBy: "holding" })}
                >
                  {lang === "ja" ? "銘柄別" : "Holdings"}
                </button>
                <button
                  type="button"
                  className={`wm-tab${br.active_group_by === "factor" ? " is-active" : ""}`}
                  style={{ fontSize: "0.74rem", padding: "3px 8px" }}
                  onClick={() => onChangeComparisonView({ groupBy: "factor", factorMethod: "direct" })}
                >
                  {lang === "ja" ? "ファクター別" : "Factors"}
                </button>
                {br.active_group_by === "factor" && br.has_shapley ? (
                  <button
                    type="button"
                    className={`wm-tab${br.active_factor_method === "shapley" ? " is-active" : ""}`}
                    style={{ fontSize: "0.74rem", padding: "3px 8px" }}
                    onClick={() =>
                      onChangeComparisonView({
                        groupBy: "factor",
                        factorMethod: br.active_factor_method === "shapley" ? "direct" : "shapley"
                      })
                    }
                  >
                    {br.active_factor_method === "shapley"
                      ? lang === "ja"
                        ? "直接寄与へ切替"
                        : "Direct delta"
                      : "Shapley"}
                  </button>
                ) : null}
                <button
                  type="button"
                  className="ghost-button"
                  style={{ fontSize: "0.74rem", padding: "3px 8px" }}
                  onClick={() => onChangeComparisonView({ swap: true })}
                >
                  <ArrowLeftRight size={12} aria-hidden="true" /> {lang === "ja" ? "A↔B入替" : "Swap A ↔ B"}
                </button>
                {br.other_children.length > 0 || br.other_expanded ? (
                  <button
                    type="button"
                    className="ghost-button"
                    style={{ fontSize: "0.74rem", padding: "3px 8px" }}
                    onClick={() => onChangeComparisonView({ expandOther: !br.other_expanded })}
                  >
                    {br.other_expanded
                      ? lang === "ja"
                        ? "その他を折りたたむ"
                        : "Collapse Other"
                      : lang === "ja"
                        ? `その他を展開 (${br.other_children.length})`
                        : `Expand Other (${br.other_children.length})`}
                  </button>
                ) : null}
                <select
                  aria-label={lang === "ja" ? "比較表示通貨" : "Comparison display currency"}
                  value={ccy}
                  onChange={(e) => onChangeComparisonView({ currency: e.target.value })}
                  style={{ fontSize: "0.74rem", padding: "3px 6px", width: "auto" }}
                >
                  {ALL_NINE_CURRENCIES.map((c) => (
                    <option key={c} value={c}>
                      {c}
                    </option>
                  ))}
                </select>
              </div>
            ) : null}
          </div>

          <svg
            ref={isExpandedView ? undefined : svgRef}
            className="wm-svg"
            viewBox={`0 0 ${W} ${H}`}
            role="img"
            aria-label={spec.title}
          >
            <line x1={zeroX} y1={16} x2={zeroX} y2={H - 10} stroke="var(--line-strong)" strokeDasharray="3 3" />
            <text x={zeroX} y={11} textAnchor="middle" fill="var(--muted)" fontSize={10}>
              0%
            </text>
            {bars.map((b, idx) => {
              const y = 20 + idx * rowH;
              const x1 = toX(Math.min(b.start_pct, b.end_pct));
              const x2 = toX(Math.max(b.start_pct, b.end_pct));
              const w = Math.max(4, x2 - x1);
              const prev = idx > 0 ? bars[idx - 1] : null;
              const connX = !b.is_total && prev ? toX(b.start_pct) : null;
              const fill = b.is_total
                ? "var(--accent)"
                : b.is_residual
                  ? "var(--warn)"
                  : b.delta_pct > 1e-9
                    ? "var(--up)"
                    : b.delta_pct < -1e-9
                      ? "var(--down)"
                      : "var(--muted)";
              const ppTxt = b.is_total
                ? `${b.delta_pct >= 0 ? "+" : ""}${(b.delta_pct * 100).toFixed(2)}%`
                : `${b.delta_pct >= 0 ? "+" : ""}${(b.delta_pct * 100).toFixed(2)} pp`;
              const valTxt =
                b.delta_reporting != null
                  ? `${fmtSignedMoney(b.delta_reporting, ccy, false)} (${ppTxt})`
                  : ppTxt;
              const isSel = activeSelId === b.id;
              const shortLbl = b.label.length > 18 ? `${b.label.slice(0, 17)}…` : b.label;
              const displayLabel = `${shortLbl}${b.contrarian ? " ↕" : ""}`;
              const detailSummary =
                !b.is_total && b.baseline_reporting != null && b.target_reporting != null
                  ? `${b.label}: A ${fmtSignedMoney(b.baseline_reporting, ccy, false)} → B ${fmtSignedMoney(b.target_reporting, ccy, false)} (Δ ${valTxt})${b.contrarian ? " [contrarian offset]" : ""}`
                  : `${b.label}: ${valTxt}`;
              const selectBar = () => {
                if (b.is_total) return;
                pick({
                  kind: "comparison_delta_bar",
                  id: b.id,
                  label: b.label,
                  summary: detailSummary,
                  contrarian: Boolean(b.contrarian),
                  isOther: Boolean(b.is_other),
                  bar: b,
                  selectionContext: makeContext("comparison_delta_bar", b.id)
                });
              };
              return (
                <g
                  key={b.id}
                  tabIndex={b.is_total ? -1 : 0}
                  role={b.is_total ? undefined : "button"}
                  aria-pressed={b.is_total ? undefined : isSel}
                  aria-label={detailSummary}
                  style={{ cursor: b.is_total ? "default" : "pointer" }}
                  onClick={selectBar}
                  onKeyDown={(e) => {
                    if (!b.is_total && (e.key === "Enter" || e.key === " ")) {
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
                  {connX != null ? (
                    <line
                      x1={connX}
                      y1={y - 10}
                      x2={connX}
                      y2={y + 2}
                      stroke="var(--line)"
                      strokeDasharray="2 2"
                    />
                  ) : null}
                  <text
                    x={padL - 8}
                    y={y + 14}
                    textAnchor="end"
                    fill={b.is_total ? "var(--text)" : b.contrarian ? "var(--down)" : "var(--text)"}
                    fontSize={11}
                    fontWeight={isSel || b.is_total || b.contrarian ? 700 : 400}
                  >
                    {displayLabel}
                  </text>
                  <rect
                    x={x1}
                    y={y}
                    width={w}
                    height={19}
                    rx={3}
                    fill={fill}
                    opacity={b.is_total ? 0.88 : 1}
                    stroke={isSel ? "var(--text)" : b.contrarian ? "var(--text)" : "none"}
                    strokeWidth={isSel ? 2 : b.contrarian ? 1 : 0}
                    strokeDasharray={b.contrarian && !isSel ? "3 2" : undefined}
                  />
                  <text x={W - padR + 8} y={y + 14} textAnchor="start" fill="var(--muted)" fontSize={10.8}>
                    {valTxt}
                  </text>
                </g>
              );
            })}
          </svg>
        </div>
      );
    }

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
      const maxV =
        Math.max(0.05, ...pts.map((pt) => Math.max(Math.abs(pt.capital_weight), Math.abs(pt.risk_share)))) * 1.14;
      const toX = (v: number) => padL + (Math.max(0, v) / maxV) * plotW;
      const toY = (v: number) => padT + plotH - (Math.max(0, v) / maxV) * plotH;
      return (
        <svg ref={isExpandedView ? undefined : svgRef} className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={spec.title}>
          <rect x={padL} y={padT} width={plotW} height={plotH} fill="none" stroke="var(--line)" />
          <line
            x1={toX(0)}
            y1={toY(0)}
            x2={toX(maxV)}
            y2={toY(maxV)}
            stroke="var(--line-strong)"
            strokeDasharray="4 4"
          />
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
      const maxAbs = Math.max(0.02, ...hm.cells.map((c) => Math.abs(c.pnl_pct)));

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
              {hm.parent_exact_on_grid === false ? (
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
              <span style={{ width: 10, height: 10, borderRadius: 2, background: "#991b1b", display: "inline-block" }} />
              {lang === "ja" ? "大損失" : "Deep loss"}
              <span style={{ width: 10, height: 10, borderRadius: 2, background: "#fee2e2", border: "1px solid var(--line)", display: "inline-block", marginLeft: 4 }} />
              0%
              <span style={{ width: 10, height: 10, borderRadius: 2, background: "#065f46", display: "inline-block", marginLeft: 4 }} />
              {lang === "ja" ? "上昇" : "Gain"}
            </span>
            <span className="muted">
              ★ {lang === "ja" ? "最悪" : "Worst"} · ◆ {lang === "ja" ? "最良" : "Best"} ·{" "}
              {hm.parent_exact_on_grid === false
                ? lang === "ja"
                  ? "◎ 最近傍"
                  : "◎ Nearest"
                : lang === "ja"
                  ? "● 親ケース"
                  : "● Parent"}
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
                  ? "#fbbf24"
                  : c.is_exact_parent || c.is_nearest_parent
                    ? "#38bdf8"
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

  return (
    <div className="result-card" style={{ marginTop: 8 }}>
      <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "flex-start", gap: 8 }}>
        <div>
          <h4 style={{ margin: 0 }}>{spec.title}</h4>
          <p className="muted" style={{ margin: "2px 0 6px", fontSize: "0.78rem" }}>
            {spec.subtitle}
          </p>
        </div>
        <div className="wm-inline-row" style={{ gap: 5 }}>
          <button
            type="button"
            className="ghost-button"
            onClick={() => setExpanded(true)}
            title={lang === "ja" ? "チャートを拡大表示" : "Expand chart"}
            aria-label={lang === "ja" ? "チャートを拡大表示" : "Expand chart"}
          >
            <Maximize2 size={13} aria-hidden="true" />
          </button>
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

      <div className="wm-inline-row" style={{ gap: 5, marginBottom: 8, flexWrap: "wrap", fontSize: "0.72rem" }}>
        <span className="meta-pill">{p.scope_label}</span>
        <span className="meta-pill">
          {ccy}
          {p.presentation_only_fx_translated ? (lang === "ja" ? " (為替換算)" : " (FX translated)") : ""}
        </span>
        {p.horizon ? <span className="meta-pill">{p.horizon}</span> : null}
        {p.effective_pricing_date ? <span className="meta-pill">Px {p.effective_pricing_date}</span> : null}
        {p.effective_fx_date ? <span className="meta-pill">FX {p.effective_fx_date}</span> : null}
        {p.effective_factor_date ? <span className="meta-pill">Factor {p.effective_factor_date}</span> : null}
        {p.proxy_coverage_pct != null && p.proxy_coverage_pct > 0 ? (
          <span className="meta-pill">Proxy {fmtCoveragePct(p.proxy_coverage_pct)}</span>
        ) : null}
        {p.data_complete === false || p.valuation_unresolved ? (
          <span className="meta-pill down">
            {p.excluded_balance_count
              ? lang === "ja"
                ? `未含残高 ${p.excluded_balance_count}件`
                : `${p.excluded_balance_count} excluded balance(s)`
              : lang === "ja"
                ? "未解決重複あり"
                : "Incomplete / Unresolved"}
          </span>
        ) : null}
        {p.fx_verified === false ? (
          <span className="meta-pill down">{lang === "ja" ? "未検証FX" : "Unverified FX"}</span>
        ) : null}
        {p.unknown_value_count > 0 ? (
          <span className="meta-pill down">{p.unknown_value_count} unknown-value</span>
        ) : null}
      </div>

      {renderChartVisual(false)}

      {/* Selected mark details panel with explicit, non-mutating vs mutating controls */}
      {selected ? (
        <div
          className="wm-mtm-bar"
          style={{ marginTop: 8, flexDirection: "column", alignItems: "stretch", gap: 6, fontSize: "0.78rem" }}
          role="region"
          aria-label={lang === "ja" ? "選択マーク詳細" : "Selected mark details"}
        >
          <div className="wm-inline-row" style={{ justifyContent: "space-between", gap: 6 }}>
            <span>
              <strong>{lang === "ja" ? "選択中:" : "Selected:"}</strong> {selected.summary}
            </span>
            <button
              type="button"
              className="ghost-button"
              onClick={() => setSelected(null)}
              aria-label={lang === "ja" ? "選択解除" : "Clear selection"}
              style={{ padding: "2px 6px" }}
            >
              <X size={12} aria-hidden="true" />
            </button>
          </div>
          {selected.cell?.holding_impacts_pct && Object.keys(selected.cell.holding_impacts_pct).length > 0 ? (
            <div className="muted" style={{ fontSize: "0.73rem" }}>
              {lang === "ja" ? "主要銘柄寄与: " : "Top drivers: "}
              {Object.entries(selected.cell.holding_impacts_pct)
                .sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]))
                .slice(0, 4)
                .map(([tk, v]) => `${tk} ${v >= 0 ? "+" : ""}${(v * 100).toFixed(2)}pp`)
                .join(" · ")}
            </div>
          ) : null}
          <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap" }}>
            {onExplainSelection ? (
              <button
                type="button"
                className="primary-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onExplainSelection(selected)}
              >
                <MessageSquare size={12} aria-hidden="true" />{" "}
                {selected.contrarian
                  ? lang === "ja"
                    ? `${selected.label} が逆方向に動いた理由 ($0)`
                    : `Why did ${selected.label} move opposite? ($0)`
                  : lang === "ja"
                    ? "説明 ($0・変更なし)"
                    : "Explain ($0, read-only)"}
              </button>
            ) : null}
            {selected.isOther && onChangeComparisonView ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onChangeComparisonView({ expandOther: true })}
              >
                {lang === "ja" ? "その他を展開 ($0)" : "Expand Other ($0)"}
              </button>
            ) : null}
            {selected.cell && onBranchFromCell ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onBranchFromCell(selected.cell!, selected.selectionContext)}
              >
                <GitBranch size={12} aria-hidden="true" />{" "}
                {lang === "ja" ? "このセルで分岐作成" : "Branch from cell"}
              </button>
            ) : null}
            {onCompareSelection ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onCompareSelection(selected)}
              >
                {lang === "ja" ? "比較" : "Compare"}
              </button>
            ) : null}
            {onReviewSelection ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.74rem", padding: "4px 9px" }}
                onClick={() => onReviewSelection(selected)}
              >
                <ShieldAlert size={12} aria-hidden="true" />{" "}
                {lang === "ja" ? "前提チェック ($0)" : "Review ($0)"}
              </button>
            ) : null}
          </div>
        </div>
      ) : null}

      {spec.comparison_bridge && comparison ? (
        <details style={{ marginTop: 8, fontSize: "0.76rem" }}>
          <summary style={{ cursor: "pointer", fontWeight: 600 }}>
            {lang === "ja"
              ? `前提の差分と計算詳細（変更 ${comparison.driver_differences.length} 件）`
              : `Assumption diff & calculation details (${comparison.driver_differences.length} shock change${comparison.driver_differences.length === 1 ? "" : "s"})`}
          </summary>
          <div style={{ marginTop: 6, display: "flex", flexDirection: "column", gap: 6 }}>
            {comparison.driver_differences.length > 0 ? (
              <div>
                <strong>{lang === "ja" ? "変更されたショック:" : "Changed factor shocks:"}</strong>
                <ul style={{ margin: "4px 0 0 16px", padding: 0 }}>
                  {comparison.driver_differences.map((d) => (
                    <li key={d.key}>
                      <code>{d.key}</code> ({d.label}): {d.before_display} → <strong>{d.after_display}</strong>
                      {d.locked ? " [LOCKED]" : ""}
                    </li>
                  ))}
                </ul>
              </div>
            ) : (
              <p className="muted" style={{ margin: 0 }}>
                {lang === "ja" ? "ファクターショックに変更はありません。" : "No factor shocks differed between Case A and Case B."}
              </p>
            )}
            {comparison.comparability && comparison.comparability.differences.length > 0 ? (
              <div>
                <strong>{lang === "ja" ? "比較条件の差異:" : "Comparability notes:"}</strong>
                <ul style={{ margin: "4px 0 0 16px", padding: 0 }}>
                  {comparison.comparability.differences.map((note, i) => (
                    <li key={i}>{note}</li>
                  ))}
                </ul>
              </div>
            ) : null}
            {comparison.holdings_breakdown ? (
              <div className="muted">
                {lang === "ja" ? "照合:" : "Reconciliation:"}{" "}
                {comparison.holdings_breakdown.reconciled
                  ? lang === "ja"
                    ? "表示最小単位以内で一致"
                    : "Reconciled within 1 display minor unit"
                  : lang === "ja"
                    ? "残差あり"
                    : "Residual present"}
                {Math.abs(comparison.holdings_breakdown.residual_pct) > 1e-7
                  ? ` · Residual ${(comparison.holdings_breakdown.residual_pct * 100).toFixed(4)} pp`
                  : ""}
                {comparison.holdings_breakdown.rounding_residual_reporting != null &&
                Math.abs(comparison.holdings_breakdown.rounding_residual_reporting) > 1e-6
                  ? ` · Display rounding ${fmtSignedMoney(comparison.holdings_breakdown.rounding_residual_reporting, ccy, false)}`
                  : ""}
              </div>
            ) : null}
          </div>
        </details>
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

      {/* Expanded full-width chart modal */}
      {expanded ? (
        <div
          className="drawer-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={spec.title}
          onClick={() => setExpanded(false)}
          style={{ display: "flex", alignItems: "center", justifyContent: "center", padding: 16 }}
        >
          <div
            className="result-card"
            onClick={(e) => e.stopPropagation()}
            style={{ width: "min(980px, 96vw)", maxHeight: "90dvh", overflowY: "auto", padding: 16 }}
          >
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 10 }}>
              <div>
                <h3 style={{ margin: 0 }}>{spec.title}</h3>
                <p className="muted" style={{ margin: "2px 0 0", fontSize: "0.8rem" }}>
                  {p.scope_label} · {ccy} · {p.effective_pricing_date ?? "n/a"} · <code>{spec.run_id}</code>
                </p>
              </div>
              <button
                type="button"
                className="ghost-button"
                onClick={() => setExpanded(false)}
                aria-label={lang === "ja" ? "閉じる" : "Close expanded chart"}
              >
                <X size={16} aria-hidden="true" /> {lang === "ja" ? "閉じる" : "Close"}
              </button>
            </div>
            {renderChartVisual(true)}
          </div>
        </div>
      ) : null}
    </div>
  );
}
