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
import { AnalysisChartCard, type ChartSelectionEvent } from "./AnalysisChartCard";
import {
  askAnalysisApi,
  getAnalysisThread,
  listAnalyses,
  rerunAnalysisApi,
  reviewAnalysisApi,
  visualizeAnalysisApi,
  type AnalysisChartSpec,
  type AnalysisCostQuote,
  type AnalysisReviewRecord,
  type AnalysisRunRecord,
  type AnalysisThreadRecord,
  type AskAnalysisResponse,
  type DeterministicDiagnostic,
  type SelectionContext,
  type SensitivityHeatmapCell
} from "./askApi";

export interface AskNamiDockProps {
  isOpen: boolean;
  isDesktop: boolean;
  onClose: () => void;
  activeScopeLabel: string;
  activeSelector: UnifiedPortfolioSelector | null;
  activeHoldings?: Record<string, number> | null;
  activeNav?: number | null;
  currency: string;
  initialDeepLink?: { analysisId?: string | null; runId?: string | null; chartId?: string | null } | null;
  selectedMarkPrompt?: string | null;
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
  selectedMarkPrompt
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
  const [copiedLink, setCopiedLink] = useState(false);
  const [dockWidth, setDockWidth] = useState(440);

  // Monotonic sequence + AbortController guard so delayed responses never overwrite active selection.
  const reqSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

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
  const pinnedCurrency = activeRun?.reporting_currency ?? lastResponse?.reporting_currency ?? currency;
  const pinnedPricingDate = activeRun?.effective_pricing_date ?? activeChart?.provenance.effective_pricing_date ?? null;
  const pinnedFactorDate = activeRun?.effective_factor_date ?? activeChart?.provenance.effective_factor_date ?? null;
  const pinnedHorizon = activeRun?.horizon_label ?? activeChart?.provenance.horizon ?? null;
  const pinnedDataComplete =
    activeRun?.data_complete ?? lastResponse?.data_complete ?? activeChart?.provenance.data_complete ?? true;
  const workspaceDiffersFromPinned =
    Boolean(activeRun) &&
    pinnedScopeLabel.trim().toLowerCase() !== activeScopeLabel.trim().toLowerCase();

  const syncUrlParams = useCallback(
    (analysisId: string | null, runId: string | null, chartId: string | null, push = false) => {
      if (typeof window === "undefined") return;
      try {
        const url = new URL(window.location.href);
        if (analysisId) url.searchParams.set("analysis", analysisId);
        else url.searchParams.delete("analysis");
        if (runId) url.searchParams.set("run", runId);
        else url.searchParams.delete("run");
        if (chartId) url.searchParams.set("chart", chartId);
        else url.searchParams.delete("chart");
        if (push) window.history.pushState(null, "", url.toString());
        else window.history.replaceState(null, "", url.toString());
      } catch {
        // Ignore history restrictions in sandboxed test frames.
      }
    },
    []
  );

  const hydrateThread = useCallback(
    async (
      analysisId: string,
      preferredRunId?: string | null,
      preferredChartId?: string | null,
      syncHistory = false
    ) => {
      const { seq, signal } = beginRequest();
      setBusy(true);
      setError(null);
      setActiveSelection(null);
      setPendingLockBranch(null);
      try {
        const data = await getAnalysisThread(analysisId, signal);
        if (reqSeqRef.current !== seq) return;
        setActiveThread(data.thread);
        setThreadRuns(data.runs);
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
    [beginRequest, syncUrlParams]
  );

  // Sync browser Back/Forward navigation on ?analysis=&run=&chart=
  useEffect(() => {
    if (!isOpen) return;
    const onPop = () => {
      const params = new URLSearchParams(window.location.search);
      const a = params.get("analysis");
      const r = params.get("run");
      const c = params.get("chart");
      if (a) void hydrateThread(a, r, c, false);
    };
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, [isOpen, hydrateThread]);

  useEffect(() => {
    if (!isOpen) return;
    void listAnalyses()
      .then((res) => setThreads(res.threads))
      .catch(() => {});
  }, [isOpen]);

  useEffect(() => {
    if (isOpen && initialDeepLink?.analysisId) {
      void hydrateThread(
        initialDeepLink.analysisId,
        initialDeepLink.runId,
        initialDeepLink.chartId,
        false
      );
    }
  }, [isOpen, initialDeepLink?.analysisId, initialDeepLink?.runId, initialDeepLink?.chartId, hydrateThread]);

  useEffect(() => {
    if (selectedMarkPrompt) {
      setPrompt(selectedMarkPrompt);
    }
  }, [selectedMarkPrompt]);

  function startFreshWorkspaceThread() {
    abortRef.current?.abort();
    reqSeqRef.current += 1;
    setActiveThread(null);
    setThreadRuns([]);
    setActiveRunId(null);
    setActiveCharts([]);
    setActiveChartIdx(0);
    setLastResponse(null);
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
    // Attach currently selected mark context automatically when prompt asks to explain/inspect without explicit override
    const selCtx =
      opts?.selectionContext !== undefined ? opts.selectionContext : activeSelection?.selectionContext ?? null;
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
          expected_thread_version: activeThread?.version ?? null,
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
      const nextCharts =
        resp.charts && resp.charts.length > 0 ? resp.charts : resp.chart ? [resp.chart] : activeCharts;
      setActiveCharts(nextCharts);
      setActiveChartIdx(0);
      if (resp.review) setActiveReview(resp.review);
      if (resp.cost_quote && !resp.review) setPendingQuote(resp.cost_quote);
      setPrompt("");
      const updated = await getAnalysisThread(resp.analysis_id, signal);
      if (reqSeqRef.current !== seq) return;
      setActiveThread(updated.thread);
      setThreadRuns(updated.runs);
      syncUrlParams(resp.analysis_id, resp.run_id, nextCharts[0]?.chart_id ?? resp.chart_id ?? null, true);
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
      setActiveCharts([spec]);
      setActiveChartIdx(0);
      syncUrlParams(activeThread?.analysis_id ?? null, activeRunId, spec.chart_id, false);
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

  function handleExplainSelection(sel: ChartSelectionEvent) {
    // Strictly read-only explain using typed SelectionContext — zero mutations!
    const text =
      lang === "ja"
        ? sel.cell
          ? `このセル (${sel.cell.row_idx}, ${sel.cell.col_idx}) の損失が大きい理由を、銘柄別に説明して。`
          : `${sel.label} の寄与と計算根拠を説明して。`
        : sel.cell
          ? "Explain this selected heatmap cell"
          : `Explain ${sel.label} and show the calculation.`;
    void submitPrompt(text, {
      selectedId: sel.id,
      selectedCell: sel.cell ? [sel.cell.row_idx, sel.cell.col_idx] : undefined,
      selectionContext: sel.selectionContext
    });
  }

  function handleCopyLink() {
    if (!activeThread || !activeRunId) return;
    const url = `${window.location.origin}/?analysis=${encodeURIComponent(activeThread.analysis_id)}&run=${encodeURIComponent(activeRunId)}${activeChart ? `&chart=${encodeURIComponent(activeChart.chart_id)}` : ""}`;
    void navigator.clipboard?.writeText(url).then(() => {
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
          <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "center", marginBottom: 6 }}>
            <strong style={{ fontSize: "0.95rem" }}>
              <Sparkles size={14} style={{ verticalAlign: "-2px", marginRight: 5 }} aria-hidden="true" />
              {lang === "ja" ? "Ask Nami" : "Ask Nami"}
            </strong>
            <div className="wm-inline-row" style={{ gap: 5 }}>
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
                  setActiveRunId(parentRun.run_id);
                  setActiveCharts(parentRun.charts);
                  setActiveChartIdx(0);
                  setActiveSelection(null);
                  setActiveReview(parentRun.reviews[parentRun.reviews.length - 1] ?? null);
                  syncUrlParams(activeThread?.analysis_id ?? null, parentRun.run_id, parentRun.charts[0]?.chart_id ?? null, true);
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
                    setActiveRunId(r.run_id);
                    setActiveCharts(r.charts);
                    setActiveChartIdx(0);
                    setActiveSelection(null);
                    setActiveReview(r.reviews[r.reviews.length - 1] ?? null);
                    syncUrlParams(activeThread?.analysis_id ?? null, r.run_id, r.charts[0]?.chart_id ?? null, true);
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
                  syncUrlParams(activeThread?.analysis_id ?? null, activeRunId, ch.chart_id, false);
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
            compact={!isDesktop || dockWidth < 430}
            selectedMarkId={activeSelection?.id ?? null}
            onSelectMark={(sel) => setActiveSelection(sel)}
            onExplainSelection={handleExplainSelection}
            onBranchFromCell={(cell, ctx) => void handleBranchFromCell(cell, ctx)}
            onCompareSelection={() => void submitPrompt("compare with original")}
            onReviewSelection={() => void handleLocalDiagnosticsOnly()}
          />
        ) : null}

        {/* Chart switcher + 3 distinct review controls */}
        {activeRunId ? (
          <div className="wm-inline-row" style={{ gap: 5, flexWrap: "wrap", marginTop: 8, marginBottom: 8 }}>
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

        {/* Traceable answer & drill-down facts */}
        {lastResponse ? (
          <div className="result-card" style={{ marginBottom: 8 }}>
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
          onSubmit={(e) => {
            e.preventDefault();
            void submitPrompt(prompt);
          }}
          style={{ display: "flex", gap: 6 }}
        >
          <input
            type="text"
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            placeholder={
              lang === "ja"
                ? "英語または日本語で質問・仮説変更・チャート切替を入力..."
                : "Ask a question, edit shocks, request a heatmap, or switch currency..."
            }
            style={{ flex: 1, minWidth: 0 }}
            disabled={busy}
          />
          <button type="submit" className="primary-button" disabled={busy || !prompt.trim()}>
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
