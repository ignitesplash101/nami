/** Shared formatting, types, and AA-contrast heatmap palette for `AnalysisChartCard` views. */
import { currencySymbol } from "../../currency";
import type {
  ComparisonMatrixCell,
  ComparisonThresholdRule,
  PositionSizingRequest,
  SelectionContext,
  SensitivityHeatmapCell,
  ThresholdRuleMutation,
  WaterfallBarPoint
} from "../askApi";

export function cleanZero(v: number): number {
  return Math.abs(v) < 1e-9 ? 0 : v;
}

export function isCellPresent(cell: ComparisonMatrixCell | undefined): boolean {
  if (!cell) return false;
  if (typeof cell.status === "string") return cell.status === "present";
  return Boolean(cell.available);
}

export function sizeStepDecimals(inc: number): number {
  if (inc >= 1 - 1e-9) return 0;
  if (inc >= 0.1 - 1e-9) return 1;
  if (inc >= 0.01 - 1e-9) return 2;
  return 3;
}

function currencySymbolForSize(ccy: string): string {
  const code = ccy.trim().toUpperCase();
  if (!code) return "$";
  const sym = currencySymbol(code);
  if (sym === code && code === "CHF") return "CHF ";
  return sym === code ? "$" : sym;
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

export function sizeUnitInputHint(unit: string, ccy: string, lang: "en" | "ja"): string {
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

export const ALL_NINE_CURRENCIES = ["USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF"] as const;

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
