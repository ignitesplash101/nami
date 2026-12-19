/** URL & workspace-view parsing helpers for top-level workbench routing and Ask Nami deep links. */

export type AreaKey =
  | "scenario"
  | "book"
  | "horizons"
  | "var"
  | "wealth"
  | "optimize"
  | "compare"
  | "library";

export type RiskSubTabKey = "var" | "mc" | "drivers" | "whatif";

export interface ParsedLocationView {
  area: AreaKey;
  explicit: boolean;
  riskSubTab?: RiskSubTabKey;
  stressSubTab?: "scenarios" | "horizons";
}

export interface AskDeepLinkParams {
  analysisId?: string | null;
  runId?: string | null;
  chartId?: string | null;
  cmpId?: string | null;
  baseRunId?: string | null;
  targetRunId?: string | null;
  runIds?: string[] | null;
  ccy?: string | null;
  cmpTab?: string | null;
  cmpFm?: string | null;
  cmpMode?: string | null;
  cmpMetric?: string | null;
  expandOther?: boolean;
  markId?: string | null;
}

export function parseLocationView(search: string): ParsedLocationView {
  const params = new URLSearchParams(search);
  const view = params.get("view");
  const riskSubParam = params.get("risk_sub");
  const parsedRiskSub: RiskSubTabKey | undefined =
    riskSubParam === "var" ||
    riskSubParam === "mc" ||
    riskSubParam === "drivers" ||
    riskSubParam === "whatif"
      ? riskSubParam
      : undefined;
  const hasPermalink = params.has("saved") || params.has("share");
  if (view === "book" || view === "overview") return { area: "book", explicit: true };
  if (view === "horizons") return { area: "horizons", explicit: true, stressSubTab: "horizons" };
  if (view === "mc" || view === "monte-carlo") return { area: "var", explicit: true, riskSubTab: "mc" };
  if (view === "var") return { area: "var", explicit: true, riskSubTab: parsedRiskSub ?? "var" };
  if (view === "risk") return { area: "var", explicit: true, riskSubTab: parsedRiskSub ?? "drivers" };
  if (view === "wealth") return { area: "wealth", explicit: true };
  if (view === "optimize") return { area: "optimize", explicit: true };
  if (view === "compare" || view === "reports") return { area: "compare", explicit: true };
  if (view === "library" || view === "portfolios") return { area: "library", explicit: true };
  if (view === "scenario" || view === "stress") {
    return { area: "scenario", explicit: true, stressSubTab: "scenarios" };
  }
  return { area: "scenario", explicit: hasPermalink };
}

export function initialArea(): AreaKey {
  if (typeof window === "undefined") return "scenario";
  return parseLocationView(window.location.search).area;
}

export function isPrivatePortfolioKey(key: string | null | undefined): boolean {
  if (!key) return false;
  const lower = key.trim().toLowerCase();
  return lower === "custom" || lower.startsWith("saved:") || lower.startsWith("group:");
}

export function readInitialAskDeepLink(search?: string): AskDeepLinkParams | null {
  const rawSearch = search ?? (typeof window !== "undefined" ? window.location.search : "");
  if (!rawSearch) return null;
  const p = new URLSearchParams(rawSearch);
  const analysisId = p.get("analysis");
  const cmpId = p.get("cmp");
  const baseRunId = p.get("base");
  const targetRunId = p.get("target");
  const runsRaw = p.get("runs");
  const runIds = runsRaw ? runsRaw.split(",").filter(Boolean) : null;
  if (!analysisId && !cmpId && !(baseRunId && targetRunId) && !(runIds && runIds.length >= 2)) {
    return null;
  }
  const exp = p.get("expand");
  return {
    analysisId,
    runId: p.get("run"),
    chartId: p.get("chart"),
    cmpId,
    baseRunId,
    targetRunId,
    runIds,
    ccy: p.get("ccy"),
    cmpTab: p.get("cmp_tab"),
    cmpFm: p.get("cmp_fm"),
    cmpMode: p.get("cmp_mode"),
    cmpMetric: p.get("cmp_metric"),
    expandOther: exp === "1" || exp === "other",
    markId: p.get("mark")
  };
}
