/** Strictly admin-only, feature-flagged 1-Week Monte Carlo VaR & Predictive Stress Studio.
 *
 * UX & Cost Guarantees:
 * - Lazy-loaded ONLY when `isAdmin && predictiveStressEnabled` (0 bytes for visitors).
 * - Opening this tab, reading history, or changing holdings NEVER triggers paid AI calls.
 * - Defaults to AI regime-matched scenario suggestions with zero hardcoded theme prompts,
 *   and offers zero-AI FHS baseline & deterministic fallback at $0.
 * - Power controls (100k paths, seed, multi-book compare, Before/After edits, weights,
 *   diagnostics, walk-forward ledger) stay 1 click away in collapsible drawers.
 * - Uses Kuroshio/Washi CSS design tokens only.
 */
import { scaleLinear } from "d3-scale";
import {
  AlertTriangle,
  Download,
  Play,
  Plus,
  RefreshCw,
  Repeat,
  ShieldAlert,
  Sparkles,
  Trash2
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "../api";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  PortfolioGroupRecord,
  SavedPortfolioRecord,
  UnifiedPortfolioSelector
} from "../types";
import { filterDisplayTags, fmtMoney, fmtPct, fmtSignedMoney } from "../wealthFormat";
import {
  deletePredictiveScenarioSet,
  estimatePredictiveStressRefresh,
  getPredictiveStressStatus,
  listPredictiveForecasts,
  listPredictiveScenarioSets,
  listPredictiveStressRunsHistory,
  predictiveRunExportUrl,
  recordPredictiveForecastOutcome,
  refreshPredictiveScenarioSet,
  repairPredictiveStressRuns,
  replayPredictiveStress,
  revertPredictiveStressRepair,
  runPredictiveStressBaseline
} from "../predictiveStressApi";
import type {
  BookSimulationResult,
  DamagedPredictiveRunRecord,
  DistributionRiskMetrics,
  ForecastsOverviewResponse,
  HypotheticalPositionEdit,
  PredictiveCostEstimate,
  PredictiveRunRepairReport,
  PredictiveScenarioSetRecord,
  PredictiveStressRunRecord,
  PredictiveStressStatus
} from "../predictiveStressApi";

type DriverSubTab = "positions" | "tags" | "factors" | "currencies";
type FocusMode = "auto" | "custom";

export interface AdminPredictiveStressTabProps {
  selector: UnifiedPortfolioSelector;
  currency: string;
  activeScopeLabel?: string;
  activeMtmNav?: number | null;
  savedPortfolios: SavedPortfolioRecord[];
  groups: PortfolioGroupRecord[];
  onForbidden?: () => void;
}

export function AdminPredictiveStressTab({
  selector,
  currency,
  activeScopeLabel,
  activeMtmNav,
  savedPortfolios,
  groups,
  onForbidden
}: AdminPredictiveStressTabProps) {
  const { lang } = useLanguage();
  const isJa = lang === "ja";

  // Read-only state (loaded with ZERO paid AI calls)
  const [status, setStatus] = useState<PredictiveStressStatus | null>(null);
  const [estimate, setEstimate] = useState<PredictiveCostEstimate | null>(null);
  const [scenarioSets, setScenarioSets] = useState<PredictiveScenarioSetRecord[]>([]);
  const [runs, setRuns] = useState<PredictiveStressRunRecord[]>([]);
  const [damagedRuns, setDamagedRuns] = useState<DamagedPredictiveRunRecord[]>([]);
  const [historyError, setHistoryError] = useState<string | null>(null);
  const [repairReport, setRepairReport] = useState<PredictiveRunRepairReport | null>(null);
  const [forecasts, setForecasts] = useState<ForecastsOverviewResponse | null>(null);
  const [selectedSetId, setSelectedSetId] = useState<string>("");
  const [activeRun, setActiveRun] = useState<PredictiveStressRunRecord | null>(null);
  const [activeBookIdx, setActiveBookIdx] = useState(0);
  const [activeMetricKey, setActiveMetricKey] = useState<string>("baseline");
  const [driverTab, setDriverTab] = useState<DriverSubTab>("positions");
  const [showImportTags, setShowImportTags] = useState(false);

  // Focus mode defaults to Auto (AI suggests current 1W market stress hypotheses)
  const [focusMode, setFocusMode] = useState<FocusMode>("auto");
  const [themePrompt, setThemePrompt] = useState("");

  // Power controls (inside collapsible Options drawer)
  const [tier, setTier] = useState<"preview" | "detailed">("preview");
  const [seedInput, setSeedInput] = useState("42");
  const [allowStaleReplay, setAllowStaleReplay] = useState(false);
  const [customThresholdAmt, setCustomThresholdAmt] = useState("");
  const [selectedExtraBookIds, setSelectedExtraBookIds] = useState<string[]>([]);
  const [useJudgmentalMixture, setUseJudgmentalMixture] = useState(false);
  const [weightInputs, setWeightInputs] = useState<Record<string, string>>({});

  // Non-destructive Before/After hypothetical edits
  const [edits, setEdits] = useState<HypotheticalPositionEdit[]>([]);
  const [editAction, setEditAction] = useState<HypotheticalPositionEdit["action"]>("add_cash");
  const [editTicker, setEditTicker] = useState("CASH");
  const [editAmount, setEditAmount] = useState("10000");
  const [editCurrency, setEditCurrency] = useState(currency || "USD");

  // Walk-forward outcome entry
  const [outcomeInputs, setOutcomeInputs] = useState<Record<string, string>>({});

  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const scopeSig = useMemo(
    () => JSON.stringify({ ...selector, reporting_currency: currency }),
    [selector, currency]
  );
  const runSeqRef = useRef(0);

  const runMatchesCurrentScope = useCallback(
    (run: PredictiveStressRunRecord): boolean => {
      const b0 = run.books[0];
      if (!b0) return false;
      if (b0.reporting_currency && currency && b0.reporting_currency.toUpperCase() !== currency.toUpperCase()) {
        return false;
      }
      if (selector.group_id && b0.book_id === selector.group_id) return true;
      if (selector.portfolio_id && b0.member_portfolio_ids?.includes(selector.portfolio_id) && !b0.is_consolidated) {
        return true;
      }
      if (activeScopeLabel && b0.book_name.toLowerCase() === activeScopeLabel.replace(/\s*\((Dynamic Group|Group)\)$/i, "").toLowerCase()) {
        return true;
      }
      return false;
    },
    [selector, currency, activeScopeLabel]
  );

  // Invalidate any displayed run, edits, and extra-book selections from a different scope immediately!
  useEffect(() => {
    runSeqRef.current += 1;
    setActiveRun((prev) => (prev && runMatchesCurrentScope(prev) ? prev : null));
    setActiveBookIdx(0);
    setEdits([]);
    setSelectedExtraBookIds([]);
    setEditCurrency(currency || "USD");
  }, [scopeSig, currency, runMatchesCurrentScope]);

  const loadReadOnlyState = useCallback(async () => {
    setError(null);
    setHistoryError(null);
    const [stRes, estRes, setsRes, histRes, fcRes] = await Promise.allSettled([
      getPredictiveStressStatus(),
      estimatePredictiveStressRefresh({ horizon_weeks: 1.0 }),
      listPredictiveScenarioSets(25),
      listPredictiveStressRunsHistory(20),
      listPredictiveForecasts(60)
    ]);

    const check403 = (reason: unknown) => {
      if (reason instanceof ApiError && reason.status === 403) onForbidden?.();
    };
    const coreErrors: string[] = [];

    if (stRes.status === "fulfilled") setStatus(stRes.value);
    else {
      check403(stRes.reason);
      coreErrors.push(stRes.reason instanceof Error ? stRes.reason.message : "Status unavailable.");
    }
    if (estRes.status === "fulfilled") setEstimate(estRes.value);
    else check403(estRes.reason);

    if (setsRes.status === "fulfilled") {
      setScenarioSets(setsRes.value);
      setSelectedSetId((prev) =>
        prev && setsRes.value.some((s) => s.id === prev) ? prev : setsRes.value[0]?.id ?? ""
      );
    } else {
      check403(setsRes.reason);
      coreErrors.push(setsRes.reason instanceof Error ? setsRes.reason.message : "Scenario sets unavailable.");
    }

    if (histRes.status === "fulfilled") {
      const { runs: runList, damaged_runs: dmg } = histRes.value;
      setRuns(runList);
      setDamagedRuns(dmg);
      // Only auto-select a saved run if it actually belongs to the CURRENT active scope (never hijack another book!).
      setActiveRun((prev) => {
        if (prev && runMatchesCurrentScope(prev)) return prev;
        const matching = runList.filter(runMatchesCurrentScope);
        return (
          matching.find((r) => (r.books[0]?.conditional_scenarios.length ?? 0) > 0) ??
          matching[0] ??
          null
        );
      });
    } else {
      check403(histRes.reason);
      setHistoryError(
        histRes.reason instanceof Error
          ? histRes.reason.message
          : "Saved simulation history is temporarily unavailable."
      );
    }

    if (fcRes.status === "fulfilled") setForecasts(fcRes.value);
    else check403(fcRes.reason);

    if (coreErrors.length > 0) {
      setError(coreErrors.join(" · "));
    }
  }, [onForbidden, runMatchesCurrentScope]);

  useEffect(() => {
    void loadReadOnlyState();
  }, [loadReadOnlyState]);

  const selectedSet = useMemo(
    () => scenarioSets.find((s) => s.id === selectedSetId) ?? null,
    [scenarioSets, selectedSetId]
  );

  const buildBookSelectors = useCallback((): UnifiedPortfolioSelector[] => {
    const out: UnifiedPortfolioSelector[] = [{ ...selector, reporting_currency: currency }];
    for (const id of selectedExtraBookIds) {
      if (id.startsWith("group:")) {
        out.push({ group_id: id.slice(6), reporting_currency: currency });
      } else if (id.startsWith("portfolio:")) {
        out.push({ portfolio_id: id.slice(10), reporting_currency: currency });
      }
    }
    return out;
  }, [selector, currency, selectedExtraBookIds]);

  const parsedSeed = useMemo(() => {
    const n = Number(seedInput);
    return Number.isFinite(n) && n >= 0 ? Math.floor(n) : 42;
  }, [seedInput]);

  const effectiveThemePrompt =
    focusMode === "custom" && themePrompt.trim() ? themePrompt.trim() : undefined;

  async function handleEstimateRefresh() {
    setBusyAction("estimate");
    setError(null);
    try {
      const est = await estimatePredictiveStressRefresh({
        horizon_weeks: 1.0,
        theme_prompt: effectiveThemePrompt
      });
      setEstimate(est);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Failed to estimate refresh cost.");
    } finally {
      setBusyAction(null);
    }
  }

  async function executeReplayForSet(targetSet: PredictiveScenarioSetRecord) {
    const seq = ++runSeqRef.current;
    let weightsPayload: Record<string, number> | undefined;
    if (useJudgmentalMixture) {
      weightsPayload = {};
      const bW = Number(weightInputs.baseline ?? "0.6");
      if (Number.isFinite(bW) && bW > 0) weightsPayload.baseline = bW;
      for (const sc of targetSet.scenarios) {
        const w = Number(weightInputs[sc.scenario_id] ?? "0");
        if (Number.isFinite(w) && w > 0) weightsPayload[sc.scenario_id] = w;
      }
    }
    const thrAmt = Number(customThresholdAmt);
    const run = await replayPredictiveStress({
      scenario_set_id: targetSet.id,
      selectors: buildBookSelectors(),
      scenario_weights: weightsPayload,
      tier,
      seed: parsedSeed,
      reporting_currency: currency,
      threshold_loss_reporting: Number.isFinite(thrAmt) && thrAmt > 0 ? thrAmt : undefined,
      hypothetical_edits: edits,
      hypothetical_label: edits.length > 0 ? "Proposed position change" : undefined,
      allow_stale_replay: allowStaleReplay
    });
    if (runSeqRef.current !== seq) return run;
    setActiveRun(run);
    setActiveBookIdx(0);
    setActiveMetricKey(run.books[0]?.conditional_scenarios[0]?.scenario_id ?? "baseline");
    setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)].slice(0, 20));
    void listPredictiveForecasts(60).then(setForecasts).catch(() => {});
    return run;
  }

  async function handleRunBaseline() {
    const seq = ++runSeqRef.current;
    setBusyAction("baseline");
    setError(null);
    setNotice(null);
    try {
      const thrAmt = Number(customThresholdAmt);
      const run = await runPredictiveStressBaseline({
        selectors: buildBookSelectors(),
        horizon_weeks: 1.0,
        tier,
        seed: parsedSeed,
        reporting_currency: currency,
        threshold_loss_reporting: Number.isFinite(thrAmt) && thrAmt > 0 ? thrAmt : undefined,
        hypothetical_edits: edits,
        hypothetical_label: edits.length > 0 ? "Proposed position change" : undefined,
        allow_stale_data: allowStaleReplay
      });
      if (runSeqRef.current !== seq) return;
      setActiveRun(run);
      setActiveBookIdx(0);
      setActiveMetricKey("baseline");
      setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)].slice(0, 20));
      setNotice(
        isJa
          ? `統計ベースラインVaRを算出しました（$0 · ${run.settings.num_paths.toLocaleString()}パス · ${run.runtime_ms}ms）。`
          : `Computed 1W Statistical FHS VaR ($0 · ${run.settings.num_paths.toLocaleString()} paths · ${run.runtime_ms}ms).`
      );
      void listPredictiveForecasts(60).then(setForecasts).catch(() => {});
    } catch (exc) {
      if (runSeqRef.current !== seq) return;
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Baseline simulation failed.");
    } finally {
      if (runSeqRef.current === seq) setBusyAction(null);
    }
  }

  /** One-click flow: generates fresh scenarios (Auto AI or No-AI Fallback) AND immediately
   *  runs the $0 seeded Monte Carlo replay on the active book so results appear right away. */
  async function handleGenerateAndRun(useFallbackNoAi: boolean) {
    setBusyAction(useFallbackNoAi ? "fallback" : "refresh");
    setError(null);
    setNotice(null);
    try {
      const res = await refreshPredictiveScenarioSet({
        horizon_weeks: 1.0,
        theme_prompt: effectiveThemePrompt,
        enable_search: false,
        use_fallback_no_ai: useFallbackNoAi,
        scenario_count_target: 3
      });
      const rec = res.scenario_set;
      setScenarioSets((prev) => [rec, ...prev.filter((s) => s.id !== rec.id)]);
      setSelectedSetId(rec.id);

      // Immediately price those scenarios on the active book with $0 seeded Monte Carlo
      const run = await executeReplayForSet(rec);
      setNotice(
        useFallbackNoAi
          ? isJa
            ? `AIなしフォールバックで${rec.scenarios.length}シナリオを生成し、即時シミュレーションしました（$0 · ${run.runtime_ms}ms）。`
            : `Generated ${rec.scenarios.length} zero-AI scenarios and ran Monte Carlo immediately ($0 · ${run.runtime_ms}ms).`
          : isJa
            ? `Geminiが足元の注目リスク仮説${rec.scenarios.length}件を提案し、即時シミュレーションしました（推定$${rec.cost_telemetry.estimated_spend_usd.toFixed(4)} · 月残高$${rec.cost_telemetry.remaining_monthly_budget_usd.toFixed(2)}）。`
            : `Gemini proposed ${rec.scenarios.length} regime-matched stress hypotheses and simulated them immediately (est. $${rec.cost_telemetry.estimated_spend_usd.toFixed(4)}, monthly remaining $${rec.cost_telemetry.remaining_monthly_budget_usd.toFixed(2)}).`
      );
      void Promise.all([getPredictiveStressStatus(), estimatePredictiveStressRefresh({ horizon_weeks: 1.0 })])
        .then(([st, est]) => {
          setStatus(st);
          setEstimate(est);
        })
        .catch(() => {});
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Scenario generation failed.");
    } finally {
      setBusyAction(null);
    }
  }

  async function handleReplaySavedSet() {
    if (!selectedSet) return;
    setBusyAction("replay");
    setError(null);
    setNotice(null);
    try {
      const run = await executeReplayForSet(selectedSet);
      setNotice(
        isJa
          ? `保存済み${selectedSet.scenarios.length}シナリオをリプレイしました（$0 · ${run.settings.num_paths.toLocaleString()}パス · ${run.runtime_ms}ms）。`
          : `Replayed ${selectedSet.scenarios.length} saved scenarios on ${run.books[0]?.book_name ?? "book"} ($0 · ${run.settings.num_paths.toLocaleString()} paths · ${run.runtime_ms}ms).`
      );
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Scenario replay failed.");
    } finally {
      setBusyAction(null);
    }
  }

  function handleAddEdit() {
    const val = Number(editAmount);
    if (!Number.isFinite(val) || val === 0) return;
    const ticker = editTicker.trim().toUpperCase() || "CASH";
    const next: HypotheticalPositionEdit =
      editAction === "add_cash" || editAction === "add_notional"
        ? { action: editAction, ticker, notional_reporting: val, currency: editCurrency }
        : editAction === "set_weight"
          ? { action: editAction, ticker, weight_delta: val / 100, currency: editCurrency }
          : editAction === "set_shares"
            ? { action: editAction, ticker, target_quantity: Math.abs(val), currency: editCurrency }
            : { action: editAction, ticker, quantity_delta: Math.abs(val), currency: editCurrency };
    setEdits((prev) => [...prev, next]);
  }

  async function handleRecordOutcome(forecastId: string) {
    const raw = Number(outcomeInputs[forecastId]);
    if (!Number.isFinite(raw)) return;
    setBusyAction(`outcome_${forecastId}`);
    setError(null);
    try {
      const updated = await recordPredictiveForecastOutcome(forecastId, raw / 100);
      setForecasts(updated);
      setNotice(
        isJa
          ? "実績損益を記録し、ウォークフォワード検証を更新しました。"
          : "Recorded realized 1W outcome and updated walk-forward validation statistics."
      );
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Failed to record outcome.");
    } finally {
      setBusyAction(null);
    }
  }

  const activeBook: BookSimulationResult | null = activeRun?.books[activeBookIdx] ?? activeRun?.books[0] ?? null;
  const activeMetric: DistributionRiskMetrics | null = useMemo(() => {
    if (!activeBook) return null;
    if (activeMetricKey === "baseline") return activeBook.baseline;
    if (activeMetricKey === "weighted_mixture" && activeBook.weighted_mixture) {
      return activeBook.weighted_mixture;
    }
    return (
      activeBook.conditional_scenarios.find((s) => s.scenario_id === activeMetricKey) ??
      activeBook.baseline
    );
  }, [activeBook, activeMetricKey]);

  // Find matching scenario spec for the currently selected distribution (shows exact hypothesis & factor shocks inline!)
  const activeScenarioSpec = useMemo(() => {
    if (!activeMetric?.scenario_id) return null;
    for (const s of scenarioSets) {
      const match = s.scenarios.find((sc) => sc.scenario_id === activeMetric.scenario_id);
      if (match) return match;
    }
    return null;
  }, [activeMetric?.scenario_id, scenarioSets]);

  const ccy = activeBook?.reporting_currency ?? currency;

  const visibleTagDrivers = useMemo(() => {
    const raw = activeMetric?.tail_drivers.tags ?? [];
    if (showImportTags) return raw;
    const clean = raw.filter((t) => filterDisplayTags([t.tag], false).length > 0);
    return clean.length > 0 ? clean : raw;
  }, [activeMetric?.tail_drivers.tags, showImportTags]);

  const hasSavedScenariosNotInActiveRun =
    Boolean(selectedSet && selectedSet.scenarios.length > 0) &&
    Boolean(activeBook && activeBook.conditional_scenarios.length === 0);

  return (
    <div className="ps-workbench">
      {/* Compact Single-Card Command Header (Results stay immediately above the fold) */}
      <section className="result-card ps-banner">
        <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
          <div className="wm-inline-row" style={{ gap: 10 }}>
            <strong>
              {activeScopeLabel ?? (isJa ? "対象ポートフォリオ" : "Active Book")}
            </strong>
            {activeMtmNav != null && activeMtmNav > 0 ? (
              <span className="meta-pill">
                NAV: <strong>{fmtMoney(activeMtmNav, currency)}</strong>
              </span>
            ) : null}
            <span className="meta-pill">{currency}</span>
          </div>
          {status ? (
            <div className="ps-budget-pills">
              <span className="meta-pill">
                {isJa ? "月次AI予算" : "Monthly budget"}:{" "}
                <strong>${status.monthly_remaining_usd.toFixed(2)}</strong> / ${status.monthly_cap_usd.toFixed(2)}
              </span>
              {estimate ? (
                <span className="meta-pill">
                  Est. <strong>${estimate.estimated_cost_per_attempt_usd.toFixed(4)}</strong>/run
                </span>
              ) : null}
            </div>
          ) : null}
        </div>

        {/* Focus Mode: Default = AI Regime-Matched Stress Hypotheses */}
        <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
          <div className="wm-inline-row" style={{ gap: 6 }}>
            <button
              type="button"
              className={`wm-tab${focusMode === "auto" ? " is-active" : ""}`}
              onClick={() => setFocusMode("auto")}
            >
              <Sparkles size={13} style={{ verticalAlign: "middle", marginRight: 4 }} />
              {isJa ? "AI提案（足元の注目1週間ストレス）" : "Auto — suggest current 1W stress hypotheses"}
            </button>
            <button
              type="button"
              className={`wm-tab${focusMode === "custom" ? " is-active" : ""}`}
              onClick={() => setFocusMode("custom")}
            >
              {isJa ? "テーマを手動指定" : "Custom focus"}
            </button>
          </div>
          {selectedSet ? (
            <div className="wm-inline-row" style={{ gap: 6 }}>
              <select
                aria-label={isJa ? "保存済みシナリオセット" : "Saved scenario set"}
                value={selectedSetId}
                onChange={(e) => setSelectedSetId(e.target.value)}
                style={{ fontSize: "0.78rem" }}
              >
                {scenarioSets.map((s) => (
                  <option key={s.id} value={s.id}>
                    {s.market_as_of_date} · {s.scenarios.length} scenarios ({s.source === "gemini" ? "AI" : "No-AI"})
                    {s.is_stale ? " [Stale]" : ""}
                  </option>
                ))}
              </select>
              <button
                type="button"
                className="ghost-button"
                disabled={busyAction !== null}
                onClick={() =>
                  void deletePredictiveScenarioSet(selectedSet.id)
                    .then(() => loadReadOnlyState())
                    .catch((exc) => setError(exc instanceof Error ? exc.message : "Delete failed."))
                }
                aria-label="Delete saved scenario set"
                title="Delete selected scenario set"
              >
                <Trash2 size={13} />
              </button>
            </div>
          ) : null}
        </div>

        {focusMode === "auto" ? (
          <p className="muted" style={{ fontSize: "0.78rem", margin: "0 0 10px" }}>
            {isJa
              ? "保有銘柄や個人情報は送信せず、現在のVIX・金利・為替・ボラティリティからGeminiが仮説的な1週間ストレスシナリオ3件を提案し、条件付きモンテカルロ分布を試算します（確率予測ではありません）。"
              : "Gemini inspects today's live market regime (VIX, 10Y yields, FX, volatility) — with zero holdings or PII sent — proposes 3 hypothetical 1-week stress scenarios (not calibrated forecasts), and simulates them on your book."}
          </p>
        ) : (
          <input
            style={{ width: "100%", marginBottom: 10 }}
            value={themePrompt}
            onChange={(e) => setThemePrompt(e.target.value)}
            placeholder={
              isJa
                ? "任意の着目テーマを入力（空欄ならAI自動提案）例: 円高急進と半導体決算ショック"
                : "Optional macro focus (leave blank for Auto AI), e.g. Yen carry unwind + Treasury auction shock"
            }
          />
        )}

        {/* Primary 1-Click Actions */}
        <div className="wm-inline-row" style={{ gap: 8 }}>
          <button
            type="button"
            className="primary-button"
            disabled={busyAction !== null || (estimate != null && !estimate.can_dispatch)}
            onClick={() => void handleGenerateAndRun(false)}
          >
            <Sparkles size={14} />{" "}
            {busyAction === "refresh"
              ? isJa ? "AIシナリオ生成 & 試算中…" : "Generating AI scenarios & simulating…"
              : isJa
                ? `AI仮説シナリオ生成 & 実行${estimate ? ` (~$${estimate.estimated_cost_per_attempt_usd.toFixed(2)})` : ""}`
                : `Generate AI Scenarios & Run${estimate ? ` (~$${estimate.estimated_cost_per_attempt_usd.toFixed(2)})` : ""}`}
          </button>

          {selectedSet ? (
            <button
              type="button"
              className="ghost-button"
              disabled={busyAction !== null}
              onClick={() => void handleReplaySavedSet()}
            >
              <Repeat size={14} />{" "}
              {busyAction === "replay"
                ? isJa ? "計算中…" : "Running…"
                : isJa
                  ? "保存済みセットを再実行 ($0)"
                  : "Replay Saved Set ($0)"}
            </button>
          ) : null}

          <button
            type="button"
            className="ghost-button"
            disabled={busyAction !== null}
            onClick={() => void handleRunBaseline()}
          >
            <Play size={14} />{" "}
            {busyAction === "baseline"
              ? isJa ? "計算中…" : "Running…"
              : isJa
                ? "AIなしで統計試算 ($0)"
                : "Simulate without AI ($0)"}
          </button>
        </div>

        {estimate?.blocking_reason ? (
          <p className="down" style={{ fontSize: "0.78rem", margin: "6px 0 0" }}>
            {estimate.blocking_reason}
          </p>
        ) : null}
        {selectedSet?.is_stale ? (
          <p className="down" style={{ fontSize: "0.76rem", margin: "6px 0 0" }}>
            <AlertTriangle size={12} style={{ verticalAlign: "middle", marginRight: 4 }} />
            {selectedSet.stale_reason}
          </p>
        ) : null}

        {/* Progressive Disclosure: Advanced Simulation, Multi-Book & What-If Options */}
        <details className="advanced-diagnostics" style={{ marginTop: 10, marginBottom: 0 }}>
          <summary>
            {isJa
              ? `詳細設定 · パス数 (${tier === "detailed" ? "100k" : "10k"}) · 追加比較ブック (${selectedExtraBookIds.length}) · 仮想売買What-If (${edits.length}) · AIなしフォールバック`
              : `Options · Paths (${tier === "detailed" ? "100k" : "10k"}) · Extra books (${selectedExtraBookIds.length}) · What-If trades (${edits.length}) · No-AI fallback & cost`}
          </summary>
          <div style={{ marginTop: 10, display: "grid", gap: 12 }}>
            <div className="wm-form-grid" style={{ marginBottom: 0 }}>
              <label>
                <span>{isJa ? "パス数" : "Path tier"}</span>
                <select value={tier} onChange={(e) => setTier(e.target.value as "preview" | "detailed")}>
                  <option value="preview">Preview — 10,000 paths</option>
                  <option value="detailed">Detailed — 100,000 paths</option>
                </select>
              </label>
              <label>
                <span>{isJa ? "乱数シード" : "Seed"}</span>
                <input type="number" min={0} value={seedInput} onChange={(e) => setSeedInput(e.target.value)} />
              </label>
              <label>
                <span>{isJa ? `損失閾値 (${currency})` : `Loss threshold (${currency})`}</span>
                <input
                  type="number"
                  min={0}
                  placeholder="e.g. 25000"
                  value={customThresholdAmt}
                  onChange={(e) => setCustomThresholdAmt(e.target.value)}
                />
              </label>
              <div style={{ display: "flex", alignItems: "flex-end", gap: 6 }}>
                <button
                  type="button"
                  className="ghost-button"
                  disabled={busyAction !== null}
                  onClick={() => void handleGenerateAndRun(true)}
                >
                  {isJa ? "AIなしフォールバック実行 ($0)" : "No-AI Fallback & Run ($0)"}
                </button>
                <button
                  type="button"
                  className="ghost-button"
                  disabled={busyAction !== null}
                  onClick={() => void handleEstimateRefresh()}
                >
                  <RefreshCw size={13} /> {isJa ? "見積更新" : "Re-estimate"}
                </button>
              </div>
            </div>

            {estimate ? (
              <div className="ps-estimate-box" style={{ marginTop: 0 }}>
                <span>
                  Est. input <strong>{estimate.estimated_input_tokens.toLocaleString()}</strong> tok · Max out+think{" "}
                  <strong>{estimate.max_output_tokens.toLocaleString()}</strong> tok · Per attempt:{" "}
                  <strong>${estimate.estimated_cost_per_attempt_usd.toFixed(4)}</strong> · Worst-case (
                  {estimate.max_attempts}×): <strong>${estimate.worst_case_refresh_cost_usd.toFixed(4)}</strong> (cap $
                  {estimate.per_refresh_cap_usd.toFixed(2)})
                </span>
              </div>
            ) : null}

            <div className="wm-inline-row">
              <label className="wm-check-label">
                <input
                  type="checkbox"
                  checked={allowStaleReplay}
                  onChange={(e) => setAllowStaleReplay(e.target.checked)}
                />{" "}
                {isJa ? "古いデータの明示リプレイを許可" : "Allow stale replay"}
              </label>
              <label className="wm-check-label">
                <input
                  type="checkbox"
                  checked={useJudgmentalMixture}
                  onChange={(e) => setUseJudgmentalMixture(e.target.checked)}
                />{" "}
                {isJa ? "手動ウェイト混合（未校正）" : "Specify judgmental weights (uncalibrated)"}
              </label>
            </div>

            {useJudgmentalMixture && selectedSet ? (
              <div className="ps-weights-box" style={{ marginTop: 0 }}>
                <div className="muted" style={{ fontSize: "0.72rem", marginBottom: 4 }}>
                  Must sum to 1.0 (labeled as uncalibrated scenario-weighted stress result):
                </div>
                <div className="wm-inline-row">
                  <label>
                    <span>baseline</span>
                    <input
                      type="number"
                      step="0.05"
                      style={{ width: 64 }}
                      value={weightInputs.baseline ?? "0.6"}
                      onChange={(e) => setWeightInputs((p) => ({ ...p, baseline: e.target.value }))}
                    />
                  </label>
                  {selectedSet.scenarios.map((sc) => (
                    <label key={sc.scenario_id}>
                      <span>{sc.scenario_id}</span>
                      <input
                        type="number"
                        step="0.05"
                        style={{ width: 64 }}
                        value={weightInputs[sc.scenario_id] ?? "0.2"}
                        onChange={(e) => setWeightInputs((p) => ({ ...p, [sc.scenario_id]: e.target.value }))}
                      />
                    </label>
                  ))}
                </div>
              </div>
            ) : null}

            {/* Compare Additional Books */}
            <div>
              <strong style={{ fontSize: "0.78rem", display: "block", marginBottom: 4 }}>
                {isJa ? "追加比較ブック（同一パスで個別評価）" : "Compare Additional Books (Shared Seeded Paths)"}
              </strong>
              <div className="wm-inline-row" style={{ gap: 6 }}>
                {groups.map((g) => {
                  const key = `group:${g.id}`;
                  const checked = selectedExtraBookIds.includes(key);
                  return (
                    <label key={key} className="wm-tag-pill" style={{ cursor: "pointer" }}>
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={(e) =>
                          setSelectedExtraBookIds((prev) =>
                            e.target.checked ? [...prev, key] : prev.filter((x) => x !== key)
                          )
                        }
                      />
                      Group: {g.name}
                    </label>
                  );
                })}
                {savedPortfolios
                  .filter((p) => !p.archived)
                  .map((p) => {
                    const key = `portfolio:${p.id}`;
                    const checked = selectedExtraBookIds.includes(key);
                    return (
                      <label key={key} className="wm-tag-pill" style={{ cursor: "pointer" }}>
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={(e) =>
                            setSelectedExtraBookIds((prev) =>
                              e.target.checked ? [...prev, key] : prev.filter((x) => x !== key)
                            )
                          }
                        />
                        {p.name}
                      </label>
                    );
                  })}
              </div>
            </div>

            {/* Proposed Position Change (Before vs After) */}
            <div>
              <strong style={{ fontSize: "0.78rem", display: "block", marginBottom: 4 }}>
                {isJa ? "仮想ポジション変更（Before vs After · 非破壊）" : "Proposed Trade What-If (Before vs. After · Non-Destructive)"}
              </strong>
              <div className="wm-inline-row">
                <select
                  value={editAction}
                  onChange={(e) => setEditAction(e.target.value as HypotheticalPositionEdit["action"])}
                >
                  <option value="add_cash">Add/Withdraw Cash ({currency})</option>
                  <option value="add_notional">Add/Trim Notional ({currency})</option>
                  <option value="add_shares">Buy Shares</option>
                  <option value="remove_shares">Sell Shares</option>
                  <option value="set_weight">Shift Weight (%)</option>
                </select>
                <input style={{ width: 90 }} value={editTicker} onChange={(e) => setEditTicker(e.target.value)} placeholder="Ticker" />
                <input style={{ width: 95 }} type="number" step="any" value={editAmount} onChange={(e) => setEditAmount(e.target.value)} placeholder="Value" />
                <input style={{ width: 64 }} value={editCurrency} onChange={(e) => setEditCurrency(e.target.value.toUpperCase())} placeholder="CCY" />
                <button type="button" className="ghost-button" onClick={handleAddEdit}>
                  <Plus size={13} /> Add
                </button>
              </div>
              {edits.length > 0 ? (
                <div className="wm-inline-row" style={{ marginTop: 6 }}>
                  {edits.map((ed, idx) => (
                    <span key={idx} className="wm-tag-pill">
                      {ed.action} {ed.ticker}{" "}
                      {ed.notional_reporting != null
                        ? fmtSignedMoney(ed.notional_reporting, ed.currency ?? currency)
                        : ed.quantity_delta != null
                          ? `${ed.quantity_delta} sh`
                          : ed.weight_delta != null
                            ? fmtPct(ed.weight_delta, 1, true)
                            : ""}
                      <button
                        type="button"
                        className="ghost-button"
                        style={{ padding: "0 4px", minHeight: 18 }}
                        onClick={() => setEdits((prev) => prev.filter((_, i) => i !== idx))}
                        aria-label="Remove hypothetical edit"
                      >
                        ×
                      </button>
                    </span>
                  ))}
                </div>
              ) : null}
            </div>
          </div>
        </details>
      </section>

      {error ? <p className="down" role="alert" style={{ margin: 0 }}>{error}</p> : null}
      {notice ? <p className="up" role="status" style={{ margin: 0 }}>{notice}</p> : null}

      {/* RESULTS IMMEDIATELY ABOVE THE FOLD */}
      {activeRun && activeBook && activeMetric ? (
        <div style={{ display: "grid", gap: 12 }}>
          {/* Compact Book Switcher + Export Bar */}
          <div className="wm-inline-row" style={{ justifyContent: "space-between" }}>
            <div className="wm-inline-row" style={{ gap: 6 }}>
              {activeRun.books.length > 1 ? (
                activeRun.books.map((b, idx) => (
                  <button
                    key={`${b.book_id}-${idx}`}
                    type="button"
                    className={`wm-tab${idx === activeBookIdx ? " is-active" : ""}`}
                    onClick={() => setActiveBookIdx(idx)}
                  >
                    {b.book_name} ({fmtMoney(b.nav_reporting, b.reporting_currency, true)})
                  </button>
                ))
              ) : (
                <strong style={{ fontSize: "0.9rem" }}>
                  {activeBook.book_name} — {activeMetric.label}
                </strong>
              )}
              <span className="meta-pill">
                {activeRun.settings.num_paths.toLocaleString()} paths · {activeRun.runtime_ms}ms · Pricing{" "}
                {activeRun.run_manifest?.effective_pricing_date || activeRun.market_as_of_date}
                {activeRun.run_manifest?.effective_factor_date &&
                activeRun.run_manifest.effective_factor_date !==
                  (activeRun.run_manifest.effective_pricing_date || activeRun.market_as_of_date)
                  ? ` · Factor ${activeRun.run_manifest.effective_factor_date}`
                  : ""}
                {" "}· Paid AI: {activeRun.paid_calls}
              </span>
            </div>
            <div className="wm-inline-row" style={{ gap: 6 }}>
              <a className="ghost-button" href={predictiveRunExportUrl(activeRun.id, "csv")} download>
                <Download size={13} /> CSV
              </a>
              <a className="ghost-button" href={predictiveRunExportUrl(activeRun.id, "json")} download>
                <Download size={13} /> JSON
              </a>
            </div>
          </div>

          {activeRun.books_overlap && activeRun.overlap_warning ? (
            <p className="down" style={{ fontSize: "0.78rem", margin: 0 }}>
              <AlertTriangle size={13} style={{ verticalAlign: "middle", marginRight: 4 }} />
              {activeRun.overlap_warning}
            </p>
          ) : null}

          {/* Executive 4-Card Hero VaR / ES KPI Strip */}
          <div className="wm-strip" style={{ marginBottom: 0 }}>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{isJa ? "1週間 95% VaR" : "1W VaR 95%"}</span>
              <span className="wm-kpi-val down">{fmtMoney(activeMetric.var_95_reporting, ccy)}</span>
              <span className="wm-kpi-sub">
                {fmtPct(activeMetric.var_95_pct, 2)} of NAV · ±{fmtPct(activeMetric.var_95_se_pct, 2)} SE
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{isJa ? "1週間 95% ES (CVaR)" : "1W Expected Shortfall 95%"}</span>
              <span className="wm-kpi-val down">{fmtMoney(activeMetric.es_95_reporting, ccy)}</span>
              <span className="wm-kpi-sub">
                {fmtPct(activeMetric.es_95_pct, 2)} of NAV · ±{fmtPct(activeMetric.es_95_se_pct, 2)} SE
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{isJa ? "1週間 99% VaR" : "1W VaR 99%"}</span>
              <span className="wm-kpi-val down">{fmtMoney(activeMetric.var_99_reporting, ccy)}</span>
              <span className="wm-kpi-sub">
                {fmtPct(activeMetric.var_99_pct, 2)} of NAV · ±{fmtPct(activeMetric.var_99_se_pct, 2)} SE
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{isJa ? "1週間 99% ES (テール平均)" : "1W Expected Shortfall 99%"}</span>
              <span className="wm-kpi-val down">{fmtMoney(activeMetric.es_99_reporting, ccy)}</span>
              <span className="wm-kpi-sub">
                {fmtPct(activeMetric.es_99_pct, 2)} of NAV
                {activeMetric.delta_vs_baseline_es99_reporting != null
                  ? ` · Δ ${fmtSignedMoney(activeMetric.delta_vs_baseline_es99_reporting, ccy, true)}`
                  : ` · ±${fmtPct(activeMetric.es_99_se_pct, 2)} SE`}
              </span>
            </div>
          </div>

          {/* Baseline VaR vs Conditional AI Scenarios Comparison */}
          <div className="result-card">
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
              <h4 style={{ margin: 0 }}>
                {isJa
                  ? `ベースライン VaR と AI条件付きストレス比較 — ${activeBook.book_name}`
                  : `Baseline VaR vs. AI Stress Scenarios — ${activeBook.book_name}`}
              </h4>
              {hasSavedScenariosNotInActiveRun && selectedSet ? (
                <button
                  type="button"
                  className="primary-button"
                  disabled={busyAction !== null}
                  onClick={() => void handleReplaySavedSet()}
                >
                  <Repeat size={13} />{" "}
                  {isJa
                    ? `保存済みAIシナリオ${selectedSet.scenarios.length}件も今すぐ反映 ($0)`
                    : `Run ${selectedSet.scenarios.length} saved AI scenarios on this book ($0)`}
                </button>
              ) : (
                <span className="muted" style={{ fontSize: "0.75rem" }}>
                  {isJa ? "行またはバーをクリックして詳細を切替" : "Click any row or bar to inspect its distribution & drivers"}
                </span>
              )}
            </div>
            {(() => {
              const allMetrics = [
                activeBook.baseline,
                ...activeBook.conditional_scenarios,
                ...(activeBook.weighted_mixture ? [activeBook.weighted_mixture] : [])
              ];
              return allMetrics.length > 1 ? (
                <div style={{ marginBottom: 12 }}>
                  <ScenarioTailComparisonSvg
                    metrics={allMetrics}
                    activeKey={activeMetricKey}
                    currency={ccy}
                    onSelect={setActiveMetricKey}
                  />
                </div>
              ) : null;
            })()}
            <TableScroll>
              <table className="data-table">
                <thead>
                  <tr>
                    <th>{isJa ? "分布" : "Distribution"}</th>
                    <th>{isJa ? "区分" : "Type"}</th>
                    <th className="num">95% VaR</th>
                    <th className="num">95% ES</th>
                    <th className="num">99% VaR</th>
                    <th className="num">99% ES</th>
                    <th className="num">Δ ES99 vs Base</th>
                  </tr>
                </thead>
                <tbody>
                  {[
                    activeBook.baseline,
                    ...activeBook.conditional_scenarios,
                    ...(activeBook.weighted_mixture ? [activeBook.weighted_mixture] : [])
                  ].map((m) => {
                    const mKey =
                      m.metric_kind === "scenario_weighted_stress_result"
                        ? "weighted_mixture"
                        : (m.scenario_id ?? "baseline");
                    const selected = activeMetricKey === mKey;
                    return (
                      <tr
                        key={mKey}
                        onClick={() => setActiveMetricKey(mKey)}
                        style={{
                          cursor: "pointer",
                          background: selected ? "var(--accent-soft)" : undefined
                        }}
                      >
                        <td><strong>{m.label}</strong></td>
                        <td>
                          <span className="meta-pill">
                            {m.metric_kind === "fhs_baseline"
                              ? "FHS Baseline VaR"
                              : m.metric_kind === "scenario_weighted_stress_result"
                                ? "Weighted Stress (Uncalibrated)"
                                : "Conditional Stress"}
                          </span>
                        </td>
                        <td className="num down">{fmtMoney(m.var_95_reporting, ccy)} ({fmtPct(m.var_95_pct, 1)})</td>
                        <td className="num down">{fmtMoney(m.es_95_reporting, ccy)} ({fmtPct(m.es_95_pct, 1)})</td>
                        <td className="num down"><strong>{fmtMoney(m.var_99_reporting, ccy)}</strong> ({fmtPct(m.var_99_pct, 1)})</td>
                        <td className="num down"><strong>{fmtMoney(m.es_99_reporting, ccy)}</strong> ({fmtPct(m.es_99_pct, 1)})</td>
                        <td className="num">
                          {m.delta_vs_baseline_es99_reporting != null
                            ? `${fmtSignedMoney(m.delta_vs_baseline_es99_reporting, ccy)} (${fmtPct(m.delta_vs_baseline_es99_pct ?? 0, 1, true)})`
                            : "—"}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </TableScroll>
            {/* Active AI Scenario Thesis & Factor Shocks Callout */}
            {activeScenarioSpec ? (
              <div className="wm-drawer-box" style={{ marginTop: 10 }}>
                <div style={{ fontSize: "0.8rem", marginBottom: 6 }}>
                  <strong>{activeScenarioSpec.title}:</strong>{" "}
                  <span className="muted">{activeScenarioSpec.market_hypothesis}</span>
                </div>
                <div className="wm-inline-row" style={{ gap: 5 }}>
                  {activeScenarioSpec.factor_shocks.map((fs) => (
                    <span key={fs.factor} className="wm-tag-pill">
                      <code>{fs.factor}</code>{" "}
                      <strong className={fs.shock < 0 ? "down" : "up"}>
                        {fs.unit === "yield_change"
                          ? `${fs.shock >= 0 ? "+" : ""}${Math.round(fs.shock * 10000)}bp`
                          : fmtPct(fs.shock, 1, true)}
                      </strong>
                    </span>
                  ))}
                </div>
              </div>
            ) : null}
            {activeMetric.calibration_notice ? (
              <p className="muted" style={{ fontSize: "0.75rem", margin: "8px 0 0" }}>
                {activeMetric.calibration_notice}
              </p>
            ) : null}
          </div>

          {/* Loss Distribution Histogram + Worst-Case Day */}
          <div className="wm-grid-2" style={{ marginBottom: 0 }}>
            <section className="result-card">
              <h4>{isJa ? "1週間 損失分布" : "1-Week Loss Distribution"} — {activeMetric.label}</h4>
              {activeMetric.histogram.length > 0 ? (
                <LossDistributionSvg metric={activeMetric} baseline={activeBook.baseline} currency={ccy} />
              ) : null}
              <div className="wm-inline-row" style={{ marginTop: 8, gap: 6 }}>
                {activeMetric.threshold_breaches.map((tb, idx) => (
                  <span key={idx} className="meta-pill">
                    Loss ≥ {fmtPct(tb.threshold_loss_pct, 0)} ({fmtMoney(tb.threshold_loss_reporting, ccy, true)}):{" "}
                    <strong>{fmtPct(tb.breach_rate, 1)}</strong>
                  </span>
                ))}
              </div>
            </section>

            <section className="result-card">
              <h4>{isJa ? "代表テールパス（ワースト0.5%週）" : "Example Worst-0.5% Week (Replayable Path)"}</h4>
              <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
                Path #{activeMetric.representative_tail_path.path_index} ·{" "}
                {(activeMetric.representative_tail_path.percentile_rank * 100).toFixed(1)}th pct · Loss{" "}
                <strong className="down">
                  {fmtMoney(activeMetric.representative_tail_path.portfolio_loss_reporting, ccy)} (
                  {fmtPct(activeMetric.representative_tail_path.portfolio_loss_pct, 1)})
                </strong>
              </p>
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Position</th>
                      <th>CCY</th>
                      <th className="num">1W Return</th>
                      <th className="num">Loss ({ccy})</th>
                    </tr>
                  </thead>
                  <tbody>
                    {activeMetric.representative_tail_path.top_position_impacts.slice(0, 8).map((imp) => (
                      <tr key={imp.position_id}>
                        <td><strong>{imp.ticker}</strong></td>
                        <td>{imp.currency}</td>
                        <td className={`num ${imp.asset_return_reporting >= 0 ? "up" : "down"}`}>
                          {fmtPct(imp.asset_return_reporting, 1, true)}
                        </td>
                        <td className={`num ${imp.loss_reporting > 0 ? "down" : "up"}`}>
                          {fmtMoney(imp.loss_reporting, ccy)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </section>
          </div>

          {/* Worst 1% Tail Drivers (Positions, Tags, Factors, Currencies) */}
          <div className="result-card">
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
              <h4 style={{ margin: 0 }}>
                {isJa ? "ワースト1%（ES99）の主因分解" : "What Drives Your Worst-1% Tail Loss (ES99)"}
              </h4>
              <div className="wm-inline-row" style={{ gap: 8 }}>
                {driverTab === "positions" || driverTab === "tags" ? (
                  <label className="wm-check-label" style={{ fontSize: "0.74rem" }}>
                    <input
                      type="checkbox"
                      checked={showImportTags}
                      onChange={(e) => setShowImportTags(e.target.checked)}
                    />
                    {isJa ? "取込タグ表示" : "Show import tags"}
                  </label>
                ) : null}
                <div className="wm-tabs" role="tablist" style={{ marginBottom: 0 }}>
                  {(
                    [
                      ["positions", isJa ? "銘柄別" : "Positions"],
                      ["tags", isJa ? "タグ別" : "Tags"],
                      ["factors", isJa ? "ファクター別" : "Factors + FX"],
                      ["currencies", isJa ? "通貨別" : "Currencies"]
                    ] as Array<[DriverSubTab, string]>
                  ).map(([k, lbl]) => (
                    <button
                      key={k}
                      type="button"
                      role="tab"
                      aria-selected={driverTab === k}
                      className={`wm-tab${driverTab === k ? " is-active" : ""}`}
                      onClick={() => setDriverTab(k)}
                    >
                      {lbl}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            {driverTab === "positions" ? (
              <>
                {activeMetric.tail_drivers.positions.length > 0 ? (
                  <div style={{ marginBottom: 10 }}>
                    <TailRiskComparisonSvg
                      title={isJa ? "銘柄別：資本ウェイト vs ES99 テールリスク寄与率" : "Capital Weight vs. Share of Worst-1% Tail Loss (ES99)"}
                      rows={activeMetric.tail_drivers.positions.slice(0, 10).map((p) => ({
                        id: p.position_id,
                        label: p.ticker,
                        capitalPct: p.weight,
                        tailSharePct: p.share_of_es99,
                        lossAmt: p.tail_mean_loss_reporting
                      }))}
                      currency={ccy}
                    />
                  </div>
                ) : null}
                <TableScroll>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Position</th>
                        <th>CCY</th>
                        <th className="num">Weight</th>
                        <th className="num">Tail Mean Loss (ES99)</th>
                        <th className="num">Share of ES99</th>
                        <th className="num">Tail Risk / Cap</th>
                      </tr>
                    </thead>
                    <tbody>
                      {activeMetric.tail_drivers.positions.slice(0, 15).map((p) => {
                        const ratio = Math.abs(p.weight) > 1e-4 ? p.share_of_es99 / Math.abs(p.weight) : null;
                        const cleanName = p.name && p.name.trim().toUpperCase() !== p.ticker.trim().toUpperCase() ? p.name : null;
                        const dispTags = filterDisplayTags(p.tags, showImportTags);
                        return (
                          <tr key={p.position_id}>
                            <td>
                              <strong>{p.ticker}</strong>
                              {cleanName ? <span className="muted" style={{ fontSize: "0.75rem", marginLeft: 6 }}>{cleanName}</span> : null}
                              {dispTags.length > 0 ? (
                                <div className="wm-inline-row" style={{ gap: 3, marginTop: 2 }}>
                                  {dispTags.slice(0, 3).map((tg) => (
                                    <span key={tg} className="wm-tag-pill">#{tg}</span>
                                  ))}
                                  {dispTags.length > 3 ? (
                                    <span className="muted" style={{ fontSize: "0.7rem" }}>+{dispTags.length - 3}</span>
                                  ) : null}
                                </div>
                              ) : null}
                            </td>
                            <td>{p.currency}</td>
                            <td className="num">{fmtPct(p.weight, 1)}</td>
                            <td className={`num ${p.tail_mean_loss_reporting > 0 ? "down" : "up"}`}>
                              {fmtMoney(p.tail_mean_loss_reporting, ccy)} ({fmtPct(p.tail_mean_loss_pct_of_nav, 2)})
                            </td>
                            <td className="num"><strong>{fmtPct(p.share_of_es99, 1)}</strong></td>
                            <td className={`num ${ratio != null && ratio > 1.25 ? "down" : ""}`}>
                              {ratio != null ? `${ratio.toFixed(2)}×` : "—"}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </TableScroll>
              </>
            ) : null}

            {driverTab === "tags" ? (
              <>
                <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
                  {activeMetric.tail_drivers.tag_overlap_explanation}
                </p>
                {visibleTagDrivers.length > 0 ? (
                  <div style={{ marginBottom: 10 }}>
                    <TailRiskComparisonSvg
                      title={isJa ? "タグ別：資本ウェイト vs ES99 テールリスク寄与率" : "Tag / Theme Weight vs. Share of ES99 (Overlapping Thematic)"}
                      rows={visibleTagDrivers.slice(0, 10).map((t) => ({
                        id: t.tag,
                        label: `#${t.tag}`,
                        capitalPct: t.exposure_weight,
                        tailSharePct: t.share_of_es99,
                        lossAmt: t.tail_mean_loss_reporting
                      }))}
                      currency={ccy}
                    />
                  </div>
                ) : null}
                <TableScroll>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Tag</th>
                        <th className="num">Positions</th>
                        <th className="num">Exposure (% NAV)</th>
                        <th className="num">Tail Mean Loss (ES99)</th>
                        <th className="num">Tag Tail Loss %</th>
                        <th className="num">Share of ES99</th>
                        <th className="num">Tail Risk / Cap</th>
                      </tr>
                    </thead>
                    <tbody>
                      {visibleTagDrivers.map((t) => {
                        const tagLossPct = t.exposure_reporting > 1e-4 ? t.tail_mean_loss_reporting / t.exposure_reporting : null;
                        const ratio = Math.abs(t.exposure_weight) > 1e-4 ? t.share_of_es99 / Math.abs(t.exposure_weight) : null;
                        return (
                          <tr key={t.tag}>
                            <td><strong>#{t.tag}</strong></td>
                            <td className="num">{t.position_count}</td>
                            <td className="num">{fmtMoney(t.exposure_reporting, ccy)} ({fmtPct(t.exposure_weight, 1)})</td>
                            <td className={`num ${t.tail_mean_loss_reporting > 0 ? "down" : "up"}`}>
                              {fmtMoney(t.tail_mean_loss_reporting, ccy)}
                            </td>
                            <td className={`num ${tagLossPct != null && tagLossPct > 0 ? "down" : "up"}`}>
                              {tagLossPct != null ? fmtPct(-tagLossPct, 1, true) : "—"}
                            </td>
                            <td className="num"><strong>{fmtPct(t.share_of_es99, 1)}</strong></td>
                            <td className={`num ${ratio != null && ratio > 1.25 ? "down" : ""}`}>
                              {ratio != null ? `${ratio.toFixed(2)}×` : "—"}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </TableScroll>
              </>
            ) : null}

            {driverTab === "factors" ? (
              <>
                <p className="muted" style={{ fontSize: "0.76rem", marginTop: 0 }}>
                  Residual / idiosyncratic tail:{" "}
                  <strong>{fmtMoney(activeMetric.tail_drivers.residual_tail_loss_reporting, ccy)}</strong> · FX
                  translation tail:{" "}
                  <strong>{fmtMoney(activeMetric.tail_drivers.fx_translation_tail_loss_reporting, ccy)}</strong>
                </p>
                {activeMetric.tail_drivers.factors.length > 0 ? (
                  <div style={{ marginBottom: 10 }}>
                    <FactorTailBarSvg
                      rows={[
                        ...activeMetric.tail_drivers.factors.slice(0, 8).map((f) => ({
                          id: f.factor,
                          label: f.factor,
                          lossAmt: f.tail_mean_loss_reporting,
                          sharePct: f.share_of_es99,
                          anchored: f.is_anchored
                        })),
                        {
                          id: "__residual__",
                          label: "Idio / Resid",
                          lossAmt: activeMetric.tail_drivers.residual_tail_loss_reporting,
                          sharePct: activeMetric.es_99_reporting > 1e-6 ? activeMetric.tail_drivers.residual_tail_loss_reporting / activeMetric.es_99_reporting : 0,
                          anchored: false
                        },
                        {
                          id: "__fx__",
                          label: "FX Transl.",
                          lossAmt: activeMetric.tail_drivers.fx_translation_tail_loss_reporting,
                          sharePct: activeMetric.es_99_reporting > 1e-6 ? activeMetric.tail_drivers.fx_translation_tail_loss_reporting / activeMetric.es_99_reporting : 0,
                          anchored: false
                        }
                      ]}
                      currency={ccy}
                    />
                  </div>
                ) : null}
                <TableScroll>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Factor</th>
                        <th>Role</th>
                        <th className="num">Tail Mean Move</th>
                        <th className="num">Tail Mean Loss</th>
                        <th className="num">Share of ES99</th>
                      </tr>
                    </thead>
                    <tbody>
                      {activeMetric.tail_drivers.factors.slice(0, 14).map((f) => (
                        <tr key={f.factor}>
                          <td>
                            <strong>{f.factor}</strong>{" "}
                            <span className="muted" style={{ fontSize: "0.75rem" }}>{f.label}</span>
                          </td>
                          <td><span className="meta-pill">{f.is_anchored ? "Anchored" : "Conditional"}</span></td>
                          <td className="num">{fmtPct(f.tail_mean_factor_move, 2, true)}</td>
                          <td className={`num ${f.tail_mean_loss_reporting > 0 ? "down" : "up"}`}>
                            {fmtMoney(f.tail_mean_loss_reporting, ccy)}
                          </td>
                          <td className="num">{fmtPct(f.share_of_es99, 1)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </TableScroll>
              </>
            ) : null}

            {driverTab === "currencies" ? (
              <>
                {activeMetric.tail_drivers.currencies.length > 0 ? (
                  <div style={{ marginBottom: 10 }}>
                    <TailRiskComparisonSvg
                      title={isJa ? "通貨別：保有比率 vs ES99 テールリスク寄与率" : "Currency Exposure Weight vs. Share of ES99"}
                      rows={activeMetric.tail_drivers.currencies.map((c) => ({
                        id: c.currency,
                        label: c.currency,
                        capitalPct: c.exposure_weight,
                        tailSharePct: c.share_of_es99,
                        lossAmt: c.tail_mean_loss_reporting
                      }))}
                      currency={ccy}
                    />
                  </div>
                ) : null}
                <TableScroll>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Currency</th>
                        <th className="num">Exposure</th>
                        <th className="num">Tail Mean Loss</th>
                        <th className="num">Share of ES99</th>
                        <th className="num">Tail Risk / Cap</th>
                      </tr>
                    </thead>
                    <tbody>
                      {activeMetric.tail_drivers.currencies.map((c) => {
                        const ratio = Math.abs(c.exposure_weight) > 1e-4 ? c.share_of_es99 / Math.abs(c.exposure_weight) : null;
                        return (
                          <tr key={c.currency}>
                            <td><strong>{c.currency}</strong></td>
                            <td className="num">{fmtMoney(c.exposure_reporting, ccy)} ({fmtPct(c.exposure_weight, 1)})</td>
                            <td className={`num ${c.tail_mean_loss_reporting > 0 ? "down" : "up"}`}>
                              {fmtMoney(c.tail_mean_loss_reporting, ccy)}
                            </td>
                            <td className="num"><strong>{fmtPct(c.share_of_es99, 1)}</strong></td>
                            <td className={`num ${ratio != null && ratio > 1.25 ? "down" : ""}`}>
                              {ratio != null ? `${ratio.toFixed(2)}×` : "—"}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </TableScroll>
              </>
            ) : null}
          </div>

          {/* Before vs After Trade Impact (shown automatically when hypothetical edits exist) */}
          {activeBook.before_after.length > 0 ? (
            <div className="result-card">
              <h4>
                {isJa
                  ? "仮想変更のテール損失インパクト（同一パス・軸統一比較 · 保存保有は変更なし）"
                  : "Before vs. After Tail Loss Impact (Matched Axes · Shared Seeded Paths · Saved Holdings Untouched)"}
              </h4>
              {activeBook.before_after[0]?.before.histogram.length > 0 &&
              activeBook.before_after[0]?.after.histogram.length > 0 ? (
                <div style={{ marginBottom: 10 }}>
                  <BeforeAfterOverlaySvg
                    comparison={activeBook.before_after[0]}
                    currency={ccy}
                    isJa={isJa}
                  />
                </div>
              ) : null}
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Comparison</th>
                      <th className="num">Before ES99</th>
                      <th className="num">After ES99</th>
                      <th className="num">Δ ES99 ({ccy})</th>
                      <th className="num">Δ ES99 (% ± SE)</th>
                    </tr>
                  </thead>
                  <tbody>
                    {activeBook.before_after.map((ba, idx) => (
                      <tr key={idx}>
                        <td><strong>{ba.label}</strong></td>
                        <td className="num">{fmtMoney(ba.before.es_99_reporting, ccy)} ({fmtPct(ba.before.es_99_pct, 2)})</td>
                        <td className="num">{fmtMoney(ba.after.es_99_reporting, ccy)} ({fmtPct(ba.after.es_99_pct, 2)})</td>
                        <td className={`num ${ba.delta_es_99_reporting <= 0 ? "up" : "down"}`}>
                          {fmtSignedMoney(ba.delta_es_99_reporting, ccy)}
                        </td>
                        <td className={`num ${ba.delta_es_99_pct <= 0 ? "up" : "down"}`}>
                          {fmtPct(ba.delta_es_99_pct, 2, true)} (±{fmtPct(ba.delta_es_99_se_pct, 2)})
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}
        </div>
      ) : (
        <section className="result-card">
          <h4 style={{ marginTop: 0 }}>
            {isJa ? "1週間VaRと仮説ストレスの試算" : "1-Week VaR & Hypothetical Stress Simulation"}
          </h4>
          <p className="muted" style={{ fontSize: "0.84rem", marginTop: 0 }}>
            {isJa
              ? "「AIなしで統計試算 ($0)」でFHSベースラインVaR/ESを即時算出するか、「AI仮説シナリオ生成 & 実行」で市場環境に応じた3つの仮説ストレスと銘柄・タグ別のテールリスク分解を試算できます。"
              : "Run Simulate without AI ($0) for a statistical FHS VaR/ES baseline, or click Generate AI Scenarios & Run to propose 3 regime-matched hypothetical 1-week stresses with position & tag tail drivers."}
          </p>
          {selectedSet && selectedSet.scenarios.length > 0 ? (
            <div className="ps-scenario-preview">
              {selectedSet.scenarios.map((sc) => (
                <div key={sc.scenario_id} className="ps-scenario-card">
                  <strong>{sc.title}</strong>
                  {sc.market_hypothesis ? (
                    <span className="muted" style={{ lineHeight: 1.35 }}>
                      {sc.market_hypothesis.slice(0, 140)}
                      {sc.market_hypothesis.length > 140 ? "…" : ""}
                    </span>
                  ) : null}
                </div>
              ))}
            </div>
          ) : null}
        </section>
      )}

      {/* Collapsible Diagnostics, Walk-Forward Ledger & Past Runs */}
      <details className="advanced-diagnostics">
        <summary>
          <ShieldAlert size={13} style={{ verticalAlign: "middle", marginRight: 5 }} />
          {isJa
            ? `モデル診断・ウォークフォワード検証 (${forecasts?.summary.evaluated_sample_size ?? 0}/${forecasts?.summary.min_required_samples ?? 52})・実行履歴 (${runs.length})`
            : `Model Diagnostics, Walk-Forward Ledger (${forecasts?.summary.evaluated_sample_size ?? 0}/${forecasts?.summary.min_required_samples ?? 52}) & Past Runs (${runs.length})`}
        </summary>
        <div style={{ display: "grid", gap: 12, marginTop: 10 }}>
          <p className="muted" style={{ fontSize: "0.76rem", margin: 0 }}>
            {status?.disclaimer ??
              "Experimental stress simulation for research only. Conditional loss quantiles and scenario-weighted mixtures are NOT calibrated predictive portfolio VaR and are excluded from automated optimization."}
          </p>

          {activeBook && activeMetric ? (
            <div className="wm-inline-row" style={{ gap: 6 }}>
              <span className="meta-pill">As-of: {activeBook.data_quality.as_of_date}</span>
              <span className="meta-pill">History: {activeBook.data_quality.factor_history_weeks}w</span>
              <span className="meta-pill">Modeled: {fmtPct(activeBook.data_quality.modeled_exposure_pct, 1)}</span>
              <span className="meta-pill">Method: {activeMetric.conditioning.method}</span>
              <span className="meta-pill">LW δ: {activeMetric.conditioning.shrinkage_delta.toFixed(3)}</span>
              <span className="meta-pill">κ: {activeMetric.conditioning.condition_number.toFixed(1)}</span>
              {activeRun ? (
                <span className="meta-pill">
                  Peak batch: {(activeRun.peak_batch_memory_bytes / (1024 * 1024)).toFixed(1)} MiB · Seed {activeRun.seed}
                </span>
              ) : null}
              {activeMetric.methodology_conventions ? (
                <div style={{ width: "100%", fontSize: "0.74rem", marginTop: 4 }} className="muted">
                  <strong>{isJa ? "計算規約:" : "Methodology:"}</strong>{" "}
                  {activeMetric.methodology_conventions.loss_sign} · {activeMetric.methodology_conventions.quantile_convention} ·{" "}
                  Tail N(95/99)={activeMetric.methodology_conventions.tail_sample_size_95}/{activeMetric.methodology_conventions.tail_sample_size_99} ·{" "}
                  {activeMetric.methodology_conventions.se_method}
                </div>
              ) : null}
            </div>
          ) : null}

          {historyError ? (
            <div className="wm-alert" role="alert">
              <strong>
                {isJa ? "保存済み実行履歴の取得に失敗しました" : "Saved run history is currently unavailable"}
              </strong>
              <p className="muted" style={{ margin: "4px 0 6px", fontSize: "0.78rem" }}>
                {historyError}
              </p>
              <button type="button" className="ghost-button" onClick={() => void loadReadOnlyState()}>
                {isJa ? "再試行" : "Retry history"}
              </button>
            </div>
          ) : null}

          {damagedRuns.length > 0 ? (
            <div className="wm-alert" role="status">
              <strong>
                !{" "}
                {isJa
                  ? `${damagedRuns.length}件の破損/精度低下レコードを隔離しました（他の履歴は正常に利用可能）`
                  : `${damagedRuns.length} damaged legacy history record(s) isolated (valid history remains usable)`}
              </strong>
              <div style={{ fontSize: "0.76rem", marginTop: 4 }}>
                {damagedRuns.slice(0, 5).map((d) => (
                  <div key={d.id} className="muted">
                    • <code>{d.id}</code> ({d.market_as_of_date ?? "n/a"}): {d.error}
                    {d.unrecoverable_fields.length > 0
                      ? ` [${d.unrecoverable_fields.join(", ")}]`
                      : ""}
                  </div>
                ))}
              </div>
              <div className="wm-inline-row" style={{ marginTop: 6 }}>
                <button
                  type="button"
                  className="ghost-button"
                  disabled={busyAction !== null}
                  onClick={async () => {
                    setBusyAction("repair");
                    try {
                      const rep = await repairPredictiveStressRuns(true);
                      setRepairReport(rep);
                    } catch (exc) {
                      setError(exc instanceof Error ? exc.message : "Repair preview failed.");
                    } finally {
                      setBusyAction(null);
                    }
                  }}
                >
                  {isJa ? "修復ドライラン" : "Preview repair"}
                </button>
                <button
                  type="button"
                  className="ghost-button"
                  disabled={busyAction !== null}
                  onClick={async () => {
                    setBusyAction("repair");
                    try {
                      const rep = await repairPredictiveStressRuns(false);
                      setRepairReport(rep);
                      await loadReadOnlyState();
                    } catch (exc) {
                      setError(exc instanceof Error ? exc.message : "Repair failed.");
                    } finally {
                      setBusyAction(null);
                    }
                  }}
                >
                  {isJa ? "修復を適用（バックアップ付）" : "Apply repair (with backup)"}
                </button>
                {repairReport?.backup_id ? (
                  <button
                    type="button"
                    className="ghost-button"
                    disabled={busyAction !== null}
                    onClick={async () => {
                      if (!repairReport?.backup_id) return;
                      setBusyAction("repair");
                      try {
                        await revertPredictiveStressRepair(repairReport.backup_id);
                        setRepairReport(null);
                        await loadReadOnlyState();
                      } catch (exc) {
                        setError(exc instanceof Error ? exc.message : "Revert failed.");
                      } finally {
                        setBusyAction(null);
                      }
                    }}
                  >
                    {isJa ? "修復を元に戻す" : "Revert repair"}
                  </button>
                ) : null}
              </div>
              {repairReport ? (
                <p className="muted" style={{ fontSize: "0.75rem", margin: "6px 0 0" }}>
                  Scanned {repairReport.total_scanned} · Clean {repairReport.already_clean_count} ·
                  Lossless repaired {repairReport.repaired_lossless_count} · Quarantined{" "}
                  {repairReport.quarantined_unrecoverable_count}
                  {repairReport.backup_id ? ` · Backup ${repairReport.backup_id}` : ""}
                </p>
              ) : null}
            </div>
          ) : null}

          {activeRun?.exact_replay_available === false ? (
            <div className="wm-alert" role="status">
              <strong>
                {isJa
                  ? "完全再現シードが欠損した旧実行レコードです（再リプレイ不可）"
                  : "Legacy run with lossy seed — exact representative-path replay unavailable"}
              </strong>
              {(activeRun.integrity_warnings ?? []).map((w, i) => (
                <div key={i} className="muted" style={{ fontSize: "0.76rem" }}>
                  • {w}
                </div>
              ))}
            </div>
          ) : null}

          {runs.length > 0 ? (
            <div>
              <strong style={{ fontSize: "0.78rem", display: "block", marginBottom: 6 }}>
                {isJa ? "過去のシミュレーション ($0 読込)" : "Saved Simulation Runs ($0 Read)"}
              </strong>
              <div className="wm-inline-row" style={{ gap: 6 }}>
                {runs.slice(0, 8).map((r) => {
                  const bName = r.books[0]?.book_name ?? "Book";
                  const scCount = r.books[0]?.conditional_scenarios.length ?? 0;
                  return (
                    <button
                      key={r.id}
                      type="button"
                      className={`wm-tab${activeRun?.id === r.id ? " is-active" : ""}`}
                      onClick={() => {
                        setActiveRun(r);
                        setActiveBookIdx(0);
                        setActiveMetricKey(r.books[0]?.conditional_scenarios[0]?.scenario_id ?? "baseline");
                      }}
                    >
                      {bName} · {scCount > 0 ? `${scCount} AI scenarios` : "Baseline"} · {r.market_as_of_date} ({r.settings.num_paths / 1000}k)
                      {r.exact_replay_available === false ? " [no exact replay]" : ""}
                    </button>
                  );
                })}
              </div>
            </div>
          ) : !historyError ? (
            <p className="muted" style={{ fontSize: "0.76rem", margin: 0 }}>
              {isJa ? "保存済みのシミュレーション履歴はまだありません。" : "No past simulation runs saved yet."}
            </p>
          ) : null}

          {forecasts ? (
            <div>
              <strong style={{ fontSize: "0.78rem", display: "block", marginBottom: 4 }}>
                {isJa ? "ウォークフォワード検証台帳" : "Walk-Forward Forecast Validation Ledger"}
              </strong>
              <p className="muted" style={{ fontSize: "0.75rem", margin: "0 0 6px" }}>
                {forecasts.summary.status_message} · Calibration gate:{" "}
                <strong>{forecasts.summary.calibration_gate_passed ? "PASS" : "NOT MET"}</strong>
              </p>
              {forecasts.forecasts.length > 0 ? (
                <TableScroll>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Forecast → Target</th>
                        <th>Book</th>
                        <th className="num">VaR95 / VaR99</th>
                        <th className="num">Realized 1W Loss</th>
                        <th>Record (%)</th>
                      </tr>
                    </thead>
                    <tbody>
                      {forecasts.forecasts.slice(0, 10).map((f) => (
                        <tr key={f.id}>
                          <td><code>{f.forecast_date} → {f.target_end_date}</code></td>
                          <td>{f.book_name}</td>
                          <td className="num">{fmtPct(f.baseline_var_95_pct, 2)} / {fmtPct(f.baseline_var_99_pct, 2)}</td>
                          <td className="num">
                            {f.realized_loss_pct != null ? (
                              <strong className={f.breach_99 ? "down" : ""}>
                                {fmtPct(f.realized_loss_pct, 2)}
                                {f.breach_99 ? " [99% BREACH]" : f.breach_95 ? " [95% BREACH]" : ""}
                              </strong>
                            ) : (
                              "Pending"
                            )}
                          </td>
                          <td>
                            <div className="wm-inline-row">
                              <input
                                type="number"
                                step="0.1"
                                style={{ width: 68 }}
                                placeholder="3.2"
                                value={outcomeInputs[f.id] ?? ""}
                                onChange={(e) => setOutcomeInputs((p) => ({ ...p, [f.id]: e.target.value }))}
                              />
                              <button
                                type="button"
                                className="ghost-button"
                                disabled={busyAction !== null || !(outcomeInputs[f.id] ?? "").trim()}
                                onClick={() => void handleRecordOutcome(f.id)}
                              >
                                Save
                              </button>
                            </div>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </TableScroll>
              ) : null}
            </div>
          ) : null}
        </div>
      </details>
    </div>
  );
}

function LossDistributionSvg({
  metric,
  baseline,
  currency
}: {
  metric: DistributionRiskMetrics;
  baseline: DistributionRiskMetrics;
  currency: string;
}) {
  const bins = metric.histogram;
  const W = 480;
  const H = 224;
  const pad = { l: 42, r: 22, t: 30, b: 38 };
  const minX = Math.min(...bins.map((b) => b.bin_start_pct), baseline.var_95_pct);
  const maxX = Math.max(...bins.map((b) => b.bin_end_pct), metric.es_99_pct, baseline.es_99_pct);
  const spanX = Math.max(0.01, maxX - minX);
  const maxP = Math.max(0.01, ...bins.map((b) => b.probability));

  const sx = scaleLinear().domain([minX - spanX * 0.04, maxX + spanX * 0.08]).range([pad.l, W - pad.r]);
  const sy = scaleLinear().domain([0, maxP * 1.15]).range([H - pad.b, pad.t]);
  const ticks = sx.ticks(5);
  const showBaseRef = metric.metric_kind !== "fhs_baseline";
  const x95 = sx(metric.var_95_pct);
  const x99 = sx(metric.var_99_pct);
  const xEs99 = sx(metric.es_99_pct);
  const es99Overlap = Math.abs(xEs99 - x95) < 58;

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={`Loss distribution for ${metric.label}`}>
      <line x1={pad.l} y1={H - pad.b} x2={W - pad.r} y2={H - pad.b} stroke="var(--line-strong)" />
      {ticks.map((tk) => (
        <g key={tk}>
          <line x1={sx(tk)} y1={H - pad.b} x2={sx(tk)} y2={H - pad.b + 4} stroke="var(--line-strong)" />
          <text x={sx(tk)} y={H - pad.b + 15} fontSize={8.5} fill="var(--muted)" textAnchor="middle">
            {fmtPct(tk, 0)}
          </text>
        </g>
      ))}
      {bins.map((b, i) => {
        const x1 = sx(b.bin_start_pct);
        const x2 = sx(b.bin_end_pct);
        const y = sy(b.probability);
        const h = Math.max(0, H - pad.b - y);
        const isTail = b.bin_start_pct >= metric.var_99_pct;
        return (
          <rect
            key={i}
            x={x1}
            y={y}
            width={Math.max(1, x2 - x1 - 1)}
            height={h}
            fill={isTail ? "var(--down)" : "var(--accent-soft)"}
            stroke={isTail ? "var(--down)" : "var(--accent)"}
            strokeWidth={0.6}
          >
            <title>
              Loss {fmtPct(b.bin_start_pct, 1)} to {fmtPct(b.bin_end_pct, 1)} (
              {fmtMoney(b.bin_start_reporting, currency, true)}): {(b.probability * 100).toFixed(2)}%
            </title>
          </rect>
        );
      })}
      {showBaseRef ? (
        <line
          x1={sx(baseline.es_99_pct)}
          y1={pad.t}
          x2={sx(baseline.es_99_pct)}
          y2={H - pad.b}
          stroke="var(--muted)"
          strokeDasharray="2 3"
          strokeWidth={1.1}
        />
      ) : null}
      <line x1={x95} y1={pad.t} x2={x95} y2={H - pad.b} stroke="var(--warn)" strokeDasharray="3 3" strokeWidth={1.3} />
      <text x={x95} y={13} fontSize={8.5} fill="var(--warn)" textAnchor="middle">
        VaR95 {fmtPct(metric.var_95_pct, 1)}
      </text>
      <line x1={x99} y1={pad.t} x2={x99} y2={H - pad.b} stroke="var(--accent-2)" strokeDasharray="2 2" strokeWidth={1.2} />
      <line x1={xEs99} y1={pad.t} x2={xEs99} y2={H - pad.b} stroke="var(--down)" strokeWidth={1.7} />
      <text
        x={Math.min(W - pad.r - 4, Math.max(pad.l + 24, xEs99))}
        y={es99Overlap ? 24 : 13}
        fontSize={8.5}
        fontWeight={600}
        fill="var(--down)"
        textAnchor="middle"
      >
        ES99 {fmtPct(metric.es_99_pct, 1)}
      </text>
      <text x={W / 2} y={H - 5} fontSize={9.5} fill="var(--muted)" textAnchor="middle">
        1-Week Portfolio Loss (% of NAV, positive = loss)
      </text>
    </svg>
  );
}

function ScenarioTailComparisonSvg({
  metrics,
  activeKey,
  currency,
  onSelect
}: {
  metrics: DistributionRiskMetrics[];
  activeKey: string;
  currency: string;
  onSelect: (key: string) => void;
}) {
  const W = 680;
  const rowH = 34;
  const pad = { l: 175, r: 120, t: 22, b: 12 };
  const H = pad.t + metrics.length * rowH + pad.b;
  const maxPct = Math.max(0.05, ...metrics.map((m) => Math.max(m.es_99_pct, m.var_95_pct))) * 1.1;
  const sx = scaleLinear().domain([0, maxPct]).range([pad.l, W - pad.r]);

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Baseline vs Conditional Stress VaR95 and ES99">
      <rect x={pad.l} y={6} width={10} height={7} rx={2} fill="var(--warn)" opacity={0.85} />
      <text x={pad.l + 14} y={13} fontSize={9} fill="var(--muted)">1W VaR 95%</text>
      <rect x={pad.l + 90} y={6} width={10} height={7} rx={2} fill="var(--down)" opacity={0.85} />
      <text x={pad.l + 104} y={13} fontSize={9} fill="var(--muted)">1W ES 99% (Worst 1% Tail Mean)</text>
      {metrics.map((m, idx) => {
        const mKey =
          m.metric_kind === "scenario_weighted_stress_result"
            ? "weighted_mixture"
            : (m.scenario_id ?? "baseline");
        const selected = activeKey === mKey;
        const y = pad.t + idx * rowH;
        const w95 = Math.max(2, sx(Math.max(0, m.var_95_pct)) - pad.l);
        const wEs = Math.max(2, sx(Math.max(0, m.es_99_pct)) - pad.l);
        const shortLbl = m.label.length > 26 ? `${m.label.slice(0, 25)}…` : m.label;
        return (
          <g key={mKey} style={{ cursor: "pointer" }} onClick={() => onSelect(mKey)}>
            {selected ? <rect x={4} y={y - 2} width={W - 8} height={rowH - 2} rx={5} fill="var(--accent-soft)" /> : null}
            <text x={pad.l - 8} y={y + 15} fontSize={10} fontWeight={selected ? 600 : 400} fill="var(--text)" textAnchor="end">
              {shortLbl}
            </text>
            <rect x={pad.l} y={y + 3} width={w95} height={9} rx={2} fill="var(--warn)" opacity={0.82}>
              <title>{m.label} VaR95: {fmtMoney(m.var_95_reporting, currency)} ({fmtPct(m.var_95_pct, 2)})</title>
            </rect>
            <rect x={pad.l} y={y + 14} width={wEs} height={11} rx={2} fill="var(--down)" opacity={0.85}>
              <title>{m.label} ES99: {fmtMoney(m.es_99_reporting, currency)} ({fmtPct(m.es_99_pct, 2)})</title>
            </rect>
            <text x={pad.l + wEs + 6} y={y + 23} fontSize={9.5} fontWeight={600} fill="var(--down)">
              {fmtMoney(m.es_99_reporting, currency, true)} ({fmtPct(m.es_99_pct, 1)})
            </text>
          </g>
        );
      })}
    </svg>
  );
}

function TailRiskComparisonSvg({
  title,
  rows,
  currency
}: {
  title: string;
  rows: Array<{ id: string; label: string; capitalPct: number; tailSharePct: number; lossAmt: number }>;
  currency: string;
}) {
  const W = 680;
  const rowH = 26;
  const pad = { l: 118, r: 155, t: 24, b: 8 };
  const H = pad.t + rows.length * rowH + pad.b;
  const maxPct = Math.max(0.15, ...rows.map((r) => Math.max(Math.abs(r.capitalPct), Math.abs(r.tailSharePct)))) * 1.1;
  const sx = scaleLinear().domain([0, maxPct]).range([pad.l, W - pad.r]);

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label={title}>
      <text x={10} y={14} fontSize={9.5} fontWeight={600} fill="var(--text-2)">{title}</text>
      <rect x={W - 152} y={7} width={9} height={7} rx={2} fill="var(--muted)" opacity={0.55} />
      <text x={W - 139} y={14} fontSize={8.5} fill="var(--muted)">Cap Wt</text>
      <rect x={W - 88} y={7} width={9} height={7} rx={2} fill="var(--down)" opacity={0.85} />
      <text x={W - 75} y={14} fontSize={8.5} fill="var(--muted)">ES99 Share</text>
      {rows.map((r, idx) => {
        const y = pad.t + idx * rowH;
        const wCap = Math.max(1, sx(Math.max(0, r.capitalPct)) - pad.l);
        const wTail = Math.max(1, sx(Math.max(0, r.tailSharePct)) - pad.l);
        const ratio = Math.abs(r.capitalPct) > 1e-4 ? r.tailSharePct / Math.abs(r.capitalPct) : null;
        const hot = ratio != null && ratio > 1.25;
        return (
          <g key={r.id}>
            <text x={pad.l - 8} y={y + 15} fontSize={10} fontWeight={500} fill="var(--text)" textAnchor="end">
              {r.label.slice(0, 15)}
            </text>
            <rect x={pad.l} y={y + 3} width={wCap} height={7} rx={2} fill="var(--muted)" opacity={0.48}>
              <title>{r.label} Capital Weight: {fmtPct(r.capitalPct, 1)}</title>
            </rect>
            <rect x={pad.l} y={y + 12} width={wTail} height={9} rx={2} fill={hot ? "var(--down)" : "var(--accent)"} opacity={0.85}>
              <title>{r.label} ES99 Share: {fmtPct(r.tailSharePct, 1)} ({fmtMoney(r.lossAmt, currency)})</title>
            </rect>
            <text x={W - 8} y={y + 16} fontSize={9.5} fill={hot ? "var(--down)" : "var(--text-2)"} fontWeight={hot ? 600 : 400} textAnchor="end">
              {fmtPct(r.tailSharePct, 1)} · {fmtMoney(r.lossAmt, currency, true)}
              {ratio != null ? ` (${ratio.toFixed(1)}×)` : ""}
            </text>
          </g>
        );
      })}
    </svg>
  );
}

function FactorTailBarSvg({
  rows,
  currency
}: {
  rows: Array<{ id: string; label: string; lossAmt: number; sharePct: number; anchored: boolean }>;
  currency: string;
}) {
  const W = 680;
  const rowH = 22;
  const pad = { l: 105, r: 120, t: 10, b: 8 };
  const H = pad.t + rows.length * rowH + pad.b;
  const maxAbs = Math.max(1, ...rows.map((r) => Math.abs(r.lossAmt))) * 1.1;
  const mid = pad.l + (W - pad.l - pad.r) * 0.25;
  const maxRight = W - pad.r - mid;
  const maxLeft = mid - pad.l;

  return (
    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Factor ES99 Tail Loss Decomposition">
      <line x1={mid} y1={pad.t} x2={mid} y2={H - pad.b} stroke="var(--line-strong)" />
      {rows.map((r, idx) => {
        const y = pad.t + idx * rowH;
        const isLoss = r.lossAmt >= 0;
        const barW = isLoss
          ? Math.max(2, (r.lossAmt / maxAbs) * maxRight)
          : Math.max(2, (Math.abs(r.lossAmt) / maxAbs) * maxLeft);
        const x = isLoss ? mid : mid - barW;
        return (
          <g key={r.id}>
            <text x={pad.l - 8} y={y + 14} fontSize={9.5} fill="var(--text)" textAnchor="end">
              {r.label.slice(0, 14)}
            </text>
            <rect
              x={x}
              y={y + 4}
              width={barW}
              height={13}
              rx={2}
              fill={isLoss ? (r.anchored ? "var(--down)" : "var(--accent)") : "var(--up)"}
              opacity={0.82}
            >
              <title>{r.label}: {fmtMoney(r.lossAmt, currency)} ({fmtPct(r.sharePct, 1)} of ES99)</title>
            </rect>
            <text x={W - 8} y={y + 14} fontSize={9.5} fill={isLoss ? "var(--down)" : "var(--up)"} textAnchor="end">
              {fmtMoney(r.lossAmt, currency, true)} ({fmtPct(r.sharePct, 1)})
            </text>
          </g>
        );
      })}
    </svg>
  );
}

function BeforeAfterOverlaySvg({
  comparison,
  currency,
  isJa
}: {
  comparison: import("../predictiveStressApi").BeforeAfterComparison;
  currency: string;
  isJa: boolean;
}) {
  const bBins = comparison.before.histogram;
  const aBins = comparison.after.histogram;
  const W = 640;
  const H = 224;
  const pad = { l: 44, r: 22, t: 32, b: 36 };
  const allBins = [...bBins, ...aBins];
  const minX = Math.min(
    ...allBins.map((b) => b.bin_start_pct),
    comparison.before.var_95_pct,
    comparison.after.var_95_pct
  );
  const maxX = Math.max(
    ...allBins.map((b) => b.bin_end_pct),
    comparison.before.es_99_pct,
    comparison.after.es_99_pct
  );
  const spanX = Math.max(0.01, maxX - minX);
  const maxP = Math.max(0.01, ...allBins.map((b) => b.probability));

  const sx = scaleLinear().domain([minX - spanX * 0.04, maxX + spanX * 0.08]).range([pad.l, W - pad.r]);
  const sy = scaleLinear().domain([0, maxP * 1.18]).range([H - pad.b, pad.t]);
  const ticks = sx.ticks(6);

  const bEs = sx(comparison.before.es_99_pct);
  const aEs = sx(comparison.after.es_99_pct);
  const esClose = Math.abs(bEs - aEs) < 88;

  return (
    <svg
      className="wm-svg"
      viewBox={`0 0 ${W} ${H}`}
      role="img"
      aria-label={isJa ? "変更前後の1週間損失分布比較" : "Matched-axis before vs after 1-week loss distribution overlay"}
    >
      <rect x={pad.l} y={6} width={10} height={8} rx={2} fill="var(--muted)" opacity={0.35} stroke="var(--muted)" />
      <text x={pad.l + 14} y={13} fontSize={9} fill="var(--muted)">
        {isJa ? "変更前 (Before)" : "Baseline / Before"} (ES99 {fmtPct(comparison.before.es_99_pct, 2)})
      </text>
      <rect x={pad.l + 195} y={6} width={10} height={8} rx={2} fill="var(--accent-soft)" stroke="var(--accent)" />
      <text x={pad.l + 209} y={13} fontSize={9} fill="var(--text)">
        {isJa ? "変更後 (After)" : "Proposed / After"} (ES99 {fmtPct(comparison.after.es_99_pct, 2)} · Δ{" "}
        {fmtSignedMoney(comparison.delta_es_99_reporting, currency, true)})
      </text>

      <line x1={pad.l} y1={H - pad.b} x2={W - pad.r} y2={H - pad.b} stroke="var(--line-strong)" />
      {ticks.map((tk) => (
        <g key={tk}>
          <line x1={sx(tk)} y1={H - pad.b} x2={sx(tk)} y2={H - pad.b + 4} stroke="var(--line-strong)" />
          <text x={sx(tk)} y={H - pad.b + 15} fontSize={8.5} fill="var(--muted)" textAnchor="middle">
            {fmtPct(tk, 0)}
          </text>
        </g>
      ))}

      {bBins.map((b, i) => {
        const x1 = sx(b.bin_start_pct);
        const x2 = sx(b.bin_end_pct);
        const y = sy(b.probability);
        return (
          <rect
            key={`b-${i}`}
            x={x1}
            y={y}
            width={Math.max(1, x2 - x1 - 1)}
            height={Math.max(0, H - pad.b - y)}
            fill="var(--muted)"
            opacity={0.28}
            stroke="var(--muted)"
            strokeWidth={0.7}
          >
            <title>
              Before {fmtPct(b.bin_start_pct, 1)}..{fmtPct(b.bin_end_pct, 1)}: {(b.probability * 100).toFixed(2)}%
            </title>
          </rect>
        );
      })}

      {aBins.map((b, i) => {
        const x1 = sx(b.bin_start_pct);
        const x2 = sx(b.bin_end_pct);
        const y = sy(b.probability);
        const inTail = b.bin_start_pct >= comparison.after.var_99_pct;
        return (
          <rect
            key={`a-${i}`}
            x={x1}
            y={y}
            width={Math.max(1, x2 - x1 - 1)}
            height={Math.max(0, H - pad.b - y)}
            fill={inTail ? "var(--down)" : "var(--accent)"}
            opacity={inTail ? 0.55 : 0.35}
            stroke={inTail ? "var(--down)" : "var(--accent)"}
            strokeWidth={0.9}
          >
            <title>
              After {fmtPct(b.bin_start_pct, 1)}..{fmtPct(b.bin_end_pct, 1)}: {(b.probability * 100).toFixed(2)}%
            </title>
          </rect>
        );
      })}

      <line x1={bEs} y1={pad.t} x2={bEs} y2={H - pad.b} stroke="var(--muted)" strokeDasharray="4 3" strokeWidth={1.6} />
      <text x={Math.min(W - pad.r - 12, Math.max(pad.l + 24, bEs))} y={26} fontSize={8.5} fill="var(--muted)" textAnchor="middle">
        Before ES99
      </text>
      <line x1={aEs} y1={pad.t} x2={aEs} y2={H - pad.b} stroke="var(--down)" strokeWidth={1.9} />
      <text
        x={Math.min(W - pad.r - 12, Math.max(pad.l + 24, aEs))}
        y={esClose ? 37 : 26}
        fontSize={8.5}
        fontWeight={700}
        fill="var(--down)"
        textAnchor="middle"
      >
        After ES99
      </text>

      <text x={W / 2} y={H - 5} fontSize={9.5} fill="var(--muted)" textAnchor="middle">
        {isJa
          ? "1週間ポートフォリオ損失 (% NAV, 正値 = 損失) · 同一シードパス比較"
          : "1-Week Portfolio Loss (% of NAV, positive = loss) · Matched Axes on Common Market Paths"}
      </text>
    </svg>
  );
}
