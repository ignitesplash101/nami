/** Lazy-loaded Phase 74 "Ask Nami" Interactive Portfolio Analysis Dock / Drawer.
 * Non-modal resizable side dock on desktop; full-screen modal OverlayShell drawer
 * with reachable close header & sticky composer on mobile/tablet. Strictly admin-only. */
import {
  ArrowLeft,
  CheckCircle2,
  Copy,
  GitBranch,
  History,
  Play,
  RefreshCw,
  Send,
  ShieldAlert,
  Sparkles,
  Undo2,
  Unlock,
  X
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { OverlayShell } from "../OverlayShell";
import type { UnifiedPortfolioSelector } from "../types";
import {
  AnalysisChartCard,
  type ChartSelectionEvent,
  type ComparisonViewChange
} from "./AnalysisChartCard";
import {
  askAnalysisApi,
  compareAnalysesApi,
  createAnalysisRunApi,
  getAnalysisThread,
  listAnalyses,
  rerunAnalysisApi,
  reviewAnalysisApi,
  visualizeAnalysisApi,
  type AnalysisChartSpec,
  type AnalysisComparisonResponse,
  type AnalysisCostQuote,
  type AnalysisReviewRecord,
  type AnalysisRunRecord,
  type AnalysisThreadRecord,
  type AskAnalysisResponse,
  type DeterministicDiagnostic,
  type MissingCaseOffer,
  type MultiMarketTestOffer,
  type SelectionContext,
  type SensitivityHeatmapCell,
  type SizingVerificationReport
} from "./askApi";
import type { ScenarioResult } from "../types";

export interface AskDeepLinkSpec {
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

export interface AskLaunchIntent {
  id: number;
  openAnalysisId?: string | null;
  openComparisonId?: string | null;
  openRunId?: string | null;
  pinnedReportingCurrency?: string | null;
  baseline?: ScenarioResult | null;
  target?: ScenarioResult | null;
  focusTicker?: string | null;
  focusFactor?: string | null;
  currency: string;
}

export interface AskNamiDockProps {
  isOpen: boolean;
  isDesktop: boolean;
  onClose: () => void;
  activeScopeLabel: string;
  activeSelector: UnifiedPortfolioSelector | null;
  activeHoldings?: Record<string, number> | null;
  activeNav?: number | null;
  currency: string;
  initialDeepLink?: AskDeepLinkSpec | null;
  launchIntent?: AskLaunchIntent | null;
  selectedMarkPrompt?: string | null;
  sourceAreaLabel?: string | null;
  onReturnToSource?: () => void;
}

/** True when the selector names the book that produced this result. */
export function selectorMatchesResult(
  selector: UnifiedPortfolioSelector | null,
  res: ScenarioResult
): boolean {
  if (!selector) return false;
  const key = selector.portfolio_id
    ? `saved:${selector.portfolio_id}`
    : selector.group_id
      ? `group:${selector.group_id}`
      : selector.portfolio_key;
  return key != null && key === res.portfolio_key;
}

function scenarioHoldingsWeights(res: ScenarioResult): Record<string, number> {
  const fromRes = (res as unknown as { portfolio_holdings?: Record<string, number> | null }).portfolio_holdings;
  if (fromRes && typeof fromRes === "object") {
    const valid: Record<string, number> = {};
    for (const [k, v] of Object.entries(fromRes)) {
      if (k && typeof v === "number" && Number.isFinite(v) && Math.abs(v) > 1e-9) {
        valid[k] = v;
      }
    }
    if (Object.keys(valid).length > 0) return valid;
  }
  const out: Record<string, number> = {};
  const byTk = res.portfolio_pnl?.by_ticker_total ?? {};
  const keys = Object.keys(byTk).filter((k) => k && !k.startsWith("__"));
  const n = Math.max(1, keys.length);
  for (const k of keys) out[k] = 1 / n;
  return out;
}

function scenarioShocksRecord(res: ScenarioResult): Record<string, number> {
  const out: Record<string, number> = {};
  for (const fs of res.factor_shocks ?? []) {
    if (fs.factor && Number.isFinite(fs.shock)) out[fs.factor] = fs.shock;
  }
  return out;
}

function parsePreviewLimitsFromUrl(): { isPreview: boolean; mutation: { op: "replace_all"; rules: Array<{ rule_id: string; label: string; kind: string; market_role: string; threshold_value: number; currency: string; unit: string; enabled: boolean }>; is_preview: boolean } | null } {
  if (typeof window === "undefined") return { isPreview: false, mutation: null };
  const params = new URLSearchParams(window.location.search);
  const isPreview = params.get("preview") === "1";
  const raw = params.get("limits");
  if (!isPreview || !raw) return { isPreview, mutation: null };
  const rules = raw
    .split(",")
    .map((part, idx) => {
      const [kind, role, valStr, ccy] = part.split(":");
      const v = Number(valStr);
      if (!kind || !Number.isFinite(v) || v < 0) return null;
      return {
        rule_id: kind === "max_upside_cost" ? "rebound_upside_cap" : kind === "min_savings" ? "selloff_protection" : `preview_${idx}`,
        label: kind === "max_upside_cost" ? "Maximum rebound upside given up" : "Minimum sell-off loss avoided",
        kind,
        market_role: role || (kind === "max_upside_cost" ? "rebound" : "selloff"),
        threshold_value: v,
        currency: ccy || "SGD",
        unit: "reporting_money",
        enabled: true
      };
    })
    .filter((x): x is NonNullable<typeof x> => x !== null);
  return {
    isPreview,
    mutation: rules.length > 0 ? { op: "replace_all", rules, is_preview: true } : null
  };
}

export function AskNamiDock({
  isOpen,
  isDesktop,
  onClose,
  activeScopeLabel,
  activeSelector,
  activeHoldings,
  activeNav,
  currency,
  initialDeepLink,
  launchIntent = null,
  selectedMarkPrompt,
  sourceAreaLabel = null,
  onReturnToSource
}: AskNamiDockProps) {
  const { lang } = useLanguage();
  const [prompt, setPrompt] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [threads, setThreads] = useState<AnalysisThreadRecord[]>([]);
  const [activeThread, setActiveThread] = useState<AnalysisThreadRecord | null>(null);
  const [threadRuns, setThreadRuns] = useState<AnalysisRunRecord[]>([]);
  const [activeRunId, setActiveRunId] = useState<string | null>(null);
  const [lastResponse, setLastResponse] = useState<AskAnalysisResponse | null>(null);
  const [activeComparison, setActiveComparison] = useState<AnalysisComparisonResponse | null>(null);
  const [activeCharts, setActiveCharts] = useState<AnalysisChartSpec[]>([]);
  const [activeChartIdx, setActiveChartIdx] = useState(0);
  const [activeSelection, setActiveSelection] = useState<ChartSelectionEvent | null>(null);
  const [pendingLockBranch, setPendingLockBranch] = useState<{
    cell: SensitivityHeatmapCell;
    ctx: SelectionContext;
    lockedAxes: string[];
    reason: string;
  } | null>(null);
  const [localDiags, setLocalDiags] = useState<DeterministicDiagnostic[] | null>(null);
  const [pendingQuote, setPendingQuote] = useState<AnalysisCostQuote | null>(null);
  const [activeReview, setActiveReview] = useState<AnalysisReviewRecord | null>(null);
  const [lastVerificationReport, setLastVerificationReport] = useState<SizingVerificationReport | null>(null);
  const [copiedLink, setCopiedLink] = useState(false);
  const [dockWidth, setDockWidth] = useState(440);

  // Monotonic sequence + AbortController guard so delayed responses never overwrite active selection.
  const reqSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const tabIdRef = useRef(`tab_${Math.random().toString(36).slice(2, 10)}`);
  const handledLaunchRef = useRef<number>(0);
  const restoredDeepLinkKeyRef = useRef<string | null>(null);
  const prevLangRef = useRef(lang);

  const beginRequest = useCallback(() => {
    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    const seq = ++reqSeqRef.current;
    return { seq, signal: ctrl.signal };
  }, []);

  useEffect(() => () => abortRef.current?.abort(), []);

  // Apply resizable desktop dock width via CSS custom property on document root.
  useEffect(() => {
    if (!isDesktop || !isOpen) return;
    document.documentElement.style.setProperty("--ask-dock-w", `${dockWidth}px`);
    window.dispatchEvent(new Event("resize"));
    return () => {
      document.documentElement.style.removeProperty("--ask-dock-w");
    };
  }, [dockWidth, isDesktop, isOpen]);

  const activeChart = activeCharts[activeChartIdx] ?? activeCharts[0] ?? null;
  const activeRun = useMemo(
    () => threadRuns.find((r) => r.run_id === activeRunId) ?? null,
    [threadRuns, activeRunId]
  );

  // Strictly bind pinned scope/currency/dates to the active investigation — NEVER borrow workspace header!
  const pinnedScopeLabel = activeRun?.scope_label ?? lastResponse?.scope_label ?? activeScopeLabel;
  const pinnedCurrency =
    activeComparison?.reporting_currency ??
    activeChart?.reporting_currency ??
    lastResponse?.reporting_currency ??
    activeRun?.reporting_currency ??
    currency;
  const pinnedPricingDate = activeRun?.effective_pricing_date ?? activeChart?.provenance.effective_pricing_date ?? null;
  const pinnedFactorDate = activeRun?.effective_factor_date ?? activeChart?.provenance.effective_factor_date ?? null;
  const pinnedHorizon = activeRun?.horizon_label ?? activeChart?.provenance.horizon ?? null;
  const pinnedDataComplete =
    activeRun?.data_complete ?? lastResponse?.data_complete ?? activeChart?.provenance.data_complete ?? true;
  const workspaceDiffersFromPinned =
    Boolean(activeRun) &&
    pinnedScopeLabel.trim().toLowerCase() !== activeScopeLabel.trim().toLowerCase();

  const syncUrlParams = useCallback(
    (
      analysisId: string | null,
      runId: string | null,
      chartId: string | null,
      push = false,
      cmp?: AnalysisComparisonResponse | null,
      selectedMark?: string | null
    ) => {
      if (typeof window === "undefined") return;
      try {
        const url = new URL(window.location.href);
        const setOrDel = (k: string, v: string | null | undefined) => {
          if (v) url.searchParams.set(k, v);
          else url.searchParams.delete(k);
        };
        setOrDel("analysis", analysisId);
        setOrDel("run", runId);
        setOrDel("chart", chartId);
        if (cmp) {
          setOrDel("cmp", cmp.comparison_id);
          setOrDel("base", cmp.baseline_run_id);
          setOrDel("target", cmp.target_run_id);
          const allIds = cmp.ordered_run_ids && cmp.ordered_run_ids.length >= 2 ? cmp.ordered_run_ids : null;
          setOrDel("runs", allIds && allIds.length >= 3 ? allIds.join(",") : null);
          setOrDel("ccy", cmp.reporting_currency);
          setOrDel("cmp_tab", cmp.persisted_view?.active_tab ?? "holdings");
          setOrDel(
            "cmp_fm",
            cmp.persisted_view?.factor_method === "shapley" ? "shapley" : null
          );
          setOrDel(
            "cmp_mode",
            cmp.comparison_mode && cmp.comparison_mode !== "pairwise" ? cmp.comparison_mode : null
          );
          setOrDel(
            "cmp_metric",
            cmp.persisted_view?.sort_metric && cmp.persisted_view.sort_metric !== "smallest_loss"
              ? cmp.persisted_view.sort_metric
              : null
          );
          setOrDel("expand", cmp.persisted_view?.expand_other ? "1" : null);
          setOrDel("mark", selectedMark ?? cmp.persisted_view?.selected_mark_id ?? null);
          const te = cmp.threshold_evaluation;
          if (te?.is_preview) {
            setOrDel("preview", "1");
            const encoded = te.rules
              .map((r) => `${r.kind}:${r.market_role ?? "all"}:${r.threshold_value}:${r.currency ?? cmp.reporting_currency}`)
              .join(",");
            setOrDel("limits", encoded || null);
          } else {
            setOrDel("preview", null);
            setOrDel("limits", null);
          }
        } else {
          setOrDel("cmp", null);
          setOrDel("base", null);
          setOrDel("target", null);
          setOrDel("runs", null);
          setOrDel("ccy", null);
          setOrDel("cmp_tab", null);
          setOrDel("cmp_fm", null);
          setOrDel("cmp_mode", null);
          setOrDel("cmp_metric", null);
          setOrDel("expand", null);
          setOrDel("mark", null);
          setOrDel("preview", null);
          setOrDel("limits", null);
        }
        if (push) window.history.pushState(window.history.state, "", url.toString());
        else window.history.replaceState(window.history.state, "", url.toString());
      } catch {
        // Ignore history restrictions in sandboxed test frames.
      }
    },
    []
  );

  const applyComparisonResponse = useCallback(
    (cmp: AnalysisComparisonResponse, preferFactors = false, pushUrl = false) => {
      setActiveComparison(cmp);
      if (cmp.verification_report) {
        setLastVerificationReport(cmp.verification_report);
      } else if (cmp.persisted_view?.verification_report) {
        setLastVerificationReport(cmp.persisted_view.verification_report);
      } else {
        setLastVerificationReport(null);
      }
      const specs: AnalysisChartSpec[] = [];
      if (preferFactors) {
        if (cmp.factors_chart) specs.push(cmp.factors_chart);
        if (cmp.holdings_chart) specs.push(cmp.holdings_chart);
      } else {
        if (cmp.holdings_chart) specs.push(cmp.holdings_chart);
        if (cmp.factors_chart) specs.push(cmp.factors_chart);
      }
      if (!specs.length && cmp.chart) specs.push(cmp.chart);
      setActiveCharts(specs);
      setActiveChartIdx(0);
      if (cmp.target_run_id) setActiveRunId(cmp.target_run_id);
      setLastResponse((prev) => ({
        analysis_id: cmp.analysis_id,
        run_id: cmp.target_run_id ?? prev?.run_id ?? "",
        parent_run_id: cmp.baseline_run_id ?? prev?.parent_run_id ?? null,
        chart_id: specs[0]?.chart_id ?? null,
        comparison_id: cmp.comparison_id ?? null,
        thread_version: prev?.thread_version ?? activeThread?.version ?? 1,
        operation_kind: "explain_or_visualize",
        answer_markdown: cmp.summary_markdown,
        facts: cmp.facts,
        assumption_diff: cmp.driver_differences,
        chart: specs[0] ?? cmp.chart,
        charts: specs,
        reporting_currency: cmp.reporting_currency,
        comparison: cmp,
        actual_cost_usd: 0,
        deep_link_path: cmp.deep_link_path ?? prev?.deep_link_path ?? "/",
        warnings: cmp.warnings,
        disclaimer: prev?.disclaimer ?? "Hypothetical stress explorer; educational/research use only."
      }));
      syncUrlParams(
        cmp.analysis_id,
        cmp.target_run_id ?? activeRunId,
        specs[0]?.chart_id ?? null,
        pushUrl,
        cmp
      );
    },
    [activeRunId, activeThread?.version, syncUrlParams]
  );

  const hydrateThread = useCallback(
    async (
      analysisId: string,
      preferredRunId?: string | null,
      preferredChartId?: string | null,
      syncHistory = false,
      preferredComparisonId?: string | null,
      pinnedReportingCurrency?: string | null
    ) => {
      const { seq, signal } = beginRequest();
      setBusy(true);
      setError(null);
      setActiveSelection(null);
      setPendingLockBranch(null);
      setActiveComparison(null);
      setLastVerificationReport(null);
      setLastResponse(null);
      try {
        const data = await getAnalysisThread(analysisId, signal);
        if (reqSeqRef.current !== seq) return;
        setActiveThread(data.thread);
        setThreadRuns(data.runs);
        const explicitCmpId =
          preferredComparisonId ||
          (!preferredRunId
            ? data.thread.active_comparison_id ||
              (Array.isArray(data.thread.comparisons) && data.thread.comparisons.length > 0
                ? data.thread.comparisons[data.thread.comparisons.length - 1].comparison_id
                : null)
            : null);
        if (explicitCmpId) {
          const savedCmpMeta = (data.thread.comparisons ?? []).find(
            (c) => c.comparison_id === explicitCmpId
          );
          const ccyToUse =
            pinnedReportingCurrency ||
            savedCmpMeta?.reporting_currency ||
            data.thread.active_currency ||
            null;
          const cmp = await compareAnalysesApi(
            {
              comparison_id: explicitCmpId,
              analysis_id: data.thread.analysis_id,
              reporting_currency: ccyToUse,
              persist: false,
              client_tab_id: tabIdRef.current,
              language: lang
            },
            signal
          );
          if (reqSeqRef.current !== seq) return;
          applyComparisonResponse(cmp, savedCmpMeta?.active_tab === "factors", syncHistory);
          return;
        }
        const targetRunId = preferredRunId || data.thread.active_run_id;
        setActiveRunId(targetRunId);
        const targetRun = data.runs.find((r) => r.run_id === targetRunId) ?? data.runs[0] ?? null;
        if (targetRun) {
          const list = targetRun.charts ?? [];
          setActiveCharts(list);
          const idx = preferredChartId
            ? Math.max(
                0,
                list.findIndex((c) => c.chart_id === preferredChartId)
              )
            : 0;
          setActiveChartIdx(idx);
          setActiveReview(targetRun.reviews[targetRun.reviews.length - 1] ?? null);
          const chosenChart = list[idx] ?? list[0] ?? null;
          if (syncHistory) syncUrlParams(data.thread.analysis_id, targetRun.run_id, chosenChart?.chart_id ?? null);
        }
      } catch (e) {
        if (signal.aborted || reqSeqRef.current !== seq) return;
        setError(e instanceof Error ? e.message : "Failed to load analysis thread.");
      } finally {
        if (reqSeqRef.current === seq) setBusy(false);
      }
    },
    [beginRequest, syncUrlParams, applyComparisonResponse, lang]
  );

  // Sync browser Back/Forward navigation on ?analysis=&run=&chart=&cmp=&runs=...
  useEffect(() => {
    if (!isOpen) return;
    const onPop = () => {
      const params = new URLSearchParams(window.location.search);
      const a = params.get("analysis");
      const r = params.get("run");
      const c = params.get("chart");
      const cmpId = params.get("cmp");
      const base = params.get("base");
      const target = params.get("target");
      const runsRaw = params.get("runs");
      const runIds = runsRaw ? runsRaw.split(",").filter(Boolean) : undefined;
      const cmpTab = params.get("cmp_tab");
      const exp = params.get("expand");
      void (async () => {
        if (a) await hydrateThread(a, r, c, false);
        if (cmpId || (base && target) || (runIds && runIds.length >= 2)) {
          try {
            const pvUrl = parsePreviewLimitsFromUrl();
            const cmp = await compareAnalysesApi({
              comparison_id: cmpId ?? null,
              baseline_run_id: base ?? null,
              target_run_id: target ?? null,
              run_ids: runIds,
              analysis_id: a ?? null,
              reporting_currency: params.get("ccy") ?? null,
              group_by: cmpTab === "factors" ? "factor" : "holding",
              factor_method: params.get("cmp_fm") === "shapley" ? "shapley" : "direct",
              comparison_mode: (params.get("cmp_mode") as "pairwise" | "multi_case" | "matrix_2x2" | null) ?? null,
              sort_metric: (params.get("cmp_metric") as "smallest_loss" | "largest_loss" | "signed_pnl" | null) ?? null,
              expand_other: exp === "1" || exp === "other",
              selected_mark_id: params.get("mark") ?? null,
              threshold_mutation: pvUrl.mutation,
              is_preview: pvUrl.isPreview,
              persist: false,
              language: lang
            });
            applyComparisonResponse(cmp, cmpTab === "factors", false);
          } catch {
            // Leave thread state intact if comparison expired
          }
        }
      })();
    };
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, [isOpen, hydrateThread, applyComparisonResponse, lang]);

  useEffect(() => {
    if (!isOpen) return;
    void listAnalyses()
      .then((res) => setThreads(res.threads))
      .catch(() => {});
  }, [isOpen]);

  const hydrateThreadRef = useRef(hydrateThread);
  hydrateThreadRef.current = hydrateThread;
  const langRef = useRef(lang);
  langRef.current = lang;

  // Restore boot deep-link ONCE per distinct URL spec.
  // Only mark `restoredDeepLinkKeyRef` AFTER successful hydration so React StrictMode
  // double-invocation / abort-on-unmount NEVER leaves the dock empty!
  useEffect(() => {
    if (!isOpen || !initialDeepLink) return;
    const {
      analysisId,
      runId,
      chartId,
      cmpId,
      baseRunId,
      targetRunId,
      runIds,
      ccy,
      cmpTab,
      cmpFm,
      cmpMode,
      cmpMetric,
      expandOther,
      markId
    } = initialDeepLink;
    if (!analysisId && !cmpId && !(baseRunId && targetRunId) && !(runIds && runIds.length >= 2)) return;
    const dlKey = JSON.stringify([analysisId, runId, chartId, cmpId, baseRunId, targetRunId, runIds, ccy, cmpTab, cmpFm, cmpMode, cmpMetric, expandOther, markId]);
    if (restoredDeepLinkKeyRef.current === dlKey) return;
    let cancelled = false;
    void (async () => {
      if (analysisId) {
        await hydrateThreadRef.current(analysisId, runId, chartId, false);
      }
      if (cancelled) return;
      if (cmpId || (baseRunId && targetRunId) || (runIds && runIds.length >= 2)) {
        try {
          const pvUrl = parsePreviewLimitsFromUrl();
          const cmp = await compareAnalysesApi({
            comparison_id: cmpId ?? null,
            baseline_run_id: baseRunId ?? null,
            target_run_id: targetRunId ?? null,
            run_ids: runIds ?? undefined,
            analysis_id: analysisId ?? null,
            reporting_currency: ccy ?? null,
            group_by: cmpTab === "factors" ? "factor" : "holding",
            factor_method: cmpFm === "shapley" ? "shapley" : "direct",
            comparison_mode: (cmpMode as "pairwise" | "multi_case" | "matrix" | "matrix_2x2" | null) ?? null,
            sort_metric: (cmpMetric as "smallest_loss" | "largest_loss" | "signed_pnl" | null) ?? null,
            expand_other: Boolean(expandOther),
            selected_mark_id: markId ?? null,
            threshold_mutation: pvUrl.mutation,
            is_preview: pvUrl.isPreview,
            persist: false,
            language: langRef.current
          });
          if (!cancelled) {
            applyComparisonRef.current(cmp, cmpTab === "factors", false);
          }
        } catch (e) {
          if (!cancelled) {
            setError(e instanceof Error ? e.message : "Failed to reopen saved comparison.");
          }
        }
      }
      if (!cancelled) {
        restoredDeepLinkKeyRef.current = dlKey;
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [isOpen, initialDeepLink]);

  const latestComparisonRef = useRef(activeComparison);
  latestComparisonRef.current = activeComparison;
  const latestChartRef = useRef(activeChart);
  latestChartRef.current = activeChart;
  const applyComparisonRef = useRef(applyComparisonResponse);
  applyComparisonRef.current = applyComparisonResponse;

  // Re-localize active persisted comparison cleanly at $0 when UI language toggles (EN <-> JA)
  useEffect(() => {
    if (!isOpen) return;
    if (prevLangRef.current === lang) return;
    prevLangRef.current = lang;
    const curCmp = latestComparisonRef.current;
    if (!curCmp) return;
    const br = latestChartRef.current?.comparison_bridge;
    let cancelled = false;
    void compareAnalysesApi({
      comparison_id: curCmp.comparison_id ?? null,
      run_ids:
        curCmp.ordered_run_ids && curCmp.ordered_run_ids.length >= 2
          ? curCmp.ordered_run_ids
          : undefined,
      baseline_run_id: curCmp.baseline_run_id ?? null,
      target_run_id: curCmp.target_run_id ?? null,
      analysis_id: curCmp.analysis_id,
      reporting_currency: curCmp.reporting_currency,
      group_by: br?.active_group_by === "factor" ? "factor" : "holding",
      factor_method: br?.active_factor_method === "shapley" ? "shapley" : "direct",
      expand_other: Boolean(br?.other_expanded),
      comparison_mode: (curCmp.comparison_mode as "pairwise" | "multi_case" | "matrix" | "matrix_2x2" | null) ?? null,
      sort_metric:
        (curCmp.persisted_view?.sort_metric as "smallest_loss" | "largest_loss" | "signed_pnl" | null) ??
        null,
      reference_run_id: curCmp.reference_run_id ?? curCmp.persisted_view?.reference_run_id ?? null,
      threshold_rules: curCmp.comparison_id
        ? undefined
        : curCmp.threshold_evaluation?.rules ?? curCmp.persisted_view?.threshold_rules ?? undefined,
      sizing_request: curCmp.position_sizing?.active_request
        ? { ...curCmp.position_sizing.active_request, client_tab_id: tabIdRef.current }
        : null,
      client_tab_id: tabIdRef.current,
      persist: false,
      language: lang
    })
      .then((cmp) => {
        if (!cancelled) applyComparisonRef.current(cmp, br?.active_group_by === "factor", false);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [lang, isOpen]);

  // Promote client-side CompareArea / ResultsPanel "Explain change" launch OR direct Reports reopen into durable server comparison
  useEffect(() => {
    if (!isOpen || !launchIntent || launchIntent.id === handledLaunchRef.current) return;
    const intentId = launchIntent.id;
    let cancelled = false;
    if (launchIntent.openAnalysisId) {
      void hydrateThreadRef
        .current(
          launchIntent.openAnalysisId,
          launchIntent.openRunId ?? null,
          null,
          true,
          launchIntent.openComparisonId ?? null,
          launchIntent.pinnedReportingCurrency ?? null
        )
        .then(() => {
          if (!cancelled) handledLaunchRef.current = intentId;
        });
      return () => {
        cancelled = true;
      };
    }
    handledLaunchRef.current = intentId;
    if (!launchIntent.target) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    setActiveSelection(null);
    void (async () => {
      try {
        const targ = launchIntent.target!;
        const base = launchIntent.baseline ?? null;
        // A result can belong to another book than the one selected now, or to an earlier
        // version of a typed-in book, so each one is priced on its own holdings.
        const bookOf = (res: ScenarioResult) => {
          const isActiveBook = selectorMatchesResult(activeSelector, res);
          return {
            selector: isActiveBook ? activeSelector : null,
            portfolio_holdings: isActiveBook ? null : scenarioHoldingsWeights(res),
            portfolio_name: res.portfolio_name || activeScopeLabel,
            portfolio_nav: res.portfolio_nav ?? (isActiveBook ? activeNav ?? null : null)
          };
        };
        if (base) {
          const runA = await createAnalysisRunApi(
            {
              ...bookOf(base),
              reporting_currency: base.reporting_currency ?? launchIntent.currency,
              as_of_date: base.market_date || null,
              scenario_text: base.scenario_text || "Scenario A",
              factor_shocks: scenarioShocksRecord(base),
              branch_label: (base.scenario_text || "Scenario A").slice(0, 48),
              language: lang
            },
            signal
          );
          if (reqSeqRef.current !== seq) return;
          const runB = await createAnalysisRunApi(
            {
              analysis_id: runA.analysis_id,
              ...bookOf(targ),
              reporting_currency: targ.reporting_currency ?? launchIntent.currency,
              as_of_date: targ.market_date || null,
              scenario_text: targ.scenario_text || "Scenario B",
              factor_shocks: scenarioShocksRecord(targ),
              branch_label: (targ.scenario_text || "Scenario B").slice(0, 48),
              language: lang
            },
            signal
          );
          if (reqSeqRef.current !== seq) return;
          const cmp = await compareAnalysesApi(
            {
              baseline_run_id: runA.run_id,
              target_run_id: runB.run_id,
              analysis_id: runA.analysis_id,
              reporting_currency: launchIntent.currency,
              group_by: launchIntent.focusFactor ? "factor" : "holding",
              selected_mark_id: launchIntent.focusTicker ?? launchIntent.focusFactor ?? null,
              persist: true,
              language: lang
            },
            signal
          );
          if (reqSeqRef.current !== seq) return;
          const updated = await getAnalysisThread(runA.analysis_id, signal);
          if (reqSeqRef.current !== seq) return;
          setActiveThread(updated.thread);
          setThreadRuns(updated.runs);
          applyComparisonResponse(cmp, Boolean(launchIntent.focusFactor), true);
        } else {
          const runOne = await createAnalysisRunApi(
            {
              ...bookOf(targ),
              reporting_currency: targ.reporting_currency ?? launchIntent.currency,
              as_of_date: targ.market_date || null,
              scenario_text: targ.scenario_text || "Active Scenario",
              factor_shocks: scenarioShocksRecord(targ),
              branch_label: (targ.scenario_text || "Active Scenario").slice(0, 48),
              language: lang
            },
            signal
          );
          if (reqSeqRef.current !== seq) return;
          await hydrateThread(runOne.analysis_id, runOne.run_id, runOne.charts[0]?.chart_id ?? null, true);
        }
      } catch (e) {
        if (signal.aborted || reqSeqRef.current !== seq) return;
        setError(e instanceof Error ? e.message : "Failed to explain change.");
      } finally {
        if (reqSeqRef.current === seq) setBusy(false);
      }
    })();
  }, [
    isOpen,
    launchIntent,
    beginRequest,
    activeSelector,
    activeScopeLabel,
    activeNav,
    lang,
    applyComparisonResponse,
    hydrateThread
  ]);

  useEffect(() => {
    if (selectedMarkPrompt) {
      setPrompt(selectedMarkPrompt);
    }
  }, [selectedMarkPrompt]);

  function startFreshWorkspaceThread() {
    abortRef.current?.abort();
    reqSeqRef.current += 1;
    setBusy(false);
    setActiveThread(null);
    setThreadRuns([]);
    setActiveRunId(null);
    setActiveCharts([]);
    setActiveChartIdx(0);
    setLastResponse(null);
    setActiveComparison(null);
    setActiveSelection(null);
    setPendingLockBranch(null);
    setLocalDiags(null);
    setPendingQuote(null);
    setActiveReview(null);
    setError(null);
    syncUrlParams(null, null, null, true);
  }

  async function submitPrompt(
    rawText: string,
    opts?: {
      selectedId?: string;
      selectedCell?: [number, number];
      selectionContext?: SelectionContext | null;
      allowPaidReview?: boolean;
      maxApprovedCostUsd?: number;
      requestId?: string;
    }
  ) {
    const q = rawText.trim();
    if (!q || busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    setPendingQuote(null);
    setPendingLockBranch(null);
    // Attach currently selected mark context OR active persisted comparison context automatically
    // so follow-up questions stay anchored to the user's chosen comparison set!
    const selCtx =
      opts?.selectionContext !== undefined
        ? opts.selectionContext
        : activeSelection?.selectionContext ??
          (activeComparison
            ? {
                analysis_id: activeThread?.analysis_id ?? activeComparison.analysis_id,
                run_id: activeRunId ?? activeComparison.target_run_id ?? null,
                comparison_id: activeComparison.comparison_id ?? null,
                baseline_run_id: activeComparison.baseline_run_id ?? null,
                target_run_id: activeComparison.target_run_id ?? null
              }
            : null);
    const selCell =
      opts?.selectedCell ??
      (activeSelection?.cell ? ([activeSelection.cell.row_idx, activeSelection.cell.col_idx] as [number, number]) : null);
    const selId = opts?.selectedId ?? activeSelection?.id ?? null;

    try {
      const resp = await askAnalysisApi(
        {
          prompt: q,
          analysis_id: activeThread?.analysis_id ?? null,
          run_id: activeRunId ?? null,
          comparison_id: activeComparison?.comparison_id ?? null,
          expected_thread_version: activeThread?.version ?? null,
          client_tab_id: tabIdRef.current,
          selector: activeThread ? null : activeSelector,
          portfolio_holdings: activeThread || activeSelector ? null : activeHoldings ?? null,
          portfolio_name: activeThread ? pinnedScopeLabel : activeScopeLabel,
          portfolio_nav: activeThread ? null : activeNav ?? null,
          reporting_currency: activeThread ? null : currency,
          selected_id: selId,
          selected_cell: selCell,
          selection_context: selCtx,
          request_id: opts?.requestId ?? null,
          allow_paid_review: opts?.allowPaidReview ?? false,
          allow_search: false,
          max_approved_cost_usd: opts?.maxApprovedCostUsd ?? null
        },
        signal
      );
      if (reqSeqRef.current !== seq) return;
      setLastResponse(resp);
      setActiveRunId(resp.run_id);
      if (resp.comparison) {
        setActiveComparison(resp.comparison);
      } else if (resp.operation_kind !== "explain_or_visualize") {
        setActiveComparison(null);
      }
      const nextCharts =
        resp.charts && resp.charts.length > 0 ? resp.charts : resp.chart ? [resp.chart] : activeCharts;
      setActiveCharts(nextCharts);
      setActiveChartIdx(0);
      if (resp.verification_status) {
        setLastVerificationReport({
          verification_status: resp.verification_status,
          verification_summary: resp.verification_summary ?? resp.answer_markdown,
          predicted_vs_actual: resp.predicted_vs_actual ?? [],
          partial_failures: resp.partial_failures ?? [],
          original_comparison_id: resp.original_comparison_id ?? null,
          currency: resp.reporting_currency
        });
      } else if (resp.comparison?.position_sizing) {
        setLastVerificationReport(null);
      }
      if (resp.review) setActiveReview(resp.review);
      if (resp.cost_quote && !resp.review) setPendingQuote(resp.cost_quote);
      setPrompt("");
      const updated = await getAnalysisThread(resp.analysis_id, signal);
      if (reqSeqRef.current !== seq) return;
      setActiveThread(updated.thread);
      setThreadRuns(updated.runs);
      const keptCmp =
        resp.comparison ?? (resp.operation_kind === "explain_or_visualize" ? activeComparison : null);
      syncUrlParams(
        resp.analysis_id,
        resp.run_id,
        nextCharts[0]?.chart_id ?? resp.chart_id ?? null,
        true,
        keptCmp,
        resp.selection_context?.mark_id ?? null
      );
      const all = await listAnalyses();
      if (reqSeqRef.current === seq) setThreads(all.threads);
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Ask Nami request failed.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleLocalDiagnosticsOnly() {
    if (!activeRunId || busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    setPendingQuote(null);
    try {
      const res = await reviewAnalysisApi(
        {
          run_id: activeRunId,
          mode: "deterministic",
          allow_search: false
        },
        signal
      );
      if (reqSeqRef.current !== seq) return;
      setLocalDiags(res.deterministic_diagnostics ?? []);
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Local diagnostics failed.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleEstimateReview() {
    if (!activeRunId || busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    try {
      const res = await reviewAnalysisApi(
        {
          run_id: activeRunId,
          mode: "estimate",
          allow_search: false
        },
        signal
      );
      if (reqSeqRef.current !== seq) return;
      setLocalDiags(res.deterministic_diagnostics ?? []);
      setPendingQuote(res.cost_quote ?? null);
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Failed to estimate review cost.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleRunGeminiReview(checkAndRerun: boolean) {
    if (!activeRunId || !pendingQuote || busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    try {
      if (checkAndRerun) {
        const res = await rerunAnalysisApi(
          {
            run_id: activeRunId,
            mode: "review_and_rerun",
            allow_search: false,
            max_approved_cost_usd: pendingQuote.max_cost_usd,
            language: lang
          },
          signal
        );
        if (reqSeqRef.current !== seq) return;
        if (res.review) setActiveReview(res.review);
        if (res.run) {
          setActiveRunId(res.run.run_id);
          if (res.run.charts.length > 0) {
            setActiveCharts(res.run.charts);
            setActiveChartIdx(0);
          }
        }
        setPendingQuote(null);
        if (activeThread) {
          await hydrateThread(activeThread.analysis_id, res.run?.run_id ?? activeRunId, null, true);
        }
      } else {
        const res = await reviewAnalysisApi(
          {
            run_id: activeRunId,
            mode: "gemini",
            allow_search: false,
            max_approved_cost_usd: pendingQuote.max_cost_usd
          },
          signal
        );
        if (reqSeqRef.current !== seq) return;
        if (res.review) setActiveReview(res.review);
        setPendingQuote(null);
      }
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Gemini assumption review failed.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleSwitchChart(chartType: AnalysisChartSpec["chart_type"], ccyOverride?: string) {
    if (!activeRunId || busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    setActiveSelection(null);
    try {
      const spec = await visualizeAnalysisApi(
        {
          run_id: activeRunId,
          chart_type: chartType,
          reporting_currency: ccyOverride ?? null,
          language: lang
        },
        signal
      );
      if (reqSeqRef.current !== seq) return;
      setActiveComparison(null);
      setActiveCharts([spec]);
      setActiveChartIdx(0);
      syncUrlParams(activeThread?.analysis_id ?? null, activeRunId, spec.chart_id, false, null);
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Chart update failed.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleExactReplay() {
    if (!activeRunId || busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    try {
      const res = await rerunAnalysisApi({ run_id: activeRunId, mode: "replay", language: lang }, signal);
      if (reqSeqRef.current !== seq) return;
      if (res.summary_markdown) {
        setLastResponse((prev) =>
          prev
            ? { ...prev, answer_markdown: res.summary_markdown!, operation_kind: "replay", actual_cost_usd: 0 }
            : prev
        );
      }
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Exact replay failed.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleBranchFromCell(
    cell: SensitivityHeatmapCell,
    ctx: SelectionContext,
    scopedUnlockFactors: string[] = []
  ) {
    if (!activeRunId || busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    setPendingLockBranch(null);
    const reqId = `branch_${activeRunId}_${cell.row_idx}_${cell.col_idx}_${scopedUnlockFactors.join("_")}`;
    try {
      const res = await rerunAnalysisApi(
        {
          run_id: activeRunId,
          mode: "branch_from_cell",
          row_idx: cell.row_idx,
          col_idx: cell.col_idx,
          scoped_unlock_factors: scopedUnlockFactors,
          request_id: reqId,
          branch_label: `${cell.x_factor} ${cell.x_label} / ${cell.y_factor} ${cell.y_label}`,
          language: lang
        },
        signal
      );
      if (reqSeqRef.current !== seq) return;
      if (res.requires_scoped_unlock && res.locked_axes_blocked && res.locked_axes_blocked.length > 0) {
        setPendingLockBranch({
          cell,
          ctx,
          lockedAxes: res.locked_axes_blocked,
          reason:
            lang === "ja"
              ? `親ケースでロックされたファクター (${res.locked_axes_blocked.join(", ")}) を上書きするには明示的なスコープ解除が必要です。`
              : `Locked axis factor(s) (${res.locked_axes_blocked.join(", ")}) require an explicit scoped override before branching from this cell.`
        });
        return;
      }
      setActiveSelection(null);
      if (res.run) {
        setActiveRunId(res.run.run_id);
        if (res.run.charts.length > 0) {
          setActiveCharts(res.run.charts);
          setActiveChartIdx(0);
        }
      }
      if (activeThread) {
        await hydrateThread(activeThread.analysis_id, res.run?.run_id ?? activeRunId, null, true);
      }
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      const msg = e instanceof Error ? e.message : "Failed to branch from cell.";
      // Surface explicit scoped-override confirmation when parent locks cover one or both heatmap axes
      if (msg.toLowerCase().includes("lock")) {
        const lockedAxes = (activeRun?.locked_factors ?? []).filter(
          (f) => f === cell.x_factor || f === cell.y_factor
        );
        setPendingLockBranch({
          cell,
          ctx,
          lockedAxes: lockedAxes.length > 0 ? lockedAxes : [cell.x_factor, cell.y_factor],
          reason: msg
        });
      } else {
        setError(msg);
      }
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleComparisonViewChange(change: ComparisonViewChange) {
    const br = activeChart?.comparison_bridge;
    const baseId = change.baselineRunId ?? br?.baseline_run_id ?? activeComparison?.baseline_run_id;
    const targId = change.targetRunId ?? br?.target_run_id ?? activeComparison?.target_run_id;
    const orderedIds =
      activeComparison?.ordered_run_ids && activeComparison.ordered_run_ids.length >= 2
        ? activeComparison.ordered_run_ids
        : br?.ordered_run_ids && br.ordered_run_ids.length >= 2
          ? br.ordered_run_ids
          : undefined;
    if (!baseId || !targId || busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    setActiveSelection(null);
    const nextGroup = change.groupBy ?? (br?.active_group_by === "factor" ? "factor" : "holding");
    const nextMethod =
      change.factorMethod ??
      (br?.active_factor_method === "shapley" ? "shapley" : "direct");
    const nextExpand = change.expandOther ?? Boolean(br?.other_expanded);
    const nextCcy = change.currency ?? activeChart?.reporting_currency ?? pinnedCurrency;
    const nextMode =
      change.comparisonMode ??
      ((activeComparison?.comparison_mode ?? br?.comparison_mode) as
        | "pairwise"
        | "multi_case"
        | "matrix"
        | "matrix_2x2"
        | undefined) ??
      null;
    const nextMetric =
      change.sortMetric ??
      (activeComparison?.persisted_view?.sort_metric as
        | "smallest_loss"
        | "largest_loss"
        | "signed_pnl"
        | undefined) ??
      null;
    const nextRefRunId =
      change.referenceRunId ??
      activeComparison?.reference_run_id ??
      br?.reference_run_id ??
      activeComparison?.persisted_view?.reference_run_id ??
      null;
    const nextRules =
      change.thresholdRules !== undefined
        ? change.thresholdRules
        : activeComparison?.threshold_evaluation?.rules ??
          br?.threshold_evaluation?.rules ??
          activeComparison?.persisted_view?.threshold_rules ??
          undefined;
    const inheritedSizing =
      change.sizingRequest ??
      (change.currency && activeComparison?.position_sizing?.active_request
        ? activeComparison.position_sizing.active_request
        : null);
    try {
      const cmp = await compareAnalysesApi(
        {
          run_ids: orderedIds,
          baseline_run_id: baseId,
          target_run_id: targId,
          reference_run_id: nextRefRunId,
          comparison_id: change.swap ? null : br?.comparison_id ?? activeComparison?.comparison_id ?? null,
          analysis_id: activeThread?.analysis_id ?? activeComparison?.analysis_id ?? null,
          reporting_currency: nextCcy,
          group_by: nextGroup,
          factor_method: nextMethod,
          expand_other: nextExpand,
          swap: Boolean(change.swap),
          comparison_mode: nextMode,
          sort_metric: nextMetric,
          threshold_rules:
            change.thresholdMutation || (activeComparison?.comparison_id && change.thresholdRules === undefined)
              ? undefined
              : nextRules,
          threshold_mutation: change.thresholdMutation ?? null,
          sizing_request: inheritedSizing
            ? { ...inheritedSizing, client_tab_id: tabIdRef.current }
            : null,
          expected_settings_version: change.expectedSettingsVersion ?? null,
          client_tab_id: tabIdRef.current,
          is_preview: Boolean(change.isPreview ?? change.thresholdMutation?.is_preview),
          persist: change.persist ?? false,
          language: lang
        },
        signal
      );
      if (reqSeqRef.current !== seq) return;
      applyComparisonResponse(cmp, nextGroup === "factor", true);
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Failed to update comparison view.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleRunMissingCase(offer: MissingCaseOffer) {
    if (busy) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    const reqId = `cell_${offer.parent_run_id}_${offer.portfolio_source_run_id}`;
    try {
      const res = await rerunAnalysisApi(
        {
          run_id: offer.parent_run_id,
          mode: "complete_matrix_cell",
          portfolio_source_run_id: offer.portfolio_source_run_id,
          reporting_currency: pinnedCurrency,
          request_id: reqId,
          language: lang
        },
        signal
      );
      if (reqSeqRef.current !== seq) return;
      const newRun = res.run;
      const aid = newRun?.analysis_id ?? activeThread?.analysis_id ?? activeComparison?.analysis_id;
      if (aid) {
        const updated = await getAnalysisThread(aid, signal);
        if (reqSeqRef.current !== seq) return;
        setActiveThread(updated.thread);
        setThreadRuns(updated.runs);
      }
      if (newRun) {
        const prevIds =
          (activeComparison?.ordered_run_ids && activeComparison.ordered_run_ids.length >= 2
            ? activeComparison.ordered_run_ids
            : null) ??
          (activeChart?.comparison_bridge?.ordered_run_ids &&
          activeChart.comparison_bridge.ordered_run_ids.length >= 2
            ? activeChart.comparison_bridge.ordered_run_ids
            : null) ??
          (activeChart?.compared_run_ids && activeChart.compared_run_ids.length >= 2
            ? activeChart.compared_run_ids
            : null) ?? [offer.parent_run_id, offer.portfolio_source_run_id];
        const nextIds = prevIds.includes(newRun.run_id) ? prevIds : [...prevIds, newRun.run_id];
        const cmp = await compareAnalysesApi(
          {
            run_ids: nextIds,
            comparison_id: activeComparison?.comparison_id ?? null,
            analysis_id: aid ?? null,
            reporting_currency: pinnedCurrency,
            comparison_mode: "matrix",
            reference_run_id: activeComparison?.reference_run_id ?? null,
            threshold_rules: activeComparison?.threshold_evaluation?.rules ?? undefined,
            persist: true,
            language: lang
          },
          signal
        );
        if (reqSeqRef.current !== seq) return;
        applyComparisonResponse(cmp, false, true);
      }
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Failed to compute missing comparison case.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  async function handleTestSizeAcrossMarkets(offer: MultiMarketTestOffer) {
    if (busy || !offer.child_market_plans.length || offer.confirmable === false) return;
    const { seq, signal } = beginRequest();
    setBusy(true);
    setError(null);
    const parentIds = offer.child_market_plans.map((p) => p.parent_run_id);
    const dirWord = offer.direction === "add" ? "Add" : "Trim";
    const reqId = offer.preview_id
      ? `size_${offer.preview_id}`
      : `size_${offer.ticker}_${offer.size_unit}_${offer.size_value}_${parentIds.join("_")}`;
    try {
      const res = await rerunAnalysisApi(
        {
          run_id: parentIds[0],
          mode: "test_size_across_markets",
          comparison_id: offer.preserves_comparison_id ?? activeComparison?.comparison_id ?? null,
          preview_id: offer.preview_id ?? null,
          preview_digest: offer.preview_digest ?? null,
          expected_settings_version: offer.settings_version ?? null,
          parent_run_ids: parentIds,
          proposed_weights: offer.proposed_weights,
          size_label: `${dirWord} ${offer.ticker} ${offer.size_display}`,
          reporting_currency: pinnedCurrency,
          request_id: reqId,
          language: lang
        },
        signal
      );
      if (reqSeqRef.current !== seq) return;
      const aid = activeThread?.analysis_id ?? activeComparison?.analysis_id;
      if (aid) {
        const updated = await getAnalysisThread(aid, signal);
        if (reqSeqRef.current !== seq) return;
        setActiveThread(updated.thread);
        setThreadRuns(updated.runs);
      }
      if (res.new_comparison) {
        applyComparisonResponse(res.new_comparison, false, true);
      }
      if (res.verification_status || (res.predicted_vs_actual && res.predicted_vs_actual.length > 0)) {
        setLastVerificationReport({
          verification_status: res.verification_status ?? "unverified_legacy",
          verification_summary: res.verification_summary ?? res.summary_markdown ?? null,
          predicted_vs_actual: res.predicted_vs_actual ?? [],
          partial_failures: res.partial_failures ?? [],
          original_comparison_id: res.original_comparison_id ?? null,
          currency: res.new_comparison?.reporting_currency ?? pinnedCurrency
        });
      }
      const mismatches = (res.predicted_vs_actual ?? []).filter((r) => !r.within_tolerance && r.note);
      if (mismatches.length > 0) {
        setError(mismatches.map((m) => `${m.market_label}: ${m.note}`).join(" · "));
      }
    } catch (e) {
      if (signal.aborted || reqSeqRef.current !== seq) return;
      setError(e instanceof Error ? e.message : "Failed to test candidate size across markets.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }

  function handleExplainSelection(sel: ChartSelectionEvent) {
    // Strictly read-only explain using typed SelectionContext — zero mutations!
    const br = activeChart?.comparison_bridge;
    let text: string;
    if (sel.kind === "comparison_delta_bar" && sel.contrarian && br) {
      const bookImproved = br.delta_pnl_pct > 0;
      text =
        lang === "ja"
          ? bookImproved
            ? `ポートフォリオ全体が改善したのに ${sel.label} が悪化した理由を説明して。前提は変えないで。`
            : `ポートフォリオ全体が悪化したのに ${sel.label} が改善した理由を説明して。前提は変えないで。`
          : bookImproved
            ? `Why did ${sel.label} get worse while the whole book improved? Don't change my assumptions.`
            : `Why did ${sel.label} improve while the whole book worsened? Don't change my assumptions.`;
    } else if (sel.cell) {
      text =
        lang === "ja"
          ? `このセル (${sel.cell.row_idx}, ${sel.cell.col_idx}) の損失が大きい理由を、銘柄別に説明して。`
          : "Explain this selected heatmap cell";
    } else {
      text =
        lang === "ja"
          ? `${sel.label} の寄与と計算根拠を説明して。前提は変えないで。`
          : `Explain ${sel.label} and show the calculation. Don't change my assumptions.`;
    }
    void submitPrompt(text, {
      selectedId: sel.id,
      selectedCell: sel.cell ? [sel.cell.row_idx, sel.cell.col_idx] : undefined,
      selectionContext: sel.selectionContext
    });
  }

  function handleCopyLink() {
    if (!activeThread || !activeRunId) return;
    const base = activeComparison?.deep_link_path
      ? `${window.location.origin}${activeComparison.deep_link_path}`
      : `${window.location.origin}/?analysis=${encodeURIComponent(activeThread.analysis_id)}&run=${encodeURIComponent(activeRunId)}${activeChart ? `&chart=${encodeURIComponent(activeChart.chart_id)}` : ""}`;
    void navigator.clipboard?.writeText(base).then(() => {
      setCopiedLink(true);
      setTimeout(() => setCopiedLink(false), 1800);
    });
  }

  function startResize(e: React.MouseEvent) {
    if (!isDesktop) return;
    e.preventDefault();
    const startX = e.clientX;
    const startW = dockWidth;
    const onMove = (ev: MouseEvent) => {
      const next = Math.max(360, Math.min(760, startW + (startX - ev.clientX)));
      setDockWidth(next);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  }

  const parentRun = activeRun?.parent_run_id
    ? threadRuns.find((r) => r.run_id === activeRun.parent_run_id) ?? null
    : null;

  const quickChips =
    lang === "ja"
      ? [
          `AI投資減速ストレスを${pinnedCurrency}建てで実行し、銘柄別ウォーターフォールとリスク寄与比較を表示して`,
          "USD/JPYを-10%から+10%、SPYを-20%から0%まで5%刻みでヒートマップ",
          "元のケースに戻して、保有株数もショックも変えずに円建てで表示して。為替レートの出所と計算式も見せて。",
          "10%回転率でボラティリティ最小化が実行不可な理由と最小緩和を教えて"
        ]
      : [
          `Run the curated AI capex unwind in ${pinnedCurrency}. Show the loss waterfall and risk versus capital.`,
          "Keep all other shocks fixed. Set USD/JPY 8% below starting spot and raise the US 10-year yield shock by another 50 bp.",
          "Show SPY from -20% to 0% against USD/JPY from -10% to +10%, every 5 percentage points.",
          "Minimize volatility at 10% turnover. Why is it infeasible? Show the smallest relaxation."
        ];

  const body = (
    <div className="ask-dock-layout">
      <div className="ask-dock-scroll">
        {/* Desktop header (mobile uses OverlayShell sticky drawer-header with reachable Close button) */}
        {isDesktop ? (
          <div className="ask-dock-header">
            <strong className="ask-dock-title">
              <Sparkles size={14} aria-hidden="true" />
              {lang === "ja" ? "Ask Nami" : "Ask Nami"}
            </strong>
            <div className="wm-inline-row" style={{ gap: 5 }}>
              {onReturnToSource && sourceAreaLabel ? (
                <button type="button" className="ghost-button" onClick={onReturnToSource}>
                  <ArrowLeft size={13} aria-hidden="true" /> {sourceAreaLabel}
                </button>
              ) : null}
              {activeThread ? (
                <button type="button" className="ghost-button" onClick={handleCopyLink} title={lang === "ja" ? "認証済みリンクをコピー" : "Copy authenticated deep link"}>
                  <Copy size={13} aria-hidden="true" /> {copiedLink ? (lang === "ja" ? "コピー済" : "Copied") : "Link"}
                </button>
              ) : null}
              <button type="button" className="ghost-button" onClick={onClose} aria-label={lang === "ja" ? "Ask Nami を閉じる" : "Close Ask Nami"}>
                <X size={15} aria-hidden="true" />
              </button>
            </div>
          </div>
        ) : activeThread ? (
          <div className="wm-inline-row" style={{ justifyContent: "flex-end", marginBottom: 6 }}>
            <button type="button" className="ghost-button" onClick={handleCopyLink}>
              <Copy size={13} aria-hidden="true" /> {copiedLink ? (lang === "ja" ? "コピー済" : "Copied") : lang === "ja" ? "リンクコピー" : "Copy Link"}
            </button>
          </div>
        ) : null}

        {/* Compact pinned investigation metadata bar */}
        <div className="wm-inline-row" style={{ gap: 5, flexWrap: "wrap", marginBottom: 8, fontSize: "0.73rem" }}>
          <span className="meta-pill">
            <strong>{pinnedScopeLabel}</strong>
          </span>
          <span className="meta-pill">{pinnedCurrency}</span>
          {pinnedPricingDate ? <span className="meta-pill">Px {pinnedPricingDate}</span> : null}
          {pinnedFactorDate ? <span className="meta-pill">Factor {pinnedFactorDate}</span> : null}
          {pinnedHorizon ? <span className="meta-pill">{pinnedHorizon}</span> : null}
          {activeRun ? <span className="meta-pill">{activeRun.branch_label}</span> : null}
          {!pinnedDataComplete ? (
            <span className="meta-pill down">{lang === "ja" ? "未解決/一部除外あり" : "Incomplete coverage"}</span>
          ) : null}
        </div>

        {/* Explicit notice if main workspace differs from pinned investigation — never silently swap! */}
        {workspaceDiffersFromPinned ? (
          <div className="wm-alert" role="status" style={{ marginBottom: 8, fontSize: "0.76rem", display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8 }}>
            <span>
              {lang === "ja"
                ? `固定中の分析: ${pinnedScopeLabel}（現在の画面: ${activeScopeLabel}）`
                : `Pinned investigation: ${pinnedScopeLabel} · Main workspace: ${activeScopeLabel}`}
            </span>
            <button
              type="button"
              className="ghost-button"
              style={{ fontSize: "0.72rem", padding: "3px 8px", flexShrink: 0 }}
              onClick={startFreshWorkspaceThread}
            >
              {lang === "ja" ? `${activeScopeLabel}で新規開始` : `Switch to ${activeScopeLabel}`}
            </button>
          </div>
        ) : null}

        {/* Existing thread picker */}
        {threads.length > 0 ? (
          <div className="wm-inline-row" style={{ gap: 6, marginBottom: 8, alignItems: "center" }}>
            <History size={13} aria-hidden="true" />
            <select
              aria-label={lang === "ja" ? "保存済み分析スレッド" : "Saved analysis thread"}
              value={activeThread?.analysis_id ?? ""}
              onChange={(e) => {
                if (e.target.value) void hydrateThread(e.target.value, null, null, true);
                else startFreshWorkspaceThread();
              }}
              style={{ flex: 1, minWidth: 160 }}
            >
              <option value="">{lang === "ja" ? "+ 新しい分析スレッド" : "+ Start fresh investigation"}</option>
              {threads.slice(0, 20).map((t) => (
                <option key={t.analysis_id} value={t.analysis_id}>
                  {t.title} ({t.run_ids.length} runs)
                </option>
              ))}
            </select>
          </div>
        ) : null}

        {/* Version / branch breadcrumb + obvious route back to previous result */}
        {threadRuns.length > 0 ? (
          <div className="wm-inline-row" style={{ gap: 5, flexWrap: "wrap", marginBottom: 8, alignItems: "center" }}>
            <GitBranch size={13} aria-hidden="true" />
            {parentRun ? (
              <button
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.73rem", padding: "3px 7px" }}
                onClick={() => {
                  setActiveComparison(null);
                  setActiveRunId(parentRun.run_id);
                  setActiveCharts(parentRun.charts);
                  setActiveChartIdx(0);
                  setActiveSelection(null);
                  setActiveReview(parentRun.reviews[parentRun.reviews.length - 1] ?? null);
                  syncUrlParams(activeThread?.analysis_id ?? null, parentRun.run_id, parentRun.charts[0]?.chart_id ?? null, true, null);
                }}
              >
                <ArrowLeft size={12} aria-hidden="true" /> {lang === "ja" ? "前の結果へ" : "Previous"}
              </button>
            ) : null}
            {threadRuns
              .slice()
              .reverse()
              .map((r) => (
                <button
                  key={r.run_id}
                  type="button"
                  className={`wm-tab${r.run_id === activeRunId ? " is-active" : ""}`}
                  onClick={() => {
                    setActiveComparison(null);
                    setActiveRunId(r.run_id);
                    setActiveCharts(r.charts);
                    setActiveChartIdx(0);
                    setActiveSelection(null);
                    setActiveReview(r.reviews[r.reviews.length - 1] ?? null);
                    syncUrlParams(activeThread?.analysis_id ?? null, r.run_id, r.charts[0]?.chart_id ?? null, true, null);
                  }}
                >
                  {r.branch_label}
                </button>
              ))}
            <button
              type="button"
              className="ghost-button"
              style={{ fontSize: "0.73rem", padding: "3px 7px" }}
              disabled={busy || !activeRunId}
              onClick={() => void submitPrompt("undo the last edit")}
            >
              <Undo2 size={12} aria-hidden="true" /> {lang === "ja" ? "戻す" : "Undo"}
            </button>
            <button
              type="button"
              className="ghost-button"
              style={{ fontSize: "0.73rem", padding: "3px 7px" }}
              disabled={busy || !activeRunId}
              onClick={() => void handleExactReplay()}
            >
              <RefreshCw size={12} aria-hidden="true" /> {lang === "ja" ? "再現 ($0)" : "Replay ($0)"}
            </button>
          </div>
        ) : null}

        {error ? (
          <div className="wm-alert wm-alert-danger" role="alert" style={{ marginBottom: 8, fontSize: "0.8rem" }}>
            {error}
          </div>
        ) : null}

        {/* Explicit scoped-override confirmation for locked heatmap axes */}
        {pendingLockBranch ? (
          <div className="wm-alert" role="alert" style={{ marginBottom: 8, fontSize: "0.78rem" }}>
            <p style={{ margin: "0 0 6px" }}>
              <strong>{lang === "ja" ? "ロック軸の上書き確認" : "Locked axis confirmation"}:</strong>{" "}
              {pendingLockBranch.reason}
            </p>
            <div className="wm-inline-row" style={{ gap: 6 }}>
              <button
                type="button"
                className="primary-button"
                style={{ fontSize: "0.74rem", padding: "4px 10px" }}
                disabled={busy}
                onClick={() =>
                  void handleBranchFromCell(
                    pendingLockBranch.cell,
                    pendingLockBranch.ctx,
                    pendingLockBranch.lockedAxes
                  )
                }
              >
                <Unlock size={12} aria-hidden="true" />{" "}
                {lang === "ja"
                  ? `${pendingLockBranch.lockedAxes.join(", ")} をこの分岐のみ解除して実行`
                  : `Unlock ${pendingLockBranch.lockedAxes.join(", ")} for this branch`}
              </button>
              <button type="button" className="ghost-button" onClick={() => setPendingLockBranch(null)}>
                {lang === "ja" ? "キャンセル" : "Cancel"}
              </button>
            </div>
          </div>
        ) : null}

        {/* Multi-view chart tabs when a single calculation delivered 2+ charts (e.g. Waterfall + Risk vs Cap) */}
        {activeCharts.length > 1 ? (
          <div className="wm-tabs" role="tablist" aria-label={lang === "ja" ? "同時生成チャート" : "Analysis charts"} style={{ marginBottom: 6 }}>
            {activeCharts.map((ch, idx) => (
              <button
                key={ch.chart_id || `${ch.chart_type}_${idx}`}
                type="button"
                role="tab"
                aria-selected={idx === activeChartIdx}
                className={`wm-tab${idx === activeChartIdx ? " is-active" : ""}`}
                onClick={() => {
                  setActiveChartIdx(idx);
                  setActiveSelection(null);
                  syncUrlParams(
                    activeThread?.analysis_id ?? null,
                    activeRunId,
                    ch.chart_id,
                    false,
                    activeComparison
                  );
                }}
              >
                {ch.title.length > 26 ? `${ch.title.slice(0, 26)}…` : ch.title}
              </button>
            ))}
          </div>
        ) : null}

        {/* CHART FIRST — primary visual investigation surface */}
        {activeChart ? (
          <AnalysisChartCard
            spec={activeChart}
            analysisId={activeThread?.analysis_id ?? null}
            comparison={activeComparison}
            verificationReport={lastVerificationReport}
            busy={busy}
            compact={!isDesktop || dockWidth < 430}
            selectedMarkId={activeSelection?.id ?? null}
            onSelectMark={(sel) => setActiveSelection(sel)}
            onExplainSelection={handleExplainSelection}
            onBranchFromCell={(cell, ctx) => void handleBranchFromCell(cell, ctx)}
            onCompareSelection={() => void submitPrompt("Why did my result change versus the original? Don't change my assumptions.")}
            onReviewSelection={() => void handleEstimateReview()}
            onChangeComparisonView={(ch) => void handleComparisonViewChange(ch)}
            onRunMissingCase={(offer) => void handleRunMissingCase(offer)}
            onTestSizeAcrossMarkets={(offer) => void handleTestSizeAcrossMarkets(offer)}
          />
        ) : null}

        {/* Chart switcher + 3 distinct review controls */}
        {activeRunId ? (
          <div className="wm-inline-row" style={{ gap: 5, flexWrap: "wrap", marginTop: 8, marginBottom: 8 }}>
            {threadRuns.length >= 2 ? (
              <button
                type="button"
                className="wm-tab"
                disabled={busy}
                onClick={() =>
                  void submitPrompt(
                    lang === "ja"
                      ? "元のケースと比べて、結果が変わった理由を寄与度の変化が大きい順に説明して。前提は変えないで。"
                      : "Why did my result change versus the original? Don't change my assumptions."
                  )
                }
              >
                {lang === "ja" ? "変化の理由 ($0)" : "Explain change ($0)"}
              </button>
            ) : null}
            <button type="button" className="wm-tab" disabled={busy} onClick={() => void handleSwitchChart("pnl_waterfall")}>
              {lang === "ja" ? "ウォーターフォール" : "Waterfall"}
            </button>
            <button type="button" className="wm-tab" disabled={busy} onClick={() => void handleSwitchChart("risk_vs_capital_scatter")}>
              {lang === "ja" ? "リスク vs 構成比" : "Risk vs Cap"}
            </button>
            <button type="button" className="wm-tab" disabled={busy} onClick={() => void handleLocalDiagnosticsOnly()}>
              <ShieldAlert size={12} aria-hidden="true" />{" "}
              {lang === "ja" ? "ローカル確認 ($0)" : "Check locally ($0)"}
            </button>
            <button type="button" className="wm-tab" disabled={busy} onClick={() => void handleEstimateReview()}>
              <Sparkles size={12} aria-hidden="true" />{" "}
              {lang === "ja" ? "Geminiに確認 (見積表示)" : "Ask Gemini (Quote)"}
            </button>
          </div>
        ) : null}

        {/* Free local deterministic diagnostics */}
        {localDiags && !pendingQuote ? (
          <div className="result-card" style={{ marginBottom: 8, fontSize: "0.78rem" }}>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 4 }}>
              <strong>{lang === "ja" ? "ローカル決定論チェック ($0)" : "Deterministic Local Checks ($0)"}</strong>
              <button type="button" className="ghost-button" style={{ padding: "2px 6px" }} onClick={() => setLocalDiags(null)}>
                <X size={12} aria-hidden="true" />
              </button>
            </div>
            {localDiags.length > 0 ? (
              <ul style={{ margin: "4px 0 0", paddingLeft: 18 }}>
                {localDiags.map((d) => (
                  <li key={d.code}>
                    <strong>[{d.severity}] {d.title}:</strong> {d.detail}
                  </li>
                ))}
              </ul>
            ) : (
              <p className="muted" style={{ margin: 0 }}>
                {lang === "ja" ? "単位・符号・重複ショックの異常は検出されませんでした。" : "No unit, sign, or overlap anomalies flagged locally."}
              </p>
            )}
          </div>
        ) : null}

        {/* Preflight $0 quote & explicit confirmation for Ask Gemini vs Check & Rerun */}
        {pendingQuote ? (
          <div className="result-card" style={{ marginBottom: 8 }}>
            <h4 style={{ margin: "0 0 4px" }}>
              {lang === "ja" ? "Gemini 事前見積 ($0) — 実行前に確認" : "Gemini Preflight Quote ($0) — Confirm Before Spend"}
            </h4>
            {localDiags && localDiags.length > 0 ? (
              <ul style={{ margin: "4px 0 8px", paddingLeft: 18, fontSize: "0.76rem" }}>
                {localDiags.map((d) => (
                  <li key={d.code}>
                    <strong>[{d.severity}] {d.title}:</strong> {d.detail}
                  </li>
                ))}
              </ul>
            ) : null}
            <p style={{ fontSize: "0.78rem", margin: "4px 0" }}>
              {lang === "ja" ? "見積" : "Est."}{" "}
              <strong>${pendingQuote.estimated_cost_usd.toFixed(4)}</strong> (max{" "}
              <strong>${pendingQuote.max_cost_usd.toFixed(4)}</strong>) ·{" "}
              {lang === "ja" ? "日次残高" : "Daily remaining"}{" "}
              <strong>${pendingQuote.daily_remaining_usd.toFixed(2)}</strong> / ${pendingQuote.daily_cap_usd.toFixed(2)} ·{" "}
              Search: <strong>{pendingQuote.search_enabled ? "ON" : "OFF"}</strong> ·{" "}
              <span className="muted">
                {lang === "ja" ? "保有株数・口座名・個人情報は送信されません" : "Zero holdings, account names, or PII sent"}
              </span>
            </p>
            {pendingQuote.can_proceed ? (
              <div className="wm-inline-row" style={{ gap: 6, marginTop: 6, flexWrap: "wrap" }}>
                <button
                  type="button"
                  className="primary-button"
                  disabled={busy}
                  onClick={() => void handleRunGeminiReview(false)}
                >
                  <Sparkles size={13} aria-hidden="true" />{" "}
                  {lang === "ja" ? "Ask Gemini (レビューのみ)" : "Ask Gemini (Review Only)"}
                </button>
                <button
                  type="button"
                  className="ghost-button"
                  disabled={busy}
                  onClick={() => void handleRunGeminiReview(true)}
                >
                  <Play size={13} aria-hidden="true" />{" "}
                  {lang === "ja" ? "Check & Rerun (1回検証+分岐)" : "Check & Rerun (1 bounded step)"}
                </button>
                <button type="button" className="ghost-button" onClick={() => setPendingQuote(null)}>
                  {lang === "ja" ? "キャンセル" : "Cancel"}
                </button>
              </div>
            ) : (
              <p className="down" style={{ fontSize: "0.78rem" }}>
                {pendingQuote.block_reason}
              </p>
            )}
          </div>
        ) : null}

        {/* Gemini Review structured output with explicit patch diff preview before applying */}
        {activeReview ? (
          <div className="result-card" style={{ marginBottom: 8, fontSize: "0.79rem" }}>
            <strong>
              <CheckCircle2 size={13} style={{ verticalAlign: "-2px", marginRight: 4 }} aria-hidden="true" />
              Gemini Review · as-of {activeReview.as_of_date} · ${activeReview.actual_cost_usd.toFixed(4)}
              {activeReview.deduplicated ? " (dedup)" : ""}
            </strong>
            {activeReview.issues.length > 0 ? (
              <ul style={{ margin: "6px 0", paddingLeft: 18 }}>
                {activeReview.issues.map((i, idx) => (
                  <li key={idx}>
                    <strong>[{i.severity}] {i.title}:</strong> {i.detail}
                  </li>
                ))}
              </ul>
            ) : null}
            {activeReview.suggested_patch ? (
              <div style={{ marginTop: 6 }}>
                <p style={{ margin: "2px 0 4px" }}>
                  <strong>{activeReview.suggested_patch.label}:</strong> {activeReview.suggested_patch.summary}
                </p>
                {Object.keys(activeReview.suggested_patch.factor_overrides).length > 0 ? (
                  <p className="muted" style={{ margin: "0 0 6px", fontSize: "0.74rem" }}>
                    {lang === "ja" ? "提案変更差分: " : "Proposed patch: "}
                    {Object.entries(activeReview.suggested_patch.factor_overrides)
                      .map(([k, v]) => `${k}=${v.toFixed(4)}`)
                      .join(", ")}
                    {activeReview.suggested_patch.preserved_locks.length > 0
                      ? ` · Locks preserved: ${activeReview.suggested_patch.preserved_locks.join(", ")}`
                      : ""}
                  </p>
                ) : null}
                <button
                  type="button"
                  className="primary-button"
                  disabled={busy}
                  onClick={() =>
                    void submitPrompt(
                      "Run Gemini's alternative as a third case. Show the original, my edit and the reviewed version side by side."
                    )
                  }
                >
                  <Play size={13} aria-hidden="true" />{" "}
                  {lang === "ja" ? "この代替案を適用して比較 ($0)" : "Apply alternative & compare ($0)"}
                </button>
              </div>
            ) : activeReview.no_alternative_reason ? (
              <p className="muted" style={{ margin: "4px 0 0" }}>
                {activeReview.no_alternative_reason}
              </p>
            ) : null}
          </div>
        ) : null}

        {/* Clarification choices */}
        {lastResponse?.clarification ? (
          <div className="result-card" style={{ marginBottom: 8 }}>
            <p style={{ margin: "0 0 6px", fontWeight: 600, fontSize: "0.82rem" }}>{lastResponse.clarification.question}</p>
            <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap" }}>
              {lastResponse.clarification.options.map((opt) => (
                <button
                  key={opt.id}
                  type="button"
                  className="ghost-button"
                  disabled={busy}
                  onClick={() => void submitPrompt(opt.follow_up_prompt)}
                  title={opt.description}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>
        ) : null}

        {/* Before/After assumption diff */}
        {lastResponse && lastResponse.assumption_diff.length > 0 ? (
          <div className="result-card" style={{ marginBottom: 8, fontSize: "0.78rem" }}>
            <strong>{lang === "ja" ? "前提変更差分 (Before → After)" : "Assumption Diff (Before → After)"}</strong>
            <ul style={{ margin: "4px 0 0", paddingLeft: 18 }}>
              {lastResponse.assumption_diff.map((d) => (
                <li key={d.key}>
                  <code>{d.key}</code> ({d.label}): {d.before_display} → <strong>{d.after_display}</strong>
                  {d.locked ? " [locked]" : ""}
                </li>
              ))}
            </ul>
          </div>
        ) : null}

        {/* Traceable answer & drill-down facts (tucked when structured sizing/comparison card already renders above) */}
        {lastResponse ? (
          <div className="result-card" style={{ marginBottom: 8 }}>
            {activeComparison?.position_sizing || activeComparison?.matrix ? (
              <details className="ask-raw-md-details" data-testid="ask-raw-md-details">
                <summary className="muted" style={{ cursor: "pointer", fontSize: "0.76rem" }}>
                  {lang === "ja"
                    ? "詳細なテキスト解説を表示"
                    : "Show full text explanation"}
                </summary>
                <pre
                  style={{
                    whiteSpace: "pre-wrap",
                    fontFamily: "inherit",
                    margin: "8px 0 0",
                    fontSize: "0.79rem",
                    lineHeight: 1.5
                  }}
                >
                  {lastResponse.answer_markdown}
                </pre>
              </details>
            ) : (
              <pre
                style={{
                  whiteSpace: "pre-wrap",
                  fontFamily: "inherit",
                  margin: 0,
                  fontSize: "0.81rem",
                  lineHeight: 1.5
                }}
              >
                {lastResponse.answer_markdown}
              </pre>
            )}
            {lastResponse.facts.length > 0 ? (
              <details style={{ marginTop: 8, fontSize: "0.75rem" }}>
                <summary className="muted" style={{ cursor: "pointer" }}>
                  {lang === "ja"
                    ? `計算根拠・ソース行 (${lastResponse.facts.length}件)`
                    : `Traceable formulas & source rows (${lastResponse.facts.length})`}
                </summary>
                {lastResponse.facts.map((f, idx) => (
                  <div key={idx} style={{ marginTop: 6 }}>
                    <strong>{f.label}:</strong> {f.value_display} · <code>{f.formula}</code>
                    {f.denominator ? ` · Denom: ${f.denominator}` : ""} · {f.sign_convention}
                    {f.rows && f.rows.length > 0 ? (
                      <ul style={{ margin: "3px 0 0", paddingLeft: 16 }}>
                        {f.rows.slice(0, 6).map((row, ridx) => (
                          <li key={ridx}>
                            {row.item}: <strong>{row.display}</strong> ({row.detail})
                          </li>
                        ))}
                      </ul>
                    ) : null}
                  </div>
                ))}
              </details>
            ) : null}
          </div>
        ) : null}

        {/* Contextual starter chips when no active run yet */}
        {!activeRunId ? (
          <div className="wm-inline-row" style={{ gap: 5, flexWrap: "wrap", marginBottom: 8 }}>
            {quickChips.map((chip, idx) => (
              <button
                key={idx}
                type="button"
                className="ghost-button"
                style={{ fontSize: "0.73rem", padding: "4px 8px", textAlign: "left" }}
                disabled={busy}
                onClick={() => void submitPrompt(chip)}
              >
                {chip.length > 52 ? `${chip.slice(0, 52)}…` : chip}
              </button>
            ))}
          </div>
        ) : null}
      </div>

      {/* Sticky composer stays visible at bottom (including with mobile keyboard open) */}
      <div className="ask-composer">
        {activeSelection ? (
          <div className="wm-inline-row" style={{ justifyContent: "space-between", fontSize: "0.72rem", marginBottom: 4 }}>
            <span className="muted" style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
              {lang === "ja" ? "選択中: " : "Context: "}
              <strong>{activeSelection.label}</strong>
            </span>
            <button
              type="button"
              className="ghost-button"
              style={{ padding: "1px 5px", fontSize: "0.7rem" }}
              onClick={() => setActiveSelection(null)}
            >
              {lang === "ja" ? "解除" : "Clear"}
            </button>
          </div>
        ) : null}
        <form
          className="ask-composer-box"
          onSubmit={(e) => {
            e.preventDefault();
            void submitPrompt(prompt);
          }}
        >
          <textarea
            className="ask-composer-input"
            rows={prompt.length > 48 ? 2 : 1}
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void submitPrompt(prompt);
              }
            }}
            placeholder={
              lang === "ja"
                ? "英語または日本語で質問・仮説変更・チャート切替を入力..."
                : "Ask why it changed, edit shocks, request a heatmap, or switch currency..."
            }
            disabled={busy}
          />
          <button type="submit" className="primary-button ask-composer-send" disabled={busy || !prompt.trim()}>
            <Send size={13} aria-hidden="true" /> {busy ? "…" : lang === "ja" ? "送信" : "Ask"}
          </button>
        </form>
      </div>
    </div>
  );

  if (!isOpen) return null;

  if (isDesktop) {
    return (
      <aside className="ask-dock" aria-label="Ask Nami interactive analysis dock">
        <div
          className="ask-dock-resizer"
          role="separator"
          aria-orientation="vertical"
          aria-label={lang === "ja" ? "Ask Nami パネル幅を変更" : "Resize Ask Nami panel"}
          onMouseDown={startResize}
        />
        {body}
      </aside>
    );
  }

  return (
    <OverlayShell
      isOpen={isOpen}
      onClose={onClose}
      title={lang === "ja" ? "Ask Nami — 対話型分析" : "Ask Nami"}
      ariaLabel={lang === "ja" ? "Ask Nami 対話型分析" : "Ask Nami interactive analysis"}
      className="drawer-panel ask-mobile-drawer"
    >
      {body}
    </OverlayShell>
  );
}

export default AskNamiDock;
