/** Shared interactive SVG chart renderer for `nami-chart-v1` specs inside Nami Web (Phase 74). */
import { ArrowLeftRight, Download, GitBranch, Maximize2, MessageSquare, ShieldAlert, Table as TableIcon, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import { fmtCoveragePct, fmtSignedMoney } from "../wealthFormat";
import type {
  AnalysisChartSpec,
  AnalysisComparisonResponse,
  ComparisonMatrixCell,
  ComparisonThresholdRule,
  MissingCaseOffer,
  MultiMarketTestOffer,
  PositionSizingRequest,
  SelectionContext,
  SensitivityHeatmapCell,
  SizingVerificationReport,
  ThresholdRuleMutation,
  WaterfallBarPoint
} from "./askApi";
import { exportChartSpecToCsv, exportChartSvgToPng } from "./exportChartPng";

function isCellPresent(cell: ComparisonMatrixCell | undefined): boolean {
  if (!cell) return false;
  if (typeof cell.status === "string") return cell.status === "present";
  return Boolean(cell.available);
}

function sizeStepDecimals(inc: number): number {
  if (inc >= 1 - 1e-9) return 0;
  if (inc >= 0.1 - 1e-9) return 1;
  if (inc >= 0.01 - 1e-9) return 2;
  return 3;
}

function currencySymbolForSize(ccy: string): string {
  switch (ccy.trim().toUpperCase()) {
    case "JPY": return "¥";
    case "SGD": return "S$";
    case "HKD": return "HK$";
    case "EUR": return "€";
    case "GBP": return "£";
    case "CAD": return "C$";
    case "AUD": return "A$";
    case "CHF": return "CHF ";
    default: return "$";
  }
}

export function formatSizeUnitValue(
  val: number,
  unit: string,
  inc: number,
  ccy: string,
  lang: "en" | "ja"
): string {
  const dec = Math.max(2, sizeStepDecimals(inc));
  const intLike = Math.abs(val - Math.round(val)) < 1e-6 && inc >= 1 - 1e-9;
  const shDec = intLike ? 0 : Math.max(2, sizeStepDecimals(inc));
  switch (unit) {
    case "pct_of_holding":
      return `${val.toFixed(dec)}%`;
    case "weight_pp":
      return `${val.toFixed(dec)} pp`;
    case "cash": {
      const sym = currencySymbolForSize(ccy);
      const ccyDec = ccy.toUpperCase() === "JPY" ? 0 : 2;
      return `${sym}${val.toLocaleString("en-US", { minimumFractionDigits: ccyDec, maximumFractionDigits: ccyDec })}`;
    }
    case "shares":
      return lang === "ja"
        ? `${val.toFixed(shDec)}株`
        : shDec === 0 && Math.abs(val - 1) < 1e-6
          ? "1 share"
          : `${val.toFixed(shDec)} shares`;
    case "lots":
      return lang === "ja"
        ? `${val.toFixed(shDec)}単元`
        : shDec === 0 && Math.abs(val - 1) < 1e-6
          ? "1 lot"
          : `${val.toFixed(shDec)} lots`;
    default:
      return `${val.toFixed(dec)}%`;
  }
}

function sizeUnitInputHint(unit: string, ccy: string, lang: "en" | "ja"): string {
  switch (unit) {
    case "pct_of_holding":
      return "%";
    case "weight_pp":
      return "pp";
    case "cash":
      return ccy;
    case "shares":
      return lang === "ja" ? "株" : "shares";
    case "lots":
      return lang === "ja" ? "単元" : "lots";
    default:
      return unit;
  }
}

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
  referenceRunId?: string;
  comparisonMode?: "pairwise" | "multi_case" | "matrix" | "matrix_2x2";
  sortMetric?: "smallest_loss" | "largest_loss" | "signed_pnl";
  thresholdRules?: ComparisonThresholdRule[];
  thresholdMutation?: ThresholdRuleMutation;
  sizingRequest?: PositionSizingRequest;
  expectedSettingsVersion?: number | null;
  isPreview?: boolean;
  persist?: boolean;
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
  verificationReport = null,
  busy = false,
  compact = false,
  selectedMarkId,
  onSelectMark,
  onExplainSelection,
  onBranchFromCell,
  onCompareSelection,
  onReviewSelection,
  onChangeComparisonView,
  onRunMissingCase,
  onTestSizeAcrossMarkets,
  onAskInteraction
}: {
  spec: AnalysisChartSpec;
  analysisId?: string | null;
  comparison?: AnalysisComparisonResponse | null;
  verificationReport?: SizingVerificationReport | null;
  busy?: boolean;
  compact?: boolean;
  selectedMarkId?: string | null;
  onSelectMark?: (sel: ChartSelectionEvent) => void;
  onExplainSelection?: (sel: ChartSelectionEvent) => void;
  onBranchFromCell?: (cell: SensitivityHeatmapCell, ctx: SelectionContext) => void;
  onCompareSelection?: (sel: ChartSelectionEvent) => void;
  onReviewSelection?: (sel: ChartSelectionEvent) => void;
  onChangeComparisonView?: (change: ComparisonViewChange) => void;
  onRunMissingCase?: (offer: MissingCaseOffer) => void;
  onTestSizeAcrossMarkets?: (offer: MultiMarketTestOffer) => void;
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
  const [showMathDrawer, setShowMathDrawer] = useState(false);
  const [showLimitsForm, setShowLimitsForm] = useState(false);
  const [minSaveInput, setMinSaveInput] = useState("");
  const [maxCostInput, setMaxCostInput] = useState("");
  const [focusedPair, setFocusedPair] = useState<string | null>(null);
  const [multiSubView, setMultiSubView] = useState<"matrix" | "ranked" | "bars">("matrix");
  const [selectedBoundSide, setSelectedBoundSide] = useState<"lower" | "upper" | null>(null);
  const [previewSizeVal, setPreviewSizeVal] = useState<number | null>(null);
  const [previewInputRaw, setPreviewInputRaw] = useState<string>("");
  const [previewInputInvalid, setPreviewInputInvalid] = useState<string | null>(null);
  const [showTestSizePreview, setShowTestSizePreview] = useState(false);
  const previewTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (previewTimerRef.current != null) window.clearTimeout(previewTimerRef.current);
    };
  }, []);

  // Sync active sizing preview default when position_sizing changes
  const activeSizing =
    comparison?.position_sizing ?? spec.comparison_bridge?.position_sizing ?? null;
  useEffect(() => {
    const defVal =
      activeSizing?.selected_preview?.size_value ??
      activeSizing?.recommended_point?.size_value ??
      activeSizing?.discrete_min ??
      null;
    const dec = sizeStepDecimals(activeSizing?.increment && activeSizing.increment > 0 ? activeSizing.increment : 0.01) || 2;
    setPreviewSizeVal(defVal);
    setPreviewInputRaw(defVal != null ? String(Number(defVal.toFixed(dec))) : "");
    setPreviewInputInvalid(null);
    setSelectedBoundSide(null);
    setShowTestSizePreview(false);
  }, [
    spec.chart_id,
    activeSizing?.status,
    activeSizing?.size_unit,
    activeSizing?.increment,
    activeSizing?.preview_id,
    activeSizing?.discrete_min,
    activeSizing?.discrete_max,
    activeSizing?.selected_preview?.size_value,
    activeSizing?.recommended_point?.size_value
  ]);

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
      const thresholdEval =
        comparison?.threshold_evaluation ??
        br.threshold_evaluation ??
        matrix?.threshold_evaluation ??
        null;
      const positionSizing = comparison?.position_sizing ?? br.position_sizing ?? null;
      const missingOffers = comparison?.missing_case_offers ?? br.missing_case_offers ?? [];
      const staleIds = comparison?.stale_or_missing_run_ids ?? [];
      const coverageWarnings = comparison?.coverage_warnings ?? [];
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
      const cleanZero = (v: number) => (Math.abs(v) < 1e-9 ? 0 : v);
      const fmtVal = (rep: number | null | undefined, pct: number | null | undefined, signed = true) => {
        const ppDigits = showFullPrecision ? 6 : 2;
        if (rep != null) {
          const r = cleanZero(rep);
          const m = fmtSignedMoney(r, ccy, false);
          if (pct != null) {
            const p0 = cleanZero(pct);
            return `${m} (${p0 > 0 && signed ? "+" : ""}${(p0 * 100).toFixed(ppDigits)}%)`;
          }
          return m;
        }
        if (pct != null) {
          const p0 = cleanZero(pct);
          return `${p0 > 0 && signed ? "+" : ""}${(p0 * 100).toFixed(ppDigits)}%`;
        }
        return "—";
      };

      const renderTradeoffEffectsSvg = () => {
        if (!matrix || matrix.portfolio_effects_by_col.length === 0) return null;
        const effects = matrix.portfolio_effects_by_col;
        const vals = effects.map((e) =>
          e.available ? cleanZero(e.delta_reporting ?? (e.delta_pct ?? 0) * 100) : 0
        );
        const usesMoney = effects.some((e) => e.available && e.delta_reporting != null);
        const limitVals: number[] = [];
        if (thresholdEval) {
          for (const chk of thresholdEval.checks) {
            if (chk.kind === "min_savings" || chk.kind === "min_delta_vs_baseline") {
              limitVals.push(chk.threshold_value);
            }
            if (chk.kind === "max_upside_cost" || chk.kind === "max_drag_vs_baseline") {
              limitVals.push(-chk.threshold_value);
            }
          }
        }
        const rawMin = Math.min(0, ...vals, ...limitVals);
        const rawMax = Math.max(0, ...vals, ...limitVals);
        const pad = Math.max(usesMoney ? 100 : 0.1, (rawMax - rawMin) * 0.16);
        const minV = rawMin - pad;
        const maxV = rawMax + pad;
        const sp = Math.max(1e-6, maxV - minV);
        const bw = 640;
        const rH = 34;
        const bh = Math.max(96, effects.length * rH + 32);
        const bPadL = 178;
        const bPadR = 166;
        const bTrack = bw - bPadL - bPadR;
        const bx = (v: number) => bPadL + ((v - minV) / sp) * bTrack;
        const zX = bx(0);

        return (
          <svg
            className="wm-svg"
            viewBox={`0 0 ${bw} ${bh}`}
            role="img"
            data-testid="tradeoff-effects-svg"
            aria-label={
              lang === "ja"
                ? "各市場におけるポートフォリオ変更の符号付き効果（共通ゼロ軸）"
                : "Signed portfolio-change effect across matched markets on a common zero axis"
            }
            style={{ marginBottom: 6 }}
          >
            <line x1={zX} y1={14} x2={zX} y2={bh - 8} stroke="var(--line-strong)" strokeWidth={1.4} />
            <text x={zX} y={10} textAnchor="middle" fill="var(--muted)" fontSize={9.5}>
              0
            </text>
            {effects.map((ef, idx) => {
              const y = 18 + idx * rH;
              const v = ef.available ? cleanZero(usesMoney ? (ef.delta_reporting ?? 0) : (ef.delta_pct ?? 0) * 100) : 0;
              const x1 = Math.min(zX, bx(v));
              const x2 = Math.max(zX, bx(v));
              const w = ef.available ? Math.max(4, x2 - x1) : 0;
              const fill = !ef.available
                ? "var(--muted)"
                : v > 1e-8
                  ? "var(--up)"
                  : v < -1e-8
                    ? "var(--down)"
                    : "var(--muted)";
              const marker = !ef.available ? "◯ " : v > 1e-8 ? "▲ " : v < -1e-8 ? "▼ " : "— ";
              const valStr = ef.available
                ? ef.delta_reporting != null
                  ? `${fmtSignedMoney(cleanZero(ef.delta_reporting), ccy, false)} (${(ef.delta_pct ?? 0) >= 0 ? "+" : ""}${((ef.delta_pct ?? 0) * 100).toFixed(showFullPrecision ? 6 : 2)} pp)`
                  : `${(ef.delta_pct ?? 0) >= 0 ? "+" : ""}${((ef.delta_pct ?? 0) * 100).toFixed(showFullPrecision ? 6 : 2)} pp`
                : lang === "ja"
                  ? "未計算"
                  : "Missing";
              const shortL = ef.label.length > 26 ? `${ef.label.slice(0, 25)}…` : ef.label;
              const isFocused =
                ef.from_run_id === br.baseline_run_id && ef.to_run_id === br.target_run_id;
              const activate = () => {
                if (ef.available && ef.from_run_id && ef.to_run_id && onChangeComparisonView) {
                  setFocusedPair(ef.label);
                  onChangeComparisonView({
                    baselineRunId: ef.from_run_id,
                    targetRunId: ef.to_run_id,
                    persist: false
                  });
                }
              };
              return (
                <g
                  key={ef.key}
                  tabIndex={ef.available ? 0 : -1}
                  role={ef.available ? "button" : undefined}
                  aria-label={`${ef.label}: ${valStr}`}
                  style={{ cursor: ef.available ? "pointer" : "default" }}
                  onClick={activate}
                  onKeyDown={(e) => {
                    if (ef.available && (e.key === "Enter" || e.key === " ")) {
                      e.preventDefault();
                      activate();
                    }
                  }}
                >
                  <rect
                    x={0}
                    y={y - 3}
                    width={bw}
                    height={30}
                    rx={4}
                    fill={isFocused ? "var(--surface-2)" : "transparent"}
                    fillOpacity={isFocused ? 0.55 : 0}
                  />
                  <text
                    x={bPadL - 8}
                    y={y + 15}
                    textAnchor="end"
                    fill="var(--text)"
                    fontSize={10.8}
                    fontWeight={isFocused ? 700 : 500}
                  >
                    {shortL}
                  </text>
                  {ef.available ? (
                    <rect x={x1} y={y + 2} width={w} height={19} rx={3} fill={fill} />
                  ) : (
                    <rect
                      x={zX - 18}
                      y={y + 3}
                      width={36}
                      height={17}
                      rx={3}
                      fill="none"
                      stroke="var(--muted)"
                      strokeDasharray="3 2"
                    />
                  )}
                  <text x={bw - bPadR + 8} y={y + 15} textAnchor="start" fill="var(--text)" fontSize={10.4}>
                    {marker}
                    {valStr}
                  </text>
                </g>
              );
            })}
          </svg>
        );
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

          {coverageWarnings.length > 0 ? (
            <div className="wm-alert" role="status" style={{ marginBottom: 6, fontSize: "0.74rem" }}>
              <strong>{lang === "ja" ? "カバレッジ / 整合性注記:" : "Coverage & comparability:"}</strong>{" "}
              {coverageWarnings.join(" · ")}
            </div>
          ) : null}

          {isMultiCase ? (
            <div
              className="ask-multi-card"
              data-testid="phase76-multi-comparison"
            >
              {/* Lead single-sentence outcome banner (threshold verdict or neutral trade-off summary) */}
              {thresholdEval ? (
                <div
                  className={`wm-alert${thresholdEval.overall_status === "fail" ? " wm-alert-danger" : ""}`}
                  role="status"
                  data-testid="threshold-verdict-banner"
                  style={{ marginBottom: 6, fontSize: "0.78rem" }}
                >
                  <span
                    className={`meta-pill ${
                      thresholdEval.overall_status === "pass"
                        ? "up"
                        : thresholdEval.overall_status === "fail"
                          ? "down"
                          : ""
                    }`}
                    style={{ marginRight: 6, fontWeight: 700 }}
                  >
                    {thresholdEval.overall_status === "pass"
                      ? lang === "ja"
                        ? "条件達成 (PASS)"
                        : "PASS"
                      : thresholdEval.overall_status === "fail"
                        ? lang === "ja"
                          ? "基準超過 (FAIL)"
                          : "FAIL"
                        : lang === "ja"
                          ? "データ不足 (INCOMPLETE)"
                          : "INCOMPLETE"}
                  </span>
                  <strong>{thresholdEval.headline}</strong>
                  {/* Editable Limit Summary Bar: active chips, change highlights, Saved vs Preview, Undo & Reset */}
                  <div
                    data-testid="editable-limit-summary"
                    style={{
                      display: "flex",
                      flexWrap: "wrap",
                      alignItems: "center",
                      gap: 5,
                      marginTop: 6
                    }}
                  >
                    <span
                      className={`meta-pill ${thresholdEval.is_preview ? "" : "up"}`}
                      data-testid="limit-state-badge"
                      style={{ fontSize: "0.68rem" }}
                    >
                      {thresholdEval.is_preview
                        ? lang === "ja"
                          ? `プレビュー（未保存 · 基準 v${thresholdEval.settings_version ?? 1}）`
                          : `Preview (unsaved · v${thresholdEval.settings_version ?? 1})`
                        : lang === "ja"
                          ? `保存済み条件 v${thresholdEval.settings_version ?? 1}`
                          : `Saved limits v${thresholdEval.settings_version ?? 1}`}
                    </span>
                    {thresholdEval.rules.map((r) => (
                      <span
                        key={r.rule_id}
                        className="meta-pill"
                        data-testid={`active-limit-chip-${r.rule_id}`}
                        style={{ display: "inline-flex", alignItems: "center", gap: 4, fontSize: "0.7rem" }}
                      >
                        <span>
                          {r.label}: {r.comparator ?? (r.kind.startsWith("max_") ? "<=" : ">=")}{" "}
                          {r.unit === "reporting_money"
                            ? fmtSignedMoney(r.threshold_value, r.currency ?? ccy, false).replace(/^\+/, "")
                            : `${r.threshold_value}`}
                        </span>
                        {onChangeComparisonView ? (
                          <button
                            type="button"
                            className="ghost-button"
                            aria-label={lang === "ja" ? `${r.label} を削除` : `Remove ${r.label}`}
                            style={{ padding: "0 4px", fontSize: "0.68rem", lineHeight: 1.2 }}
                            onClick={() =>
                              onChangeComparisonView({
                                thresholdMutation: {
                                  op: "remove",
                                  rule_id: r.rule_id,
                                  expected_settings_version: thresholdEval.settings_version ?? 1,
                                  is_preview: false
                                },
                                comparisonMode: "matrix",
                                persist: true
                              })
                            }
                          >
                            ×
                          </button>
                        ) : null}
                      </span>
                    ))}
                    {thresholdEval.limit_changes
                      ?.filter((c) => c.action !== "unchanged")
                      .map((chg) => (
                        <span
                          key={`chg_${chg.rule_id}_${chg.action}`}
                          className="meta-pill"
                          data-testid="limit-change-pill"
                          style={{ fontSize: "0.7rem", borderColor: "var(--accent)", fontWeight: 600 }}
                        >
                          {chg.action === "updated"
                            ? `${chg.label}: ${chg.before_display ?? "—"} → ${chg.after_display ?? "—"}`
                            : chg.action === "added"
                              ? `+ ${chg.label}: ${chg.after_display ?? "—"}`
                              : `- ${chg.label} (${chg.before_display ?? "—"})`}
                        </span>
                      ))}
                    {thresholdEval.can_undo && onChangeComparisonView ? (
                      <button
                        type="button"
                        className="ghost-button"
                        data-testid="btn-undo-limits"
                        style={{ fontSize: "0.69rem", padding: "2px 6px" }}
                        onClick={() =>
                          onChangeComparisonView({
                            thresholdMutation: {
                              op: "undo",
                              expected_settings_version: thresholdEval.settings_version ?? 1,
                              is_preview: false
                            },
                            comparisonMode: "matrix",
                            persist: true
                          })
                        }
                      >
                        {lang === "ja" ? "条件を元に戻す" : "Undo limit edit"}
                      </button>
                    ) : null}
                    {thresholdEval.rules.length > 0 && onChangeComparisonView ? (
                      <button
                        type="button"
                        className="ghost-button"
                        data-testid="btn-reset-limits"
                        style={{ fontSize: "0.69rem", padding: "2px 6px" }}
                        onClick={() => {
                          setMinSaveInput("");
                          setMaxCostInput("");
                          onChangeComparisonView({
                            thresholdMutation: {
                              op: "clear_all",
                              expected_settings_version: thresholdEval.settings_version ?? 1,
                              is_preview: false
                            },
                            comparisonMode: "matrix",
                            persist: true
                          });
                        }}
                      >
                        {lang === "ja" ? "すべて解除" : "Reset limits"}
                      </button>
                    ) : null}
                  </div>
                </div>
              ) : matrix?.dominance_summary ? (
                <p style={{ margin: "0 0 6px", fontSize: "0.79rem", fontWeight: 600 }}>
                  {matrix.dominance_summary}
                </p>
              ) : null}

              {/* Header bar & view switchers */}
              <div className="wm-inline-row" style={{ justifyContent: "space-between", flexWrap: "wrap", gap: 6 }}>
                <div style={{ fontSize: "0.82rem" }}>
                  <span className="meta-pill" style={{ marginRight: 6, fontSize: "0.68rem" }}>
                    {lang === "ja" ? "仮説試算" : "Hypothetical"}
                  </span>
                  {matrix ? (
                    <strong>
                      {lang === "ja"
                        ? `${matrix.rows.length}×${matrix.cols.length} 市場トレードオフ比較（${ccy}）`
                        : `${matrix.rows.length}×${matrix.cols.length} Market Trade-Off Matrix (${ccy})`}
                    </strong>
                  ) : ranking ? (
                    <strong>
                      {lang === "ja"
                        ? `順位比較 (#1 ${ranking.winner_label})`
                        : `Case ranking (#1 ${ranking.winner_label})`}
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
                  {focusedPair && matrix && onChangeComparisonView ? (
                    <button
                      type="button"
                      className="ghost-button"
                      data-testid="btn-return-all-markets"
                      style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                      onClick={() => {
                        setFocusedPair(null);
                        setMultiSubView("matrix");
                        onChangeComparisonView({ comparisonMode: "matrix", persist: false });
                      }}
                    >
                      {lang === "ja" ? "全市場に戻る" : "Return to all markets"}
                    </button>
                  ) : null}
                  {matrix && onChangeComparisonView ? (
                    <button
                      type="button"
                      className="ghost-button"
                      data-testid="btn-toggle-limits"
                      style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                      onClick={() => setShowLimitsForm((v) => !v)}
                    >
                      {lang === "ja" ? "条件を編集 ($0)" : "Edit limits ($0)"}
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="ghost-button"
                    data-testid="btn-show-math"
                    style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                    onClick={() => setShowMathDrawer((v) => !v)}
                  >
                    {showMathDrawer
                      ? lang === "ja"
                        ? "計算式を閉じる"
                        : "Hide math"
                      : lang === "ja"
                        ? "計算式"
                        : "Show math"}
                  </button>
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

              {/* Optional user-defined protection & upside limit inputs (ZERO defaults/recommendations) */}
              {showLimitsForm && matrix && onChangeComparisonView ? (
                <div
                  data-testid="user-limits-form"
                  style={{
                    padding: "7px 9px",
                    border: "1px solid var(--line)",
                    borderRadius: 6,
                    background: "var(--surface)",
                    fontSize: "0.74rem",
                    display: "flex",
                    flexWrap: "wrap",
                    gap: 6,
                    alignItems: "center"
                  }}
                >
                  <label style={{ display: "inline-flex", alignItems: "center", gap: 4 }}>
                    <span>{lang === "ja" ? `下落回避下限 (${ccy}):` : `Min sell-off saved (${ccy}):`}</span>
                    <input
                      type="number"
                      min={0}
                      step="any"
                      placeholder={lang === "ja" ? "例: 650" : "e.g. 650"}
                      value={minSaveInput}
                      onChange={(e) => setMinSaveInput(e.target.value)}
                      style={{ width: 78, padding: "2px 5px", fontSize: "0.74rem" }}
                    />
                  </label>
                  <label style={{ display: "inline-flex", alignItems: "center", gap: 4 }}>
                    <span>{lang === "ja" ? `反発コスト上限 (${ccy}):` : `Max rebound cost (${ccy}):`}</span>
                    <input
                      type="number"
                      min={0}
                      step="any"
                      placeholder={lang === "ja" ? "例: 300" : "e.g. 300"}
                      value={maxCostInput}
                      onChange={(e) => setMaxCostInput(e.target.value)}
                      style={{ width: 78, padding: "2px 5px", fontSize: "0.74rem" }}
                    />
                  </label>
                  <button
                    type="button"
                    className="primary-button"
                    data-testid="btn-save-limits"
                    style={{ fontSize: "0.72rem", padding: "3px 8px" }}
                    onClick={() => {
                      const rules: ComparisonThresholdRule[] = [];
                      const sVal = Number(minSaveInput);
                      if (minSaveInput.trim() !== "" && Number.isFinite(sVal) && sVal >= 0) {
                        rules.push({
                          rule_id: "selloff_protection",
                          label: lang === "ja" ? "下落時の損失回避下限" : "Minimum sell-off loss avoided",
                          kind: "min_savings",
                          market_role: "selloff",
                          threshold_value: sVal,
                          currency: ccy,
                          unit: "reporting_money",
                          comparator: ">=",
                          enabled: true
                        });
                      }
                      const cVal = Number(maxCostInput);
                      if (maxCostInput.trim() !== "" && Number.isFinite(cVal) && cVal >= 0) {
                        rules.push({
                          rule_id: "rebound_upside_cap",
                          label: lang === "ja" ? "反発時の利益放棄上限" : "Maximum rebound upside given up",
                          kind: "max_upside_cost",
                          market_role: "rebound",
                          threshold_value: cVal,
                          currency: ccy,
                          unit: "reporting_money",
                          comparator: "<=",
                          enabled: true
                        });
                      }
                      if (rules.length === 0) return;
                      onChangeComparisonView({
                        thresholdMutation: {
                          op: rules.length === 1 ? "update" : "replace_all",
                          rules,
                          expected_settings_version: thresholdEval?.settings_version ?? 1,
                          is_preview: false
                        },
                        comparisonMode: "matrix",
                        persist: true
                      });
                    }}
                  >
                    {lang === "ja" ? "保存して評価 ($0)" : "Save limits ($0)"}
                  </button>
                  <button
                    type="button"
                    className="ghost-button"
                    data-testid="btn-preview-limits"
                    style={{ fontSize: "0.72rem", padding: "3px 7px" }}
                    onClick={() => {
                      const rules: ComparisonThresholdRule[] = [];
                      const sVal = Number(minSaveInput);
                      if (minSaveInput.trim() !== "" && Number.isFinite(sVal) && sVal >= 0) {
                        rules.push({
                          rule_id: "selloff_protection",
                          label: lang === "ja" ? "下落時の損失回避下限" : "Minimum sell-off loss avoided",
                          kind: "min_savings",
                          market_role: "selloff",
                          threshold_value: sVal,
                          currency: ccy,
                          unit: "reporting_money",
                          comparator: ">=",
                          enabled: true
                        });
                      }
                      const cVal = Number(maxCostInput);
                      if (maxCostInput.trim() !== "" && Number.isFinite(cVal) && cVal >= 0) {
                        rules.push({
                          rule_id: "rebound_upside_cap",
                          label: lang === "ja" ? "反発時の利益放棄上限" : "Maximum rebound upside given up",
                          kind: "max_upside_cost",
                          market_role: "rebound",
                          threshold_value: cVal,
                          currency: ccy,
                          unit: "reporting_money",
                          comparator: "<=",
                          enabled: true
                        });
                      }
                      if (rules.length === 0) return;
                      onChangeComparisonView({
                        thresholdRules: rules,
                        thresholdMutation: {
                          op: rules.length === 1 ? "update" : "replace_all",
                          rules,
                          is_preview: true
                        },
                        isPreview: true,
                        comparisonMode: "matrix",
                        persist: false
                      });
                    }}
                  >
                    {lang === "ja" ? "プレビュー評価 ($0)" : "Preview / Evaluate ($0)"}
                  </button>
                  {thresholdEval ? (
                    <button
                      type="button"
                      className="ghost-button"
                      style={{ fontSize: "0.72rem", padding: "3px 7px" }}
                      onClick={() => {
                        setMinSaveInput("");
                        setMaxCostInput("");
                        onChangeComparisonView({
                          thresholdMutation: {
                            op: "clear_all",
                            expected_settings_version: thresholdEval.settings_version ?? 1,
                            is_preview: false
                          },
                          comparisonMode: "matrix",
                          persist: true
                        });
                      }}
                    >
                      {lang === "ja" ? "すべて解除" : "Clear all"}
                    </button>
                  ) : null}
                </div>
              ) : null}

              {/* Phase 78–79 Authoritative Feasible Position Sizing Panel (Unit-Aware, Disconnected Gaps, Account Legs & Fees) */}
              {positionSizing ? (() => {
                const ps = positionSizing;
                const inc = ps.increment > 0 ? ps.increment : 0.01;
                const unit = ps.size_unit || "pct_of_holding";
                const curSz = ps.current_example_size ?? 0;
                const loD = ps.discrete_min ?? null;
                const hiD = ps.discrete_max ?? null;
                const serverPt = ps.selected_preview ?? ps.recommended_point ?? ps.current_example_point ?? null;
                const pvVal = previewSizeVal ?? serverPt?.size_value ?? curSz;
                const rawMax = Math.max(
                  curSz,
                  hiD ?? 0,
                  ps.continuous_max ?? 0,
                  pvVal,
                  ...(ps.neighbor_comparisons ?? []).map((n) => n.size_value),
                  ...(ps.disconnected_intervals ?? ps.intervals ?? []).map((iv) => iv.discrete_max ?? iv.continuous_max)
                );
                const maxAxis =
                  unit === "pct_of_holding" || unit === "weight_pp"
                    ? Math.min(100, Math.max(15, Math.ceil(rawMax * 1.35)))
                    : unit === "shares"
                      ? Math.max(10, Math.min(ps.reference_total_shares ?? Math.ceil(rawMax * 1.35), Math.ceil(rawMax * 1.35)))
                      : Math.max(inc * 4, Math.ceil(rawMax * 1.3));
                const sW = 620;
                const sH = 88;
                const pL = 28;
                const pR = 28;
                const trW = sW - pL - pR;
                const toSX = (v: number) =>
                  pL + (Math.max(0, Math.min(maxAxis, v)) / Math.max(1e-6, maxAxis)) * trW;

                // Authoritative server-synced state: NEVER reconstruct non-percent confirmation weights client-side!
                const syncTol = Math.max(1e-6, inc * 1e-4);
                const knownServerPoints = [
                  ps.selected_preview,
                  ps.recommended_point,
                  ps.upper_boundary_point,
                  ps.current_example_point,
                  ...(ps.neighbor_comparisons ?? []),
                  ...(ps.adjacent_excluded ?? [])
                ].filter((pt): pt is NonNullable<typeof pt> => pt != null);
                const matchedServerPt =
                  knownServerPoints.find((pt) => Math.abs(pvVal - pt.size_value) <= syncTol) ?? null;
                const isCandidateSynced = matchedServerPt != null;
                const serverOffer = ps.multi_market_test_offer ?? null;
                const isOfferSynced =
                  serverOffer != null &&
                  serverOffer.confirmable !== false &&
                  Math.abs(pvVal - serverOffer.size_value) <= syncTol;
                const activeOffer: MultiMarketTestOffer | null = isOfferSynced ? serverOffer : null;

                const fmtSz = (v: number, stepOverride?: number) =>
                  formatSizeUnitValue(v, unit, stepOverride ?? inc, ccy, lang);
                const unitHint = sizeUnitInputHint(unit, ccy, lang);

                // Trigger read-only server validation ($0, persist: false) preserving active_request & selected unit!
                const requestServerPreview = (nextVal: number, immediate: boolean) => {
                  const dec = sizeStepDecimals(inc) || 2;
                  setPreviewSizeVal(nextVal);
                  setPreviewInputRaw(String(Number(nextVal.toFixed(dec))));
                  setPreviewInputInvalid(null);
                  setShowTestSizePreview(false);
                  if (!onChangeComparisonView) return;
                  const dispatch = () => {
                    onChangeComparisonView({
                      sizingRequest: {
                        ...(ps.active_request ?? {}),
                        ticker: ps.ticker,
                        proceeds_ticker: ps.proceeds_ticker,
                        size_unit: unit,
                        increment: inc,
                        objective: ps.objective,
                        direction: ps.direction ?? "trim",
                        lot_size: ps.lot_size ?? undefined,
                        preview_size: nextVal,
                        allow_new_runs: false
                      },
                      comparisonMode: "matrix",
                      isPreview: true,
                      persist: false
                    });
                  };
                  if (previewTimerRef.current != null) window.clearTimeout(previewTimerRef.current);
                  if (immediate) {
                    dispatch();
                  } else {
                    previewTimerRef.current = window.setTimeout(dispatch, 150);
                  }
                };

                const intervalsToDraw =
                  ps.disconnected_intervals && ps.disconnected_intervals.length > 0
                    ? ps.disconnected_intervals
                    : ps.intervals ?? [];
                // Strictly bind displayed candidate metrics, fees, and account legs to the synced candidate
                // (never silently fall back to `recommended_point` when previewing another size!).
                const displayPt = matchedServerPt;
                const refEffects =
                  displayPt?.per_market_effects ??
                  ps.current_example_point?.per_market_effects ??
                  ps.recommended_point?.per_market_effects ??
                  [];
                const pvFeasible = displayPt ? displayPt.feasible : false;
                const feeSummary = displayPt?.fee_summary ?? null;
                const accountLegs = displayPt?.account_legs ?? [];
                const tiedSplits = displayPt?.tied_account_splits ?? [];

                const offerExpired = Boolean(
                  serverOffer?.expires_at && Number.isFinite(Date.parse(serverOffer.expires_at)) && Date.parse(serverOffer.expires_at) <= Date.now()
                );
                const canConfirm = Boolean(
                  activeOffer &&
                  ps.confirmable !== false &&
                  displayPt?.confirmable !== false &&
                  displayPt?.feasible &&
                  activeOffer.child_market_plans.length > 0 &&
                  !offerExpired &&
                  !previewInputInvalid &&
                  !busy
                );
                const confirmBlockedReason =
                  previewInputInvalid ??
                  (offerExpired
                    ? lang === "ja"
                      ? "プレビューの有効期限が切れました。再プレビューしてから確定してください。"
                      : "Preview expired — re-preview before confirming."
                    : displayPt?.blocked_reason ??
                      serverOffer?.blocked_reason ??
                      (feeSummary?.gross_only_preview
                        ? lang === "ja"
                          ? "手数料未設定のグロス試算のため、手数料控除後として確定できません。"
                          : "Gross-only estimate without complete fees cannot be confirmed as an after-fee plan."
                        : null));

                const statusLabel =
                  ps.status === "feasible"
                    ? lang === "ja"
                      ? "適合範囲あり"
                      : "FEASIBLE RANGE"
                    : ps.status === "infeasible"
                      ? lang === "ja"
                        ? "適合サイズなし"
                        : "INFEASIBLE"
                      : ps.status === "incomplete"
                        ? lang === "ja"
                          ? "データ不足・未確定"
                          : "INCOMPLETE"
                        : ps.status === "unsupported"
                          ? lang === "ja"
                            ? "対象外"
                            : "UNSUPPORTED"
                          : ps.status.toUpperCase();
                const proofBadge = (() => {
                  switch (ps.proof_status) {
                    case "verified_pass":
                      return lang === "ja" ? "完全検証済" : "Verified pass";
                    case "proved_infeasible":
                      return lang === "ja" ? "解なし証明済" : "Proved infeasible";
                    case "gross_only_estimate":
                      return lang === "ja" ? "グロス試算（確定不可）" : "Gross-only estimate";
                    case "missing_data":
                      return lang === "ja" ? "データ欠落" : "Missing data";
                    case "incomplete_search":
                      return lang === "ja" ? "探索上限到達（未完結）" : "Bounded incomplete search";
                    default:
                      return null;
                  }
                })();

                const selloffEffects = (displayPt?.per_market_effects ?? []).filter(
                  (e) =>
                    e.market_regime === "loss" ||
                    e.market_regime === "selloff" ||
                    e.market_regime === "downturn"
                );
                const reboundEffects = (displayPt?.per_market_effects ?? []).filter(
                  (e) =>
                    e.market_regime === "gain" ||
                    e.market_regime === "rebound" ||
                    e.market_regime === "rally"
                );
                const leadBindingText =
                  ps.lower_binding_constraint && ps.upper_binding_constraint
                    ? `${ps.lower_binding_constraint.market_label} / ${ps.upper_binding_constraint.market_label}`
                    : ps.lower_binding_constraint?.market_label ??
                      ps.upper_binding_constraint?.market_label ??
                      confirmBlockedReason ??
                      (lang === "ja" ? "制約なし" : "None");

                const selectedBound =
                  selectedBoundSide === "lower"
                    ? ps.lower_binding_constraint
                    : selectedBoundSide === "upper"
                      ? ps.upper_binding_constraint
                      : null;

                return (
                  <div
                    data-testid="feasible-sizing-panel"
                    role="region"
                    aria-label={lang === "ja" ? "適合ポジションサイズ分析" : "Feasible position sizing"}
                    style={{
                      padding: "8px 10px",
                      border: "1px solid var(--line)",
                      borderRadius: 6,
                      background: "var(--surface)",
                      display: "flex",
                      flexDirection: "column",
                      gap: 7,
                      marginBottom: 6
                    }}
                  >
                    {/* 1. Answer, binding constraint & total fee cost FIRST */}
                    <div className="wm-inline-row" style={{ justifyContent: "space-between", flexWrap: "wrap", gap: 6 }}>
                      <div style={{ fontSize: "0.78rem" }}>
                        <span
                          className={`meta-pill ${ps.status === "feasible" ? "up" : ps.status === "infeasible" ? "down" : "warn"}`}
                          data-testid="sizing-status-pill"
                          style={{ marginRight: 6, fontWeight: 700 }}
                        >
                          {statusLabel}
                        </span>
                        <strong>{ps.headline}</strong>
                      </div>
                      <div className="wm-inline-row" style={{ gap: 4, flexWrap: "wrap" }}>
                        {proofBadge ? (
                          <span
                            className={`meta-pill ${ps.proof_status === "verified_pass" ? "up" : ps.proof_status === "proved_infeasible" ? "down" : "warn"}`}
                            data-testid="sizing-proof-pill"
                            style={{ fontSize: "0.66rem" }}
                          >
                            {proofBadge}
                          </span>
                        ) : null}
                        {feeSummary ? (
                          <span
                            className={`meta-pill ${feeSummary.gross_only_preview || !feeSummary.fee_schedule_complete ? "warn" : ""}`}
                            data-testid="sizing-fee-pill"
                            style={{ fontSize: "0.67rem" }}
                          >
                            {feeSummary.gross_only_preview
                              ? lang === "ja"
                                ? "手数料未設定（グロス試算）"
                                : "Gross-only preview (no fee schedule)"
                              : !feeSummary.fee_schedule_complete
                                ? lang === "ja"
                                  ? "一部口座の手数料未設定"
                                  : "Incomplete fee schedule"
                                : lang === "ja"
                                  ? `明示的手数料 ${formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)}`
                                  : `Explicit fees ${formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)}`}
                          </span>
                        ) : null}
                        {ps.preview_id ? (
                          <span className="meta-pill" data-testid="sizing-preview-id-pill" style={{ fontSize: "0.65rem" }}>
                            {ps.preview_id}
                          </span>
                        ) : null}
                        <span className="meta-pill" style={{ fontSize: "0.67rem" }}>
                          {ps.verification_basis === "pinned_additive_verified"
                            ? lang === "ja"
                              ? "固定データ検証済 ($0)"
                              : "Pinned additive verified ($0)"
                            : ps.verification_basis}
                        </span>
                      </div>
                    </div>

                    {/* Phase 80 EN/JA Lead Audit Summary Strip: Selected size, net protection, rebound cost, fees, binding constraint */}
                    {displayPt ? (
                      <div
                        data-testid="sizing-lead-summary"
                        style={{
                          display: "grid",
                          gridTemplateColumns: "repeat(auto-fit, minmax(125px, 1fr))",
                          gap: 6,
                          padding: "6px 8px",
                          borderRadius: 5,
                          border: "1px solid var(--line)",
                          background: "var(--surface-2)",
                          fontSize: "0.71rem"
                        }}
                      >
                        <div>
                          <div className="muted">{lang === "ja" ? "選択サイズ" : "Selected size"}</div>
                          <strong>{displayPt.size_display}</strong>
                        </div>
                        <div>
                          <div className="muted">{lang === "ja" ? "手数料控除後・下落保護" : "Net sell-off protection"}</div>
                          <strong>
                            {selloffEffects.length > 0
                              ? selloffEffects.map((e) => e.delta_display).join(" / ")
                              : displayPt.per_market_effects[0]?.delta_display ?? "—"}
                          </strong>
                        </div>
                        <div>
                          <div className="muted">{lang === "ja" ? "手数料控除後・反発コスト" : "Net rebound cost"}</div>
                          <strong>
                            {reboundEffects.length > 0
                              ? reboundEffects.map((e) => e.delta_display).join(" / ")
                              : "—"}
                          </strong>
                        </div>
                        <div>
                          <div className="muted">{lang === "ja" ? "明示的手数料" : "Explicit fees"}</div>
                          <strong>
                            {feeSummary
                              ? feeSummary.fee_schedule_complete
                                ? formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)
                                : lang === "ja"
                                  ? "未完結（要設定）"
                                  : "Incomplete"
                              : lang === "ja"
                                ? "対象外"
                                : "n/a"}
                          </strong>
                        </div>
                        <div>
                          <div className="muted">{lang === "ja" ? "決定制約" : "Binding constraint"}</div>
                          <strong>{leadBindingText}</strong>
                        </div>
                      </div>
                    ) : null}

                    {ps.non_monotonic_note ? (
                      <div
                        className="wm-alert"
                        role="note"
                        data-testid="sizing-non-monotonic-note"
                        style={{ fontSize: "0.72rem", padding: "5px 8px" }}
                      >
                        <strong>
                          {lang === "ja"
                            ? "大きな変更の方が保護額が減る理由: "
                            : "Why a larger change can protect less: "}
                        </strong>
                        {ps.non_monotonic_note}
                      </div>
                    ) : null}

                    {ps.search_bound_note ? (
                      <div className="wm-alert" role="status" style={{ fontSize: "0.72rem", padding: "4px 7px" }}>
                        {ps.search_bound_note}
                      </div>
                    ) : null}

                    {/* 2. Compact SVG of allowed sizes (supporting disconnected intervals with visible unselectable gaps!) */}
                    {ps.preconditions.passed ? (
                      <svg
                        className="wm-svg"
                        viewBox={`0 0 ${sW} ${sH}`}
                        role="img"
                        data-testid="feasible-sizing-svg"
                        aria-label={
                          lang === "ja"
                            ? `${ps.ticker} 適合サイズ範囲 (${unitHint})`
                            : `Feasible ${ps.ticker} size range (${unitHint})`
                        }
                        style={{ maxWidth: "100%", height: "auto" }}
                      >
                        <line x1={pL} y1={44} x2={sW - pR} y2={44} stroke="var(--line-strong)" strokeWidth={3} strokeLinecap="round" />
                        <text x={pL} y={68} textAnchor="start" fill="var(--muted)" fontSize={10}>
                          {fmtSz(0)}
                        </text>
                        <text x={sW - pR} y={68} textAnchor="end" fill="var(--muted)" fontSize={10}>
                          {fmtSz(maxAxis)}
                        </text>
                        {/* Render EVERY contiguous feasible interval AND explicit unselectable gaps */}
                        {ps.status === "feasible" &&
                          intervalsToDraw.map((iv, idx) => {
                            const x1Val = iv.discrete_min ?? iv.continuous_min;
                            const x2Val = iv.discrete_max ?? iv.continuous_max;
                            const bx1 = toSX(x1Val);
                            const bx2 = toSX(x2Val);
                            const prevIv = idx > 0 ? intervalsToDraw[idx - 1] : null;
                            const prevEnd = prevIv ? toSX(prevIv.discrete_max ?? prevIv.continuous_max) : null;
                            const ivLabel =
                              iv.label ??
                              (Math.abs(x1Val - x2Val) < 1e-9 ? fmtSz(x1Val) : `${fmtSz(x1Val)}–${fmtSz(x2Val)}`);
                            return (
                              <g key={`iv_${idx}`}>
                                {prevEnd != null && bx1 - prevEnd > 8 ? (
                                  <g data-testid={`sizing-gap-${idx}`}>
                                    <rect
                                      x={prevEnd + 2}
                                      y={37}
                                      width={Math.max(4, bx1 - prevEnd - 4)}
                                      height={14}
                                      fill="var(--down)"
                                      fillOpacity={0.12}
                                      stroke="var(--down)"
                                      strokeDasharray="3 2"
                                      strokeWidth={1}
                                    />
                                    <text
                                      x={(prevEnd + bx1) / 2}
                                      y={58}
                                      textAnchor="middle"
                                      fill="var(--down)"
                                      fontSize={8.5}
                                    >
                                      {lang === "ja" ? "不可" : "gap"}
                                    </text>
                                  </g>
                                ) : null}
                                <rect
                                  x={bx1}
                                  y={35}
                                  width={Math.max(8, bx2 - bx1)}
                                  height={18}
                                  rx={4}
                                  fill="var(--up)"
                                  fillOpacity={0.35}
                                  stroke="var(--up)"
                                  strokeWidth={1.6}
                                />
                                <text
                                  x={(bx1 + Math.max(bx1 + 8, bx2)) / 2}
                                  y={25}
                                  textAnchor="middle"
                                  fill="var(--up)"
                                  fontSize={10}
                                  fontWeight={700}
                                >
                                  {ivLabel}
                                </text>
                              </g>
                            );
                          })}
                        {/* Neighbor markers (e.g., 28, 29, 30) */}
                        {(ps.neighbor_comparisons ?? []).map((nb, idx) => (
                          <circle
                            key={`nb_${idx}`}
                            cx={toSX(nb.size_value)}
                            cy={44}
                            r={4}
                            fill={nb.feasible ? "var(--up)" : "var(--down)"}
                            stroke="var(--bg)"
                            strokeWidth={1.2}
                          />
                        ))}
                        {/* Lower bound marker */}
                        {ps.lower_binding_constraint?.continuous_size != null ? (
                          <g
                            tabIndex={0}
                            role="button"
                            aria-label={`Lower bound ${ps.lower_binding_constraint.market_label}`}
                            style={{ cursor: "pointer" }}
                            onClick={() => setSelectedBoundSide((s) => (s === "lower" ? null : "lower"))}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                setSelectedBoundSide((s) => (s === "lower" ? null : "lower"));
                              }
                            }}
                          >
                            <line
                              x1={toSX(loD ?? ps.lower_binding_constraint.continuous_size)}
                              y1={30}
                              x2={toSX(loD ?? ps.lower_binding_constraint.continuous_size)}
                              y2={58}
                              stroke={selectedBoundSide === "lower" ? "var(--accent)" : "var(--up)"}
                              strokeWidth={2.2}
                            />
                            <circle
                              cx={toSX(loD ?? ps.lower_binding_constraint.continuous_size)}
                              cy={44}
                              r={5}
                              fill={selectedBoundSide === "lower" ? "var(--accent)" : "var(--up)"}
                            />
                          </g>
                        ) : null}
                        {/* Upper bound marker */}
                        {ps.upper_binding_constraint?.continuous_size != null ? (
                          <g
                            tabIndex={0}
                            role="button"
                            aria-label={`Upper bound ${ps.upper_binding_constraint.market_label}`}
                            style={{ cursor: "pointer" }}
                            onClick={() => setSelectedBoundSide((s) => (s === "upper" ? null : "upper"))}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                setSelectedBoundSide((s) => (s === "upper" ? null : "upper"));
                              }
                            }}
                          >
                            <line
                              x1={toSX(hiD ?? ps.upper_binding_constraint.continuous_size)}
                              y1={30}
                              x2={toSX(hiD ?? ps.upper_binding_constraint.continuous_size)}
                              y2={58}
                              stroke={selectedBoundSide === "upper" ? "var(--accent)" : "var(--warn)"}
                              strokeWidth={2.2}
                            />
                            <circle
                              cx={toSX(hiD ?? ps.upper_binding_constraint.continuous_size)}
                              cy={44}
                              r={5}
                              fill={selectedBoundSide === "upper" ? "var(--accent)" : "var(--warn)"}
                            />
                          </g>
                        ) : null}
                        {/* Current example size marker */}
                        <line
                          x1={toSX(curSz)}
                          y1={28}
                          x2={toSX(curSz)}
                          y2={60}
                          stroke={ps.current_example_feasible ? "var(--up)" : "var(--down)"}
                          strokeDasharray="3 2"
                          strokeWidth={1.8}
                        />
                        <text x={toSX(curSz)} y={80} textAnchor="middle" fill="var(--text)" fontSize={9.5}>
                          {lang === "ja" ? `現行 ${fmtSz(curSz)}` : `Current ${fmtSz(curSz)}`}
                        </text>
                        {/* Selected preview diamond */}
                        <polygon
                          points={`${toSX(pvVal)},33 ${toSX(pvVal) + 5},44 ${toSX(pvVal)},55 ${toSX(pvVal) - 5},44`}
                          fill="var(--accent)"
                        />
                      </svg>
                    ) : null}

                    {/* 3. Selectable Lower & Upper Boundary Constraint Pills (unit-aware!) */}
                    {(ps.lower_binding_constraint || ps.upper_binding_constraint) ? (
                      <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", fontSize: "0.73rem" }}>
                        {ps.lower_binding_constraint ? (
                          <button
                            type="button"
                            className={`ghost-button${selectedBoundSide === "lower" ? " is-active" : ""}`}
                            data-testid="sizing-bound-lower"
                            aria-pressed={selectedBoundSide === "lower"}
                            style={{
                              fontSize: "0.72rem",
                              padding: "3px 7px",
                              borderColor: selectedBoundSide === "lower" ? "var(--accent)" : undefined
                            }}
                            onClick={() => setSelectedBoundSide((s) => (s === "lower" ? null : "lower"))}
                          >
                            {lang === "ja" ? "下限制約:" : "Lower edge:"}{" "}
                            <strong>{ps.lower_binding_constraint.market_label}</strong> (
                            {fmtSz(
                              ps.lower_binding_constraint.discrete_size ??
                                ps.lower_binding_constraint.continuous_size ??
                                0
                            )}
                            )
                          </button>
                        ) : null}
                        {ps.upper_binding_constraint ? (
                          <button
                            type="button"
                            className={`ghost-button${selectedBoundSide === "upper" ? " is-active" : ""}`}
                            data-testid="sizing-bound-upper"
                            aria-pressed={selectedBoundSide === "upper"}
                            style={{
                              fontSize: "0.72rem",
                              padding: "3px 7px",
                              borderColor: selectedBoundSide === "upper" ? "var(--accent)" : undefined
                            }}
                            onClick={() => setSelectedBoundSide((s) => (s === "upper" ? null : "upper"))}
                          >
                            {lang === "ja" ? "上限制約:" : "Upper edge:"}{" "}
                            <strong>{ps.upper_binding_constraint.market_label}</strong> (
                            {fmtSz(
                              ps.upper_binding_constraint.discrete_size ??
                                ps.upper_binding_constraint.continuous_size ??
                                0
                            )}
                            )
                          </button>
                        ) : null}
                      </div>
                    ) : null}

                    {selectedBound ? (
                      <div
                        data-testid="sizing-bound-detail"
                        style={{
                          fontSize: "0.73rem",
                          padding: "5px 8px",
                          borderRadius: 5,
                          border: "1px solid var(--accent)",
                          background: "var(--surface-2)"
                        }}
                      >
                        <strong>
                          {selectedBound.market_label} ({selectedBound.rule_label}):
                        </strong>{" "}
                        <code>{selectedBound.equation}</code>
                      </div>
                    ) : null}

                    {/* 4. Unit-aware accessible numeric input + synced slider (server-revalidated read-only preview!) */}
                    {ps.preconditions.passed && (refEffects.length > 0 || displayPt != null) ? (
                      <div style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: "0.74rem" }}>
                        <div className="wm-inline-row" style={{ gap: 8, flexWrap: "wrap", alignItems: "center" }}>
                          <label style={{ display: "inline-flex", alignItems: "center", gap: 5 }}>
                            <span>
                              {lang === "ja"
                                ? `${ps.ticker} ${ps.direction === "add" ? "追加" : "削減"}プレビュー (${unitHint}):`
                                : `Preview ${ps.ticker} ${ps.direction === "add" ? "add" : "trim"} (${unitHint}):`}
                            </span>
                            <input
                              type="number"
                              min={0}
                              max={maxAxis}
                              step={inc}
                              value={previewInputRaw}
                              data-testid="sizing-preview-input"
                              aria-invalid={previewInputInvalid ? "true" : undefined}
                              aria-label={
                                lang === "ja"
                                  ? `プレビューサイズ (${unitHint})`
                                  : `Preview size (${unitHint})`
                              }
                              onChange={(e) => {
                                const raw = e.target.value;
                                setPreviewInputRaw(raw);
                                const trimmed = raw.trim();
                                const n = Number(trimmed);
                                if (trimmed === "" || !Number.isFinite(n) || n < 0) {
                                  setPreviewInputInvalid(
                                    lang === "ja"
                                      ? `0以上の有効な数値 (${unitHint}) を入力してください。`
                                      : `Enter a valid non-negative number (${unitHint}).`
                                  );
                                  setShowTestSizePreview(false);
                                  return;
                                }
                                requestServerPreview(n, true);
                              }}
                              style={{ width: 88, padding: "2px 5px", fontSize: "0.74rem" }}
                            />
                          </label>
                          {previewInputInvalid ? (
                            <span role="alert" data-testid="sizing-input-error" className="meta-pill down" style={{ fontSize: "0.69rem" }}>
                              {previewInputInvalid}
                            </span>
                          ) : null}
                          <input
                            type="range"
                            min={0}
                            max={maxAxis}
                            step={inc}
                            value={Math.min(maxAxis, Math.max(0, pvVal))}
                            data-testid="sizing-preview-slider"
                            aria-label={lang === "ja" ? "サイズスライダー" : "Size slider"}
                            onChange={(e) => requestServerPreview(Number(e.target.value), false)}
                            style={{ flex: "1 1 130px", minWidth: 110 }}
                          />
                          {loD != null ? (
                            <button
                              type="button"
                              className="ghost-button"
                              data-testid="btn-jump-smallest"
                              style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                              onClick={() => requestServerPreview(loD, true)}
                            >
                              {lang === "ja" ? `最小 ${fmtSz(loD)}` : `Smallest ${fmtSz(loD)}`}
                            </button>
                          ) : null}
                          {hiD != null && Math.abs(hiD - (loD ?? -1)) > 1e-9 ? (
                            <button
                              type="button"
                              className="ghost-button"
                              style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                              onClick={() => requestServerPreview(hiD, true)}
                            >
                              {lang === "ja" ? `上限 ${fmtSz(hiD)}` : `Upper ${fmtSz(hiD)}`}
                            </button>
                          ) : null}
                          <button
                            type="button"
                            className="ghost-button"
                            style={{ fontSize: "0.7rem", padding: "2px 6px" }}
                            onClick={() => requestServerPreview(curSz, true)}
                          >
                            {lang === "ja" ? `現行 ${fmtSz(curSz)}` : `Current ${fmtSz(curSz)}`}
                          </button>
                        </div>

                        {/* Server-validated candidate status, exact weights, shares & off-step guidance */}
                        <div className="wm-inline-row" style={{ gap: 8, flexWrap: "wrap", fontSize: "0.73rem" }}>
                          <span
                            className={`meta-pill ${isCandidateSynced ? (pvFeasible ? "up" : "down") : "warn"}`}
                            data-testid="sizing-preview-verdict"
                          >
                            {isCandidateSynced && displayPt
                              ? `${displayPt.size_display}: ${
                                  displayPt.feasible
                                    ? lang === "ja"
                                      ? "全条件適合"
                                      : "Meets all limits"
                                    : displayPt.meets_financial_limits && !displayPt.meets_size_constraints
                                      ? lang === "ja"
                                        ? "金額適合・刻み/口座制約不適合"
                                        : "Meets limits · fails step/account rule"
                                      : lang === "ja"
                                        ? "条件未達"
                                        : "Fails limit"
                                }`
                              : `${fmtSz(pvVal)}: ${lang === "ja" ? "サーバー検証待ち" : "Pending server validation"}`}
                          </span>
                          {displayPt ? (
                            <span data-testid="sizing-preview-weights">
                              <code>{ps.ticker}</code> {displayPt.new_ticker_weight_pct.toFixed(3)}%
                              {displayPt.ending_shares != null ? ` (${displayPt.ending_shares.toFixed(0)} sh)` : ""} ·{" "}
                              <code>{ps.proceeds_ticker}</code> {displayPt.new_proceeds_weight_pct.toFixed(3)}%
                            </span>
                          ) : null}
                        </div>

                        {displayPt && !displayPt.feasible && displayPt.failed_reasons.length > 0 ? (
                          <div className="muted" data-testid="sizing-preview-failed-reasons" style={{ fontSize: "0.71rem" }}>
                            {displayPt.failed_reasons.join(" · ")}
                            {displayPt.nearest_valid_steps && displayPt.nearest_valid_steps.length > 0 ? (
                              <span data-testid="sizing-nearest-steps" style={{ marginLeft: 6 }}>
                                {displayPt.nearest_valid_steps.map((nv, i) => (
                                  <button
                                    key={`nv_${i}`}
                                    type="button"
                                    className="ghost-button"
                                    data-testid={`btn-nearest-step-${i}`}
                                    style={{ fontSize: "0.68rem", padding: "1px 5px", marginLeft: 4 }}
                                    onClick={() => requestServerPreview(nv, true)}
                                  >
                                    {displayPt.nearest_valid_displays?.[i] ?? fmtSz(nv)}
                                  </button>
                                ))}
                              </span>
                            ) : null}
                          </div>
                        ) : null}

                        {/* Signed per-market effects & margins around zero */}
                        <TableScroll>
                          <table className="data-table" data-testid="sizing-preview-table" style={{ fontSize: "0.73rem" }}>
                            <thead>
                              <tr>
                                <th>{lang === "ja" ? "市場" : "Market"}</th>
                                <th className="num">
                                  {lang === "ja"
                                    ? `プレビュー (${displayPt?.size_display ?? fmtSz(pvVal)})`
                                    : `Preview (${displayPt?.size_display ?? fmtSz(pvVal)})`}
                                </th>
                                <th className="num">{lang === "ja" ? "余裕 / 超過" : "Margin"}</th>
                                <th className="num">
                                  {lang === "ja" ? `現行 (${fmtSz(curSz)})` : `Current (${fmtSz(curSz)})`}
                                </th>
                              </tr>
                            </thead>
                            <tbody>
                              {refEffects.map((ef) => {
                                const baseD = ef.baseline_example_delta_reporting ?? ef.delta_reporting ?? 0;
                                const stCls =
                                  ef.rule_status === "pass" ? "up" : ef.rule_status === "fail" ? "down" : "";
                                return (
                                  <tr key={ef.market_col_key}>
                                    <td>{ef.market_label}</td>
                                    <td className="num">
                                      <strong>{displayPt ? ef.delta_display : "—"}</strong>
                                    </td>
                                    <td className="num">
                                      {displayPt && ef.margin_display ? (
                                        <span className={`meta-pill ${stCls}`} style={{ fontSize: "0.67rem" }}>
                                          {ef.margin_display}
                                        </span>
                                      ) : (
                                        "—"
                                      )}
                                    </td>
                                    <td className="num">{fmtSignedMoney(cleanZero(baseD), ccy, false)}</td>
                                  </tr>
                                );
                              })}
                            </tbody>
                          </table>
                        </TableScroll>

                        {/* 5. Explicit Fee Summary & Compact Before / Change / After Account Breakdown */}
                        {feeSummary ? (
                          <div
                            data-testid="sizing-fee-summary"
                            style={{
                              padding: "5px 8px",
                              borderRadius: 5,
                              border: "1px solid var(--line)",
                              background: "var(--surface-2)",
                              fontSize: "0.71rem"
                            }}
                          >
                            <strong>{lang === "ja" ? "手数料・キャッシュ明細:" : "Fees & cash flow:"}</strong>{" "}
                            {lang === "ja" ? "グロス" : "Gross"}{" "}
                            {formatSizeUnitValue(feeSummary.gross_transfer_reporting, "cash", 0.01, ccy, lang)} ·{" "}
                            {lang === "ja" ? "手数料" : "Fees"}{" "}
                            {feeSummary.fee_schedule_complete
                              ? formatSizeUnitValue(feeSummary.total_fee_reporting, "cash", 0.01, ccy, lang)
                              : lang === "ja"
                                ? "未設定（グロス試算）"
                                : "Unknown (gross-only)"} ·{" "}
                            {lang === "ja" ? "純キャッシュ増減" : "Net cash"}{" "}
                            {fmtSignedMoney(feeSummary.net_cash_delta_reporting, ccy, false)} ·{" "}
                            {lang === "ja" ? "手数料後NAV" : "Post-fee NAV"}{" "}
                            {formatSizeUnitValue(feeSummary.post_fee_nav_reporting, "cash", 0.01, ccy, lang)}
                            {feeSummary.fee_note ? ` — ${feeSummary.fee_note}` : ""}
                          </div>
                        ) : null}

                        {accountLegs.length > 0 ? (() => {
                          const totBefore = accountLegs.reduce((s, l) => s + l.starting_shares, 0);
                          const totLocked = accountLegs.reduce((s, l) => s + l.locked_shares, 0);
                          const totAvail = accountLegs.reduce((s, l) => s + l.available_shares, 0);
                          const totDelta = accountLegs.reduce((s, l) => s + l.delta_shares, 0);
                          const totAfter = accountLegs.reduce((s, l) => s + l.ending_shares, 0);
                          const totGross = accountLegs.reduce((s, l) => s + l.gross_value_reporting, 0);
                          const totFee = accountLegs.reduce((s, l) => s + l.explicit_fee_reporting, 0);
                          const totNetCash = accountLegs.reduce((s, l) => s + l.net_cash_delta_reporting, 0);
                          const allFeesKnown = accountLegs.every((l) => !l.used || l.fee_known !== false);
                          return (
                            <div data-testid="sizing-account-breakdown">
                              <div style={{ fontSize: "0.72rem", fontWeight: 600, marginBottom: 3 }}>
                                {lang === "ja" ? "口座別の変更前 / 変更 / 変更後" : "Per-account before / change / after"}
                                {tiedSplits.length > 0 ? (
                                  <span className="muted" style={{ fontWeight: 400, marginLeft: 6 }}>
                                    ({lang === "ja" ? "同額手数料の代替案: " : "Equal-fee tie splits: "}
                                    {tiedSplits.join("; ")})
                                  </span>
                                ) : null}
                              </div>
                              <TableScroll>
                                <table className="data-table" style={{ fontSize: "0.71rem" }}>
                                  <thead>
                                    <tr>
                                      <th>{lang === "ja" ? "口座" : "Account"}</th>
                                      <th className="num">{lang === "ja" ? "変更前" : "Before"}</th>
                                      <th className="num">{lang === "ja" ? "ロック" : "Locked"}</th>
                                      <th className="num">{lang === "ja" ? "利用可能" : "Available"}</th>
                                      <th className="num">{lang === "ja" ? "変更" : "Change"}</th>
                                      <th className="num">{lang === "ja" ? "変更後" : "After"}</th>
                                      <th className="num">{lang === "ja" ? "グロス" : "Gross"}</th>
                                      <th className="num">{lang === "ja" ? "手数料" : "Fee"}</th>
                                      <th className="num">{lang === "ja" ? "純キャッシュ" : "Net cash"}</th>
                                    </tr>
                                  </thead>
                                  <tbody>
                                    {accountLegs.map((leg) => (
                                      <tr key={leg.account_id}>
                                        <td>
                                          <strong>{leg.account_label}</strong>
                                          <span className="muted" style={{ marginLeft: 4 }}>
                                            ({lang === "ja" ? `刻み ${leg.step_shares}` : `step ${leg.step_shares}`}
                                            {leg.locked_reason ? ` · ${leg.locked_reason}` : ""})
                                          </span>
                                        </td>
                                        <td className="num">{leg.starting_shares}</td>
                                        <td className="num">{leg.locked_shares}</td>
                                        <td className="num">{leg.available_shares}</td>
                                        <td className="num">
                                          <strong>{leg.delta_shares === 0 ? "0" : `${leg.delta_shares > 0 ? "+" : ""}${leg.delta_shares}`}</strong>
                                        </td>
                                        <td className="num"><strong>{leg.ending_shares}</strong></td>
                                        <td className="num">{formatSizeUnitValue(leg.gross_value_reporting, "cash", 0.01, ccy, lang)}</td>
                                        <td className="num">
                                          {leg.fee_known === false && leg.used
                                            ? lang === "ja" ? "未設定" : "Unknown"
                                            : formatSizeUnitValue(leg.explicit_fee_reporting, "cash", 0.01, ccy, lang)}
                                        </td>
                                        <td className="num">{fmtSignedMoney(leg.net_cash_delta_reporting, ccy, false)}</td>
                                      </tr>
                                    ))}
                                    <tr data-testid="sizing-account-total-row">
                                      <td><strong>{lang === "ja" ? "合計" : "Total"}</strong></td>
                                      <td className="num"><strong>{totBefore}</strong></td>
                                      <td className="num"><strong>{totLocked}</strong></td>
                                      <td className="num"><strong>{totAvail}</strong></td>
                                      <td className="num"><strong>{totDelta === 0 ? "0" : `${totDelta > 0 ? "+" : ""}${totDelta}`}</strong></td>
                                      <td className="num"><strong>{totAfter}</strong></td>
                                      <td className="num"><strong>{formatSizeUnitValue(totGross, "cash", 0.01, ccy, lang)}</strong></td>
                                      <td className="num">
                                        <strong>
                                          {allFeesKnown
                                            ? formatSizeUnitValue(totFee, "cash", 0.01, ccy, lang)
                                            : lang === "ja" ? "未完結" : "Incomplete"}
                                        </strong>
                                      </td>
                                      <td className="num"><strong>{fmtSignedMoney(totNetCash, ccy, false)}</strong></td>
                                    </tr>
                                  </tbody>
                                </table>
                              </TableScroll>
                            </div>
                          );
                        })() : null}
                      </div>
                    ) : null}

                    {/* 6. Side-by-side Neighbor Comparison Table (incl. Fees & Account Split so fee jumps are obvious!) */}
                    {ps.neighbor_comparisons && ps.neighbor_comparisons.length > 0 ? (
                      <div data-testid="sizing-neighbor-table">
                        <div style={{ fontSize: "0.72rem", fontWeight: 600, marginBottom: 3 }}>
                          {lang === "ja" ? "前後サイズの並べて比較" : "Neighboring sizes side by side"}
                        </div>
                        <TableScroll>
                          <table className="data-table" style={{ fontSize: "0.71rem" }}>
                            <thead>
                              <tr>
                                <th>{lang === "ja" ? "サイズ" : "Size"}</th>
                                <th>{lang === "ja" ? "判定" : "Verdict"}</th>
                                <th className="num">{lang === "ja" ? "手数料" : "Fees"}</th>
                                <th>{lang === "ja" ? "口座配分" : "Account split"}</th>
                                <th>{lang === "ja" ? "市場別効果" : "Net effects"}</th>
                                <th>{lang === "ja" ? "理由" : "Reason"}</th>
                              </tr>
                            </thead>
                            <tbody>
                              {ps.neighbor_comparisons.map((nb, idx) => {
                                const nbSplit = (nb.account_legs ?? [])
                                  .filter((l) => l.used)
                                  .map((l) => `${l.account_label} ${l.delta_shares > 0 ? "+" : ""}${l.delta_shares}`)
                                  .join(", ");
                                return (
                                  <tr key={`nb_row_${idx}`}>
                                    <td>
                                      <button
                                        type="button"
                                        className="ghost-button"
                                        style={{ fontSize: "0.7rem", padding: "1px 5px" }}
                                        onClick={() => requestServerPreview(nb.size_value, true)}
                                      >
                                        {nb.size_display}
                                      </button>
                                    </td>
                                    <td>
                                      <span className={`meta-pill ${nb.feasible ? "up" : "down"}`} style={{ fontSize: "0.66rem" }}>
                                        {nb.feasible
                                          ? lang === "ja" ? "適合" : "PASS"
                                          : lang === "ja" ? "不適合" : "FAIL"}
                                      </span>
                                    </td>
                                    <td className="num">
                                      {nb.fee_summary
                                        ? nb.fee_summary.fee_schedule_complete
                                          ? formatSizeUnitValue(nb.fee_summary.total_fee_reporting, "cash", 0.01, ccy, lang)
                                          : lang === "ja" ? "未完結" : "Incomplete"
                                        : "—"}
                                    </td>
                                    <td>{nbSplit || "—"}</td>
                                    <td>{nb.per_market_effects.map((e) => `${e.market_label}: ${e.delta_display}`).join(" · ")}</td>
                                    <td className="muted">{nb.feasible ? "—" : nb.failed_reasons.join("; ")}</td>
                                  </tr>
                                );
                              })}
                            </tbody>
                          </table>
                        </TableScroll>
                      </div>
                    ) : null}

                    {/* Adjacent excluded checks */}
                    {ps.adjacent_excluded && ps.adjacent_excluded.length > 0 ? (
                      <div className="muted" style={{ fontSize: "0.71rem" }} data-testid="sizing-adjacent-excluded">
                        <strong>{lang === "ja" ? "境界外の検証:" : "Adjacent excluded:"}</strong>{" "}
                        {ps.adjacent_excluded
                          .map((a) => `${a.size_display} (${a.failed_reasons.join("; ")})`)
                          .join(" · ")}
                      </div>
                    ) : null}

                    {/* Infeasible Single-Limit Relaxation Suggestions (NEVER auto-applied!) */}
                    {ps.status === "infeasible" && ps.relaxation_suggestions.length > 0 ? (
                      <div
                        data-testid="sizing-relaxation-suggestions"
                        style={{
                          padding: "6px 8px",
                          borderRadius: 5,
                          border: "1px dashed var(--warn)",
                          fontSize: "0.73rem",
                          display: "flex",
                          flexDirection: "column",
                          gap: 4
                        }}
                      >
                        <strong>
                          {lang === "ja"
                            ? "適合を回復する最小条件緩和案（いずれか1つのみ変更・自動適用なし）:"
                            : "Smallest single-limit relaxations to restore feasibility (not applied automatically):"}
                        </strong>
                        {ps.relaxation_suggestions.map((rel, idx) => (
                          <div key={`${rel.rule_id}_${idx}`} className="wm-inline-row" style={{ justifyContent: "space-between", gap: 6, flexWrap: "wrap" }}>
                            <span>{rel.explanation}</span>
                            {onChangeComparisonView ? (
                              <button
                                type="button"
                                className="ghost-button"
                                style={{ fontSize: "0.69rem", padding: "2px 6px" }}
                                onClick={() =>
                                  onChangeComparisonView({
                                    thresholdMutation: {
                                      op: "update",
                                      rules: [
                                        {
                                          rule_id: rel.rule_id,
                                          label: rel.rule_label,
                                          kind: rel.rule_id.includes("rebound") ? "max_upside_cost" : "min_savings",
                                          market_role: rel.rule_id.includes("rebound") ? "rebound" : "selloff",
                                          threshold_value: rel.suggested_limit_value,
                                          currency: ccy,
                                          unit: "reporting_money",
                                          enabled: true
                                        }
                                      ],
                                      is_preview: true
                                    },
                                    isPreview: true,
                                    comparisonMode: "matrix",
                                    persist: false
                                  })
                                }
                              >
                                {lang === "ja" ? "この緩和をプレビュー ($0)" : "Preview relaxation ($0)"}
                              </button>
                            ) : null}
                          </div>
                        ))}
                      </div>
                    ) : null}

                    {/* Preview-then-Run "Test this size in all N markets ($0)" — STRICTLY disabled without exact server-validated offer! */}
                    {onTestSizeAcrossMarkets ? (
                      <div style={{ display: "flex", flexDirection: "column", gap: 5 }}>
                        <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                          <button
                            type="button"
                            className="ghost-button"
                            data-testid="btn-preview-multi-market-test"
                            disabled={!canConfirm}
                            style={{ fontSize: "0.72rem", padding: "3px 8px" }}
                            onClick={() => setShowTestSizePreview((v) => !v)}
                          >
                            {canConfirm && activeOffer
                              ? lang === "ja"
                                ? `${activeOffer.size_display} を全${activeOffer.child_market_plans.length}市場でテスト ($0)`
                                : `Test ${activeOffer.size_display} in all ${activeOffer.child_market_plans.length} markets ($0)`
                              : lang === "ja"
                                ? "全市場テスト不可（サーバー検証済の適合サイズを選択してください）"
                                : "Cannot test in all markets (select a server-validated feasible size)"}
                          </button>
                          {!canConfirm && confirmBlockedReason ? (
                            <span className="muted" data-testid="sizing-confirm-blocked-reason" style={{ fontSize: "0.7rem" }}>
                              {confirmBlockedReason}
                            </span>
                          ) : null}
                        </div>
                        {showTestSizePreview && canConfirm && activeOffer ? (
                          <div
                            data-testid="multi-market-test-preview"
                            style={{
                              padding: "7px 9px",
                              border: "1px solid var(--accent)",
                              borderRadius: 6,
                              background: "var(--surface-2)",
                              fontSize: "0.73rem",
                              display: "flex",
                              flexDirection: "column",
                              gap: 5
                            }}
                          >
                            <strong>
                              {lang === "ja"
                                ? `実行プレビュー（未実行・$0・preview_id ${activeOffer.preview_id ?? "—"}・元の比較は維持）: ${activeOffer.position_diff_summary}`
                                : `Execution preview (0 runs created yet · $0 · preview_id ${activeOffer.preview_id ?? "—"} · original comparison kept intact): ${activeOffer.position_diff_summary}`}
                            </strong>
                            <ul style={{ margin: 0, paddingLeft: 16 }}>
                              {activeOffer.child_market_plans.map((pl) => (
                                <li key={pl.parent_run_id}>
                                  <strong>{pl.market_label}</strong> (parent <code>{pl.parent_run_id}</code> · locks{" "}
                                  <code>{pl.preserved_locks.join(", ") || "none"}</code> · date{" "}
                                  <code>{pl.effective_date ?? "—"}</code>)
                                </li>
                              ))}
                            </ul>
                            <div className="wm-inline-row" style={{ gap: 6 }}>
                              <button
                                type="button"
                                className="primary-button"
                                data-testid="btn-confirm-multi-market-test"
                                disabled={!canConfirm}
                                style={{ fontSize: "0.72rem", padding: "3px 9px" }}
                                onClick={() => {
                                  if (!canConfirm) return;
                                  setShowTestSizePreview(false);
                                  onTestSizeAcrossMarkets(activeOffer);
                                }}
                              >
                                {lang === "ja" ? "確認して全市場で実行 ($0)" : "Confirm & run all markets ($0)"}
                              </button>
                              <button
                                type="button"
                                className="ghost-button"
                                style={{ fontSize: "0.72rem", padding: "3px 7px" }}
                                onClick={() => setShowTestSizePreview(false)}
                              >
                                {lang === "ja" ? "キャンセル" : "Cancel"}
                              </button>
                            </div>
                          </div>
                        ) : null}
                      </div>
                    ) : null}
                  </div>
                );
              })() : null}

              {/* Phase 80 Honest Multi-Market Verification & Predicted-vs-Actual Panel (NEVER unconditional "Engine-verified") */}
              {verificationReport ? (() => {
                const vr = verificationReport;
                const vSt = vr.verification_status;
                const vCls = vSt === "verified" ? "up" : vSt === "failed" || vSt === "limit_flipped" ? "down" : "warn";
                const vLbl = (() => {
                  switch (vSt) {
                    case "verified":
                      return lang === "ja" ? "予測・実測一致・条件達成" : "VERIFIED";
                    case "limit_flipped":
                      return lang === "ja" ? "閾値判定反転" : "LIMIT FLIPPED";
                    case "verified_with_discrepancies":
                      return lang === "ja" ? "予測との差異あり" : "DISCREPANCY DETECTED";
                    case "verified_with_rule_failure":
                      return lang === "ja" ? "計算完了・条件未達" : "COMPLETED · LIMIT FAILED";
                    case "partial_failure":
                      return lang === "ja" ? "一部市場失敗" : "PARTIAL FAILURE";
                    case "unverified_legacy":
                      return lang === "ja" ? "レガシー実行（未検証）" : "UNVERIFIED LEGACY";
                    default:
                      return lang === "ja" ? "実行失敗" : "FAILED";
                  }
                })();
                const vCcy = vr.currency ?? ccy;
                return (
                  <div
                    data-testid="sizing-verification-panel"
                    role="region"
                    aria-label={lang === "ja" ? "全市場検証結果" : "Multi-market verification results"}
                    style={{
                      padding: "8px 10px",
                      border: "1px solid var(--line)",
                      borderRadius: 6,
                      background: "var(--surface)",
                      display: "flex",
                      flexDirection: "column",
                      gap: 6,
                      marginBottom: 6,
                      fontSize: "0.73rem"
                    }}
                  >
                    <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                      <span className={`meta-pill ${vCls}`} data-testid="verification-status-pill" style={{ fontWeight: 700 }}>
                        {vLbl}
                      </span>
                      {vr.verification_summary ? <strong>{vr.verification_summary}</strong> : null}
                    </div>
                    {vr.partial_failures.length > 0 ? (
                      <div className="wm-alert" role="alert" data-testid="verification-partial-failures" style={{ fontSize: "0.71rem", padding: "4px 7px" }}>
                        {vr.partial_failures.join(" · ")}
                      </div>
                    ) : null}
                    {vr.predicted_vs_actual.length > 0 ? (
                      <TableScroll>
                        <table className="data-table" data-testid="verification-pva-table" style={{ fontSize: "0.71rem" }}>
                          <thead>
                            <tr>
                              <th>{lang === "ja" ? "市場" : "Market"}</th>
                              <th className="num">{lang === "ja" ? "予測（純額）" : "Predicted net"}</th>
                              <th className="num">{lang === "ja" ? "実測（純額）" : "Actual net"}</th>
                              <th className="num">{lang === "ja" ? "差額" : "Diff"}</th>
                              <th className="num">{lang === "ja" ? "手数料" : "Fee"}</th>
                              <th>{lang === "ja" ? "状態・原因・対処" : "Status / Cause / Recovery"}</th>
                            </tr>
                          </thead>
                          <tbody>
                            {vr.predicted_vs_actual.map((row) => {
                              const rCcy = row.currency ?? vCcy;
                              const rSt = row.status ?? (row.within_tolerance ? "verified" : "discrepancy");
                              const rCls = rSt === "verified" ? "up" : rSt === "limit_flipped" || rSt === "failed" ? "down" : "warn";
                              return (
                                <tr key={`${row.parent_run_id}_${row.child_run_id}`}>
                                  <td><strong>{row.market_label}</strong></td>
                                  <td className="num">
                                    {row.predicted_delta_reporting != null
                                      ? fmtSignedMoney(row.predicted_delta_reporting, rCcy, false)
                                      : "—"}
                                  </td>
                                  <td className="num">
                                    <strong>
                                      {row.actual_delta_reporting != null
                                        ? fmtSignedMoney(row.actual_delta_reporting, rCcy, false)
                                        : "—"}
                                    </strong>
                                  </td>
                                  <td className="num">
                                    {row.discrepancy_reporting != null
                                      ? fmtSignedMoney(row.discrepancy_reporting, rCcy, false)
                                      : "—"}
                                  </td>
                                  <td className="num">
                                    {row.explicit_fee_reporting != null
                                      ? formatSizeUnitValue(row.explicit_fee_reporting, "cash", 0.01, rCcy, lang)
                                      : "—"}
                                  </td>
                                  <td>
                                    <span className={`meta-pill ${rCls}`} style={{ fontSize: "0.65rem", marginRight: 4 }}>
                                      {rSt.toUpperCase()}
                                    </span>
                                    {row.note ? <span>{row.note}</span> : null}
                                    {row.cause ? <span className="muted"> · {row.cause}</span> : null}
                                    {row.recovery_action ? <span className="muted"> · {row.recovery_action}</span> : null}
                                  </td>
                                </tr>
                              );
                            })}
                          </tbody>
                        </table>
                      </TableScroll>
                    ) : null}
                  </div>
                );
              })() : null}

              {/* Common zero-axis signed-effect SVG across all matched markets */}
              {effectiveSubView === "matrix" && matrix ? renderTradeoffEffectsSvg() : null}

              {/* Direct matched market-effect chips + neutral interaction button */}
              {matrix && matrix.portfolio_effects_by_col.length > 0 ? (
                <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", fontSize: "0.76rem" }}>
                  {matrix.portfolio_effects_by_col.map((ef) => (
                    <button
                      key={ef.key}
                      type="button"
                      className={`meta-pill ${ef.available ? ((ef.delta_pct ?? 0) > 1e-8 ? "up" : (ef.delta_pct ?? 0) < -1e-8 ? "down" : "") : ""}`}
                      style={{ cursor: ef.available && ef.from_run_id && ef.to_run_id ? "pointer" : "default", fontWeight: 600 }}
                      disabled={!ef.available || !ef.from_run_id || !ef.to_run_id || !onChangeComparisonView}
                      onClick={() => {
                        if (ef.from_run_id && ef.to_run_id && onChangeComparisonView) {
                          setFocusedPair(ef.label);
                          onChangeComparisonView({
                            baselineRunId: ef.from_run_id,
                            targetRunId: ef.to_run_id,
                            persist: false
                          });
                        }
                      }}
                    >
                      {ef.label}:{" "}
                      {ef.available
                        ? ef.delta_reporting != null
                          ? fmtSignedMoney(cleanZero(ef.delta_reporting), ccy, false)
                          : `${(ef.delta_pct ?? 0) >= 0 ? "+" : ""}${((ef.delta_pct ?? 0) * 100).toFixed(showFullPrecision ? 6 : 2)} pp`
                        : lang === "ja"
                          ? "未計算"
                          : "Unavailable"}
                    </button>
                  ))}
                  {(matrix.interactions && matrix.interactions.length > 0) || matrix.interaction ? (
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
                      {lang === "ja" ? "市場間で何が変わった？ ($0)" : "What changed between markets? ($0)"}
                    </button>
                  ) : null}
                </div>
              ) : null}

              {/* Expandable cross-market interaction breakdown (keeps downturn-to-downturn distinct from downturn-to-rebound) */}
              {showInteraction && matrix && ((matrix.interactions && matrix.interactions.length > 0) || matrix.interaction) ? (
                <div
                  role="region"
                  aria-label={lang === "ja" ? "市場間の変化と交互作用" : "Cross-market interaction breakdown"}
                  data-testid="interaction-detail-panel"
                  style={{
                    fontSize: "0.75rem",
                    padding: "7px 9px",
                    border: "1px solid var(--line)",
                    borderRadius: 6,
                    background: "var(--surface)",
                    display: "flex",
                    flexDirection: "column",
                    gap: 6
                  }}
                >
                  {(matrix.interactions && matrix.interactions.length > 0
                    ? matrix.interactions
                    : matrix.interaction
                      ? [matrix.interaction]
                      : []
                  ).map((it, idx) => (
                    <div key={idx} style={{ borderTop: idx > 0 ? "1px solid var(--line)" : undefined, paddingTop: idx > 0 ? 5 : 0 }}>
                      <p style={{ margin: "0 0 3px" }}>
                        <strong>{it.label ?? (lang === "ja" ? "交互作用 (D−B) − (C−A)" : "Interaction (D−B) − (C−A)")}:</strong>{" "}
                        {it.delta_reporting != null ? fmtSignedMoney(cleanZero(it.delta_reporting), ccy, false) : ""}{" "}
                        ({`${cleanZero(it.delta_pct) >= 0 ? "+" : ""}${(cleanZero(it.delta_pct) * 100).toFixed(showFullPrecision ? 6 : 4)} pp`})
                      </p>
                      <p style={{ margin: "0 0 2px" }}>{it.explanation_markdown}</p>
                      {it.key_ticker ? (
                        <p className="muted" style={{ margin: 0 }}>
                          <code>{it.key_ticker}</code>:{" "}
                          {fmtVal(it.key_ticker_col0_reporting, it.key_ticker_col0_pct)} →{" "}
                          {fmtVal(it.key_ticker_col1_reporting, it.key_ticker_col1_pct)}
                        </p>
                      ) : null}
                    </div>
                  ))}
                </div>
              ) : null}

              {/* Threshold Checks Table when user limits are active */}
              {thresholdEval && thresholdEval.checks.length > 0 ? (
                <TableScroll>
                  <table className="data-table" data-testid="threshold-checks-table" style={{ fontSize: "0.74rem", marginTop: 4 }}>
                    <thead>
                      <tr>
                        <th>{lang === "ja" ? "市場" : "Market"}</th>
                        <th>{lang === "ja" ? "基準" : "Rule"}</th>
                        <th className="num">{lang === "ja" ? "実績" : "Observed"}</th>
                        <th className="num">{lang === "ja" ? "上限/下限" : "Limit"}</th>
                        <th className="num">{lang === "ja" ? "余裕 / 超過" : "Margin"}</th>
                        <th>{lang === "ja" ? "判定" : "Status"}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {thresholdEval.checks.map((chk, idx) => (
                        <tr key={`${chk.rule_id}_${chk.market_col_key}_${idx}`}>
                          <td>{chk.market_label}</td>
                          <td>{chk.label}</td>
                          <td className="num">{chk.observed_display}</td>
                          <td className="num">{chk.threshold_display}</td>
                          <td className="num">{chk.margin_display}</td>
                          <td>
                            <span className={`meta-pill ${chk.status === "pass" ? "up" : chk.status === "fail" ? "down" : ""}`}>
                              {chk.status === "pass"
                                ? lang === "ja"
                                  ? "達成"
                                  : "Pass"
                                : chk.status === "fail"
                                  ? lang === "ja"
                                    ? "未達"
                                    : "Fail"
                                  : lang === "ja"
                                    ? "不足"
                                    : "Missing"}
                            </span>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </TableScroll>
              ) : null}

              {/* Show Math Drawer: full-precision formulas per market + recorded comparison facts */}
              {showMathDrawer ? (
                <div
                  data-testid="show-math-drawer"
                  style={{
                    fontSize: "0.74rem",
                    padding: "7px 9px",
                    border: "1px solid var(--line)",
                    borderRadius: 6,
                    background: "var(--surface)"
                  }}
                >
                  <strong>{lang === "ja" ? "計算内訳（フル精度）" : "Calculation Breakdown (Full Precision)"}</strong>
                  <ul style={{ margin: "4px 0 0", paddingLeft: 18 }}>
                    {matrix?.portfolio_effects_by_col.map((ef) => (
                      <li key={ef.key}>
                        <strong>{ef.label}:</strong> {ef.formula ?? ef.explanation}
                      </li>
                    ))}
                    {thresholdEval?.checks.map((chk, idx) =>
                      chk.formula ? (
                        <li key={`th_${idx}`}>
                          <strong>{chk.market_label} ({chk.rule_id}):</strong> {chk.formula}
                        </li>
                      ) : null
                    )}
                    {positionSizing?.all_bounds.map((b, idx) => (
                      <li key={`sz_${idx}`}>
                        <strong>
                          {b.market_label} ({b.rule_label}
                          {b.is_binding ? " [BINDING]" : ""}):
                        </strong>{" "}
                        <code>{b.equation}</code>
                      </li>
                    ))}
                    {positionSizing?.preconditions.reasons.map((r, idx) => (
                      <li key={`szp_${idx}`}>{r}</li>
                    ))}
                    {comparison?.facts.map((f, idx) => (
                      <li key={`fact_${idx}`}>
                        <strong>{f.label}:</strong> {f.value_display} · <code>{f.formula}</code>
                      </li>
                    ))}
                  </ul>
                </div>
              ) : null}

              {/* Dynamic R×C Matrix View (2×2, 2×3, 3×2, sparse; conflict-aware) */}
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
                        {matrix.cols.length === 2 ? (
                          <th className="num">{lang === "ja" ? "市場間差" : "Market diff"}</th>
                        ) : null}
                      </tr>
                    </thead>
                    <tbody>
                      {matrix.rows.map((row, rowIdx) => {
                        const rowDiff = matrix.shock_effects_by_row[rowIdx];
                        return (
                          <tr key={row.key}>
                            <td>
                              <strong>{row.label}</strong>
                              {rowIdx === (matrix.reference_row_idx ?? 0) ? (
                                <span className="meta-pill" style={{ marginLeft: 4, fontSize: "0.65rem" }}>
                                  {lang === "ja" ? "基準" : "Ref"}
                                </span>
                              ) : null}
                            </td>
                            {matrix.cols.map((col, colIdx) => {
                              const cell = matrix.cells.find(
                                (c) => c.row_idx === rowIdx && c.col_idx === colIdx
                              );
                              if (cell?.status === "conflict") {
                                return (
                                  <td key={col.key} className="num">
                                    <span className="meta-pill down" title={cell.conflict_run_ids?.join(", ")}>
                                      {lang === "ja" ? "重複矛盾" : "Conflict"} ({cell.conflict_run_ids?.length ?? 2})
                                    </span>
                                  </td>
                                );
                              }
                              if (!cell || !isCellPresent(cell)) {
                                const offer = cell?.missing_offer ?? null;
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
                                        setFocusedPair(col.label);
                                        onChangeComparisonView({
                                          baselineRunId: br.baseline_run_id,
                                          targetRunId: cell.run_id,
                                          persist: false
                                        });
                                      }
                                    }}
                                  >
                                    {fmtVal(cell.pnl_reporting, cell.pnl_pct)}
                                  </button>
                                </td>
                              );
                            })}
                            {matrix.cols.length === 2 ? (
                              <td className="num">
                                {rowDiff?.available ? (
                                  <button
                                    type="button"
                                    className="ghost-button"
                                    style={{ fontSize: "0.73rem", padding: "2px 5px" }}
                                    onClick={() => {
                                      if (rowDiff.from_run_id && rowDiff.to_run_id && onChangeComparisonView) {
                                        setFocusedPair(rowDiff.label);
                                        onChangeComparisonView({
                                          baselineRunId: rowDiff.from_run_id,
                                          targetRunId: rowDiff.to_run_id,
                                          persist: false
                                        });
                                      }
                                    }}
                                  >
                                    {rowDiff.delta_reporting != null
                                      ? fmtSignedMoney(cleanZero(rowDiff.delta_reporting), ccy, false)
                                      : `${((rowDiff.delta_pct ?? 0) * 100).toFixed(2)} pp`}
                                  </button>
                                ) : (
                                  <span className="muted">—</span>
                                )}
                              </td>
                            ) : null}
                          </tr>
                        );
                      })}
                      <tr>
                        <td>
                          <strong>
                            {lang === "ja" ? "ポートフォリオ差 (変更 − 基準)" : "Portfolio diff (Alt − Ref)"}
                          </strong>
                        </td>
                        {matrix.cols.map((col, colIdx) => {
                          const colDiff = matrix.portfolio_effects_by_col.find((d) => d.col_idx === colIdx) ?? matrix.portfolio_effects_by_col[colIdx];
                          return (
                            <td key={col.key} className="num">
                              {colDiff?.available ? (
                                <button
                                  type="button"
                                  className="ghost-button"
                                  style={{ fontSize: "0.73rem", padding: "2px 5px", fontWeight: 700 }}
                                  onClick={() => {
                                    if (colDiff.from_run_id && colDiff.to_run_id && onChangeComparisonView) {
                                      setFocusedPair(col.label);
                                      onChangeComparisonView({
                                        baselineRunId: colDiff.from_run_id,
                                        targetRunId: colDiff.to_run_id,
                                        persist: false
                                      });
                                    }
                                  }}
                                >
                                  {colDiff.delta_reporting != null
                                    ? fmtSignedMoney(cleanZero(colDiff.delta_reporting), ccy, false)
                                    : `${((colDiff.delta_pct ?? 0) * 100).toFixed(2)} pp`}
                                </button>
                              ) : (
                                <span className="muted">{lang === "ja" ? "未計算" : "Unavailable"}</span>
                              )}
                            </td>
                          );
                        })}
                        {matrix.cols.length === 2 ? (
                          <td className="num">
                            {matrix.interaction ? (
                              <strong>
                                {matrix.interaction.delta_reporting != null
                                  ? fmtSignedMoney(cleanZero(matrix.interaction.delta_reporting), ccy, false)
                                  : `${(matrix.interaction.delta_pct * 100).toFixed(2)} pp`}
                              </strong>
                            ) : (
                              <span className="muted">—</span>
                            )}
                          </td>
                        ) : null}
                      </tr>
                    </tbody>
                  </table>
                </TableScroll>
              ) : null}

              {/* Separate Portfolio Cross-Market Summary (Max Regret, W/T/L, Coverage — distinct from single-case ranking) */}
              {effectiveSubView === "matrix" && matrix?.portfolio_summaries && matrix.portfolio_summaries.length > 0 ? (
                <div style={{ marginTop: 6 }} data-testid="portfolio-cross-market-summary">
                  <div style={{ fontSize: "0.73rem", fontWeight: 600, marginBottom: 3 }}>
                    {lang === "ja"
                      ? "ポートフォリオ別クロス市場サマリー（最大リグレット・勝敗・カバレッジ）"
                      : "Portfolio Cross-Market Summary (Max Regret, Wins/Losses & Coverage)"}
                  </div>
                  <TableScroll>
                    <table className="data-table" style={{ fontSize: "0.73rem" }}>
                      <thead>
                        <tr>
                          <th>{lang === "ja" ? "ポートフォリオ" : "Portfolio"}</th>
                          <th className="num">{lang === "ja" ? "対象市場" : "Coverage"}</th>
                          <th className="num">{lang === "ja" ? "勝/分/負" : "W/T/L"}</th>
                          <th className="num">{lang === "ja" ? "最悪市場" : "Worst"}</th>
                          <th className="num">{lang === "ja" ? "最大リグレット" : "Max regret"}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {matrix.portfolio_summaries.map((ps) => (
                          <tr key={ps.portfolio_key}>
                            <td>
                              <strong>{ps.portfolio_label}</strong>
                              {ps.row_idx === matrix.minimax_regret_row_idx ? (
                                <span className="meta-pill up" style={{ marginLeft: 4, fontSize: "0.64rem" }}>
                                  {lang === "ja" ? "最小最大リグレット" : "Minimax regret"}
                                </span>
                              ) : null}
                            </td>
                            <td className="num">
                              {ps.present_markets}/{ps.total_markets}
                              {ps.shared_subset_only ? (lang === "ja" ? " (共通)" : " (shared)") : ""}
                            </td>
                            <td className="num">
                              {ps.wins}/{ps.ties}/{ps.losses}
                            </td>
                            <td className="num">{fmtVal(ps.worst_pnl_reporting, ps.worst_pnl_pct)}</td>
                            <td className="num">
                              {ps.max_regret_reporting != null
                                ? `${fmtSignedMoney(-Math.abs(ps.max_regret_reporting), ccy, false).replace("-", "")} (${ps.max_regret_market_label ?? ""})`
                                : ps.max_regret_pct != null
                                  ? `${(Math.abs(ps.max_regret_pct) * 100).toFixed(2)} pp`
                                  : "—"}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </TableScroll>
                </div>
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
                                  ? "1位"
                                  : "#1"
                                : r.gap_vs_best_reporting != null
                                  ? fmtSignedMoney(r.gap_vs_best_reporting, ccy, false)
                                  : r.gap_vs_best_pct != null
                                    ? `${(r.gap_vs_best_pct * 100).toFixed(2)} pp`
                                    : "—"}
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
          <button type="button" className="ghost-button" onClick={() => exportChartSpecToCsv(spec, verificationReport)}>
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
