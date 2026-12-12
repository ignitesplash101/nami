/** Strictly admin-only, feature-flagged Predictive Stress Testing Workbench.
 *
 * Guarantees:
 * - Lazy-loaded ONLY when `isAdmin && predictiveStressEnabled` (0 bytes for visitors).
 * - Opening this tab, reading history, or changing holdings NEVER triggers paid AI calls.
 * - Three explicit actions:
 *   1. Run statistical FHS baseline (No AI, $0)
 *   2. Refresh scenario set with Gemini (Paid, pre-dispatch cost estimate shown first) + No-AI fallback
 *   3. Replay saved scenario set on exact seeded paths (No AI, $0)
 * - Uses Kuroshio/Washi CSS design tokens only (zero hardcoded hex/rgba literals).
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
import { useCallback, useEffect, useMemo, useState } from "react";
import { ApiError } from "../api";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  PortfolioGroupRecord,
  SavedPortfolioRecord,
  UnifiedPortfolioSelector
} from "../types";
import { fmtMoney, fmtPct, fmtSignedMoney } from "../wealthFormat";
import {
  deletePredictiveScenarioSet,
  estimatePredictiveStressRefresh,
  getPredictiveStressStatus,
  listPredictiveForecasts,
  listPredictiveScenarioSets,
  listPredictiveStressRuns,
  predictiveRunExportUrl,
  recordPredictiveForecastOutcome,
  refreshPredictiveScenarioSet,
  replayPredictiveStress,
  runPredictiveStressBaseline
} from "../predictiveStressApi";
import type {
  BookSimulationResult,
  DistributionRiskMetrics,
  ForecastsOverviewResponse,
  HypotheticalPositionEdit,
  PredictiveCostEstimate,
  PredictiveScenarioSetRecord,
  PredictiveStressRunRecord,
  PredictiveStressStatus
} from "../predictiveStressApi";

type DriverSubTab = "positions" | "factors" | "currencies" | "tags";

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
  const [forecasts, setForecasts] = useState<ForecastsOverviewResponse | null>(null);
  const [selectedSetId, setSelectedSetId] = useState<string>("");
  const [activeRun, setActiveRun] = useState<PredictiveStressRunRecord | null>(null);
  const [activeBookIdx, setActiveBookIdx] = useState(0);
  const [activeMetricKey, setActiveMetricKey] = useState<string>("baseline");
  const [driverTab, setDriverTab] = useState<DriverSubTab>("positions");

  // Controls
  const [tier, setTier] = useState<"preview" | "detailed">("preview");
  const [seedInput, setSeedInput] = useState("42");
  const [themePrompt, setThemePrompt] = useState(
    "Semiconductor earnings shock combined with sharp yen appreciation and global rates repricing"
  );
  const [allowStaleReplay, setAllowStaleReplay] = useState(false);
  const [customThresholdAmt, setCustomThresholdAmt] = useState("");
  const [selectedExtraBookIds, setSelectedExtraBookIds] = useState<string[]>([]);

  // Optional explicit user scenario weights (judgmental mixture — off by default)
  const [useJudgmentalMixture, setUseJudgmentalMixture] = useState(false);
  const [weightInputs, setWeightInputs] = useState<Record<string, string>>({});

  // Non-destructive Before/After hypothetical edits (never alters saved holdings)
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

  const loadReadOnlyState = useCallback(async () => {
    setError(null);
    try {
      const [st, est, sets, runList, fc] = await Promise.all([
        getPredictiveStressStatus(),
        estimatePredictiveStressRefresh({ horizon_weeks: 1.0 }),
        listPredictiveScenarioSets(25),
        listPredictiveStressRuns(20),
        listPredictiveForecasts(60)
      ]);
      setStatus(st);
      setEstimate(est);
      setScenarioSets(sets);
      setRuns(runList);
      setForecasts(fc);
      setSelectedSetId((prev) => (prev && sets.some((s) => s.id === prev) ? prev : sets[0]?.id ?? ""));
      setActiveRun((prev) => prev ?? runList[0] ?? null);
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Failed to load Predictive Stress state.");
    }
  }, [onForbidden]);

  useEffect(() => {
    void loadReadOnlyState();
  }, [loadReadOnlyState]);

  const selectedSet = useMemo(
    () => scenarioSets.find((s) => s.id === selectedSetId) ?? null,
    [scenarioSets, selectedSetId]
  );

  // Build selected book selectors (primary active selector + any extra checked saved books/groups)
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

  async function handleEstimateRefresh() {
    setBusyAction("estimate");
    setError(null);
    try {
      const est = await estimatePredictiveStressRefresh({
        horizon_weeks: 1.0,
        theme_prompt: themePrompt.trim() || undefined
      });
      setEstimate(est);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Failed to estimate refresh cost.");
    } finally {
      setBusyAction(null);
    }
  }

  async function handleRunBaseline() {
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
      setActiveRun(run);
      setActiveBookIdx(0);
      setActiveMetricKey("baseline");
      setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)].slice(0, 20));
      setNotice(
        isJa
          ? `AI課金ゼロでベースライン計算を完了しました（${run.settings.num_paths.toLocaleString()}パス・${run.runtime_ms}ms）。`
          : `Completed zero-AI FHS baseline (${run.settings.num_paths.toLocaleString()} paths, seed ${run.seed}, ${run.runtime_ms}ms).`
      );
      void listPredictiveForecasts(60).then(setForecasts).catch(() => {});
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Baseline simulation failed.");
    } finally {
      setBusyAction(null);
    }
  }

  async function handleRefreshScenarios(useFallbackNoAi: boolean) {
    setBusyAction(useFallbackNoAi ? "fallback" : "refresh");
    setError(null);
    setNotice(null);
    try {
      const res = await refreshPredictiveScenarioSet({
        horizon_weeks: 1.0,
        theme_prompt: themePrompt.trim() || undefined,
        enable_search: false,
        use_fallback_no_ai: useFallbackNoAi,
        scenario_count_target: 3
      });
      const rec = res.scenario_set;
      setScenarioSets((prev) => [rec, ...prev.filter((s) => s.id !== rec.id)]);
      setSelectedSetId(rec.id);
      setNotice(
        useFallbackNoAi
          ? isJa
            ? `AIなし決定論フォールバックで${rec.scenarios.length}シナリオを作成・保存しました（$0）。`
            : `Saved zero-AI deterministic fallback set (${rec.scenarios.length} coherent scenarios, $0 spend).`
          : isJa
            ? `Geminiで${rec.scenarios.length}シナリオを更新しました（呼出${rec.cost_telemetry.paid_calls}回・推定$${rec.cost_telemetry.estimated_spend_usd.toFixed(4)}・月残高$${rec.cost_telemetry.remaining_monthly_budget_usd.toFixed(2)}）。`
            : `Refreshed ${rec.scenarios.length} validated scenarios (${rec.cost_telemetry.paid_calls} paid call(s), est. $${rec.cost_telemetry.estimated_spend_usd.toFixed(4)}, monthly remaining $${rec.cost_telemetry.remaining_monthly_budget_usd.toFixed(2)}).`
      );
      void loadReadOnlyState();
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Scenario set refresh failed.");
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
      let weightsPayload: Record<string, number> | undefined;
      if (useJudgmentalMixture) {
        weightsPayload = {};
        const bW = Number(weightInputs.baseline ?? "0.6");
        if (Number.isFinite(bW) && bW > 0) weightsPayload.baseline = bW;
        for (const sc of selectedSet.scenarios) {
          const w = Number(weightInputs[sc.scenario_id] ?? "0");
          if (Number.isFinite(w) && w > 0) weightsPayload[sc.scenario_id] = w;
        }
      }
      const thrAmt = Number(customThresholdAmt);
      const run = await replayPredictiveStress({
        scenario_set_id: selectedSet.id,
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
      setActiveRun(run);
      setActiveBookIdx(0);
      setActiveMetricKey(run.books[0]?.conditional_scenarios[0]?.scenario_id ?? "baseline");
      setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)].slice(0, 20));
      setNotice(
        isJa
          ? `保存済みシナリオセットをAI課金ゼロでリプレイしました（seed=${run.seed}・${run.settings.num_paths.toLocaleString()}パス・${run.runtime_ms}ms）。`
          : `Replayed saved set '${selectedSet.id}' with $0 AI spend (seed ${run.seed}, ${run.settings.num_paths.toLocaleString()} paths, ${run.runtime_ms}ms).`
      );
      void listPredictiveForecasts(60).then(setForecasts).catch(() => {});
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

  const ccy = activeBook?.reporting_currency ?? currency;

  return (
    <div className="ps-workbench">
      {/* Experimental & Anti-Optimization Guard Banner */}
      <div className="result-card ps-banner" role="note">
        <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "flex-start" }}>
          <div>
            <strong>
              <ShieldAlert size={15} style={{ verticalAlign: "middle", marginRight: 6 }} />
              {isJa
                ? "実験的機能：予測ストレステスト（1週間 FHS + 条件付きモンテカルロ）"
                : "Experimental: Predictive Stress Testing (1W FHS + Conditional Monte Carlo)"}
            </strong>
            <p className="muted" style={{ margin: "4px 0 0", fontSize: "0.8rem" }}>
              {status?.disclaimer ??
                "Conditional loss quantiles and scenario-weighted mixtures are NOT calibrated predictive portfolio VaR and are excluded from automated optimization."}
            </p>
          </div>
          {status ? (
            <div className="ps-budget-pills">
              <span className="meta-pill">
                {isJa ? "月次予算残" : "Monthly budget"}:{" "}
                <strong>${status.monthly_remaining_usd.toFixed(2)}</strong> / ${status.monthly_cap_usd.toFixed(2)}
              </span>
              <span className="meta-pill">
                {isJa ? "1回上限" : "Refresh cap"}: ${status.max_refresh_usd.toFixed(2)} · Max {status.max_attempts_per_refresh} tries
              </span>
              <span className="meta-pill">
                {isJa ? "検索課金" : "Paid search"}: {status.search_allowed ? "Opt-in" : "OFF"}
              </span>
            </div>
          ) : null}
        </div>
      </div>

      {error ? <p className="down" role="alert">{error}</p> : null}
      {notice ? <p className="up" role="status">{notice}</p> : null}

      {/* Active Target Book Context Bar */}
      {activeScopeLabel ? (
        <div className="wm-mtm-bar" style={{ marginBottom: 0 }}>
          <span>
            {isJa ? "対象ブック" : "Active target"}: <strong>{activeScopeLabel}</strong>
          </span>
          {activeMtmNav != null && activeMtmNav > 0 ? (
            <span>
              {isJa ? "ライブMTM純資産" : "Live MTM NAV"}:{" "}
              <strong>{fmtMoney(activeMtmNav, currency)}</strong>
            </span>
          ) : null}
          <span className="meta-pill">{currency}</span>
          <span className="muted" style={{ fontSize: "0.76rem" }}>
            {isJa
              ? "サイドバーから保存済みポートフォリオ・グループを切替可能"
              : "Switch saved portfolios or groups anytime from the sidebar"}
          </span>
        </div>
      ) : null}

      {/* 3 Explicit Separated Actions */}
      <div className="ps-actions-grid">
        {/* Action 1: Statistical Baseline (No AI) */}
        <section className="result-card">
          <div>
            <div className="ps-step-head">
              <h4 style={{ margin: 0 }}>1. {isJa ? "統計ベースライン (FHS VaR)" : "Statistical Baseline (FHS VaR)"}</h4>
              <span className="ps-step-badge">$0 · No AI</span>
            </div>
            <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
              {isJa
                ? "同期標準化リターンを現在ボラティリティへリスケールした1週間FHSモンテカルロ。"
                : "1-week Filtered Historical Simulation using synchronized EWMA-rescaled returns. Zero Gemini calls."}
            </p>
            <div className="wm-form-grid">
              <label style={{ gridColumn: "1 / -1" }}>
                <span>{isJa ? "パス数" : "Path tier"}</span>
                <select value={tier} onChange={(e) => setTier(e.target.value as "preview" | "detailed")}>
                  <option value="preview">Preview — 10,000 paths</option>
                  <option value="detailed">Detailed — 100,000 paths</option>
                </select>
              </label>
              <label>
                <span>{isJa ? "乱数シード" : "Seed"}</span>
                <input
                  type="number"
                  min={0}
                  value={seedInput}
                  onChange={(e) => setSeedInput(e.target.value)}
                />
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
            </div>
          </div>
          <button
            type="button"
            className="primary-button"
            disabled={busyAction !== null}
            onClick={() => void handleRunBaseline()}
          >
            <Play size={14} />{" "}
            {busyAction === "baseline"
              ? "…"
              : isJa
                ? "ベースライン実行 ($0)"
                : "Run FHS Baseline ($0)"}
          </button>
        </section>

        {/* Action 2: Explicit Gemini Scenario Refresh (with pre-dispatch cost estimate + No-AI fallback) */}
        <section className="result-card">
          <div>
            <div className="ps-step-head">
              <h4 style={{ margin: 0 }}>2. {isJa ? "マクロシナリオ更新" : "Refresh Macro Scenario Set"}</h4>
              <span className="ps-step-badge">Paid AI / $0 Fallback</span>
            </div>
            <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
              {isJa
                ? "保有銘柄・数量・個人情報は一切送信せず、共有市場スナップショットから1回のGemini呼出で複数シナリオを生成します。"
                : "One shared market snapshot → one Gemini request proposing coherent multi-factor shocks. Zero holdings, quantities, or PII sent."}
            </p>
            <textarea
              rows={2}
              style={{ width: "100%", marginBottom: 8 }}
              value={themePrompt}
              onChange={(e) => setThemePrompt(e.target.value)}
              placeholder="Macro theme (no holdings or personal data)..."
            />
            {estimate ? (
              <div className="ps-estimate-box">
                <span>
                  Est. input <strong>{estimate.estimated_input_tokens.toLocaleString()}</strong> tok · Max out+think{" "}
                  <strong>{estimate.max_output_tokens.toLocaleString()}</strong> tok
                </span>
                <span>
                  Per attempt: <strong>${estimate.estimated_cost_per_attempt_usd.toFixed(4)}</strong> · Worst-case (
                  {estimate.max_attempts}×): <strong>${estimate.worst_case_refresh_cost_usd.toFixed(4)}</strong> (cap $
                  {estimate.per_refresh_cap_usd.toFixed(2)})
                </span>
                {estimate.blocking_reason ? (
                  <span className="down">{estimate.blocking_reason}</span>
                ) : null}
              </div>
            ) : null}
          </div>
          <div className="wm-inline-row" style={{ marginTop: 8 }}>
            <button
              type="button"
              className="ghost-button"
              disabled={busyAction !== null}
              onClick={() => void handleEstimateRefresh()}
            >
              <RefreshCw size={13} /> {isJa ? "コスト見積" : "Re-estimate"}
            </button>
            <button
              type="button"
              className="primary-button"
              disabled={busyAction !== null || (estimate != null && !estimate.can_dispatch)}
              onClick={() => void handleRefreshScenarios(false)}
            >
              <Sparkles size={14} />{" "}
              {busyAction === "refresh"
                ? "…"
                : isJa
                  ? "Geminiで更新 (有料)"
                  : "Refresh with Gemini (Paid)"}
            </button>
            <button
              type="button"
              className="ghost-button"
              disabled={busyAction !== null}
              onClick={() => void handleRefreshScenarios(true)}
            >
              {busyAction === "fallback"
                ? "…"
                : isJa
                  ? "AIなしフォールバック ($0)"
                  : "No-AI Fallback ($0)"}
            </button>
          </div>
        </section>

        {/* Action 3: Replay Saved Scenario Set (No AI) */}
        <section className="result-card">
          <div>
            <div className="ps-step-head">
              <h4 style={{ margin: 0 }}>3. {isJa ? "保存済みセットをリプレイ" : "Replay Saved Scenario Set"}</h4>
              <span className="ps-step-badge">$0 · Seeded Replay</span>
            </div>
            <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
              {isJa
                ? "同一シードのパスを別の保有構成・複数ブック・仮想取引前後にAI課金ゼロで再実行します。"
                : "Rerun identical seeded paths on different books or proposed edits with zero AI spend."}
            </p>
            <label style={{ display: "block", marginBottom: 8 }}>
              <span>{isJa ? "保存済みシナリオセット" : "Saved scenario set"}</span>
              <select
                style={{ width: "100%" }}
                value={selectedSetId}
                onChange={(e) => setSelectedSetId(e.target.value)}
              >
                {scenarioSets.length === 0 ? (
                  <option value="">{isJa ? "（未保存 — 上で作成）" : "(None saved — refresh or use fallback)"}</option>
                ) : (
                  scenarioSets.map((s) => (
                    <option key={s.id} value={s.id}>
                      {s.market_as_of_date} · {s.scenarios.length} scenarios ·{" "}
                      {s.source === "gemini" ? "Gemini" : "No-AI"} {s.is_stale ? " [STALE]" : ""}
                    </option>
                  ))
                )}
              </select>
            </label>
            {selectedSet?.is_stale ? (
              <p className="down" style={{ fontSize: "0.76rem", margin: "4px 0" }}>
                <AlertTriangle size={12} style={{ verticalAlign: "middle", marginRight: 4 }} />
                {selectedSet.stale_reason}
              </p>
            ) : null}
            <div className="wm-inline-row" style={{ marginBottom: 8 }}>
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
                {isJa ? "手動ウェイト混合（未校正）" : "Specify judgmental weights"}
              </label>
            </div>
            {useJudgmentalMixture && selectedSet ? (
              <div className="ps-weights-box">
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
                        onChange={(e) =>
                          setWeightInputs((p) => ({ ...p, [sc.scenario_id]: e.target.value }))
                        }
                      />
                    </label>
                  ))}
                </div>
              </div>
            ) : null}
          </div>
          <div className="wm-inline-row" style={{ marginTop: 8 }}>
            <button
              type="button"
              className="primary-button"
              disabled={busyAction !== null || !selectedSet}
              onClick={() => void handleReplaySavedSet()}
            >
              <Repeat size={14} />{" "}
              {busyAction === "replay"
                ? "…"
                : isJa
                  ? "保存セットをリプレイ ($0)"
                  : "Replay Saved Set ($0)"}
            </button>
            {selectedSet ? (
              <button
                type="button"
                className="ghost-button"
                disabled={busyAction !== null}
                onClick={() =>
                  void deletePredictiveScenarioSet(selectedSet.id).then(() => loadReadOnlyState())
                }
                aria-label="Delete saved scenario set"
              >
                <Trash2 size={13} />
              </button>
            ) : null}
          </div>
        </section>
      </div>

      {/* Selected Scenario Set Shock Preview */}
      {selectedSet && selectedSet.scenarios.length > 0 ? (
        <section className="result-card">
          <div className="wm-inline-row" style={{ justifyContent: "space-between" }}>
            <strong style={{ fontSize: "0.86rem" }}>
              {isJa ? "選択中のシナリオセット内訳" : "Selected Scenario Set Preview"} ·{" "}
              <code>{selectedSet.market_as_of_date}</code> ({selectedSet.source === "gemini" ? "Gemini" : "No-AI Fallback"})
            </strong>
            <span className="meta-pill">
              {selectedSet.scenarios.length} {isJa ? "シナリオ" : "scenarios"} · {selectedSet.horizon_weeks}W
            </span>
          </div>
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
                <div className="wm-inline-row" style={{ gap: 4, marginTop: 2 }}>
                  {sc.factor_shocks.slice(0, 6).map((fs) => (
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
            ))}
          </div>
        </section>
      ) : null}

      {/* Multi-Book Selection + Non-Destructive Hypothetical Position Edits */}
      <div className="wm-grid-2" style={{ marginTop: 12 }}>
        <section className="result-card">
          <h4>{isJa ? "追加比較ブック（同一パスで個別評価）" : "Additional Books (Shared Paths, Evaluated Separately)"}</h4>
          <p className="muted" style={{ fontSize: "0.76rem", marginTop: 0 }}>
            {isJa
              ? "統合グループとその構成ブックは二重加算せず個別に評価します。"
              : "Every selected book is revalued separately on identical market paths; consolidated books are never double-summed with components."}
          </p>
          <div className="wm-inline-row" style={{ flexWrap: "wrap", gap: 6 }}>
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
                  />{" "}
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
                    />{" "}
                    {p.name}
                  </label>
                );
              })}
          </div>
        </section>

        <section className="result-card">
          <h4>{isJa ? "仮想ポジション変更（保存保有は非変更）" : "Proposed Position Change (Before vs. After · Non-Destructive)"}</h4>
          <div className="wm-form-grid">
            <label style={{ gridColumn: "1 / -1" }}>
              <span>Action</span>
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
            </label>
            <label>
              <span>Ticker</span>
              <input value={editTicker} onChange={(e) => setEditTicker(e.target.value)} />
            </label>
            <label>
              <span>Value</span>
              <input type="number" step="any" value={editAmount} onChange={(e) => setEditAmount(e.target.value)} />
            </label>
            <label>
              <span>CCY</span>
              <input value={editCurrency} onChange={(e) => setEditCurrency(e.target.value.toUpperCase())} />
            </label>
            <div style={{ display: "flex", alignItems: "flex-end" }}>
              <button type="button" className="ghost-button" onClick={handleAddEdit}>
                <Plus size={13} /> Add
              </button>
            </div>
          </div>
          {edits.length > 0 ? (
            <div className="wm-inline-row" style={{ marginTop: 6, flexWrap: "wrap" }}>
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
                    style={{ padding: "0 4px", minHeight: 20 }}
                    onClick={() => setEdits((prev) => prev.filter((_, i) => i !== idx))}
                    aria-label="Remove hypothetical edit"
                  >
                    ×
                  </button>
                </span>
              ))}
            </div>
          ) : null}
        </section>
      </div>

      {/* Active Run Results */}
      {activeRun && activeBook && activeMetric ? (
        <div style={{ marginTop: 14 }}>
          {/* Run Provenance & Exports */}
          <div className="result-card" style={{ marginBottom: 12 }}>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", flexWrap: "wrap" }}>
              <div>
                <strong>
                  {isJa ? "実行結果" : "Simulation Run"} <code>{activeRun.id}</code>
                </strong>{" "}
                <span className="meta-pill">Seed: {activeRun.seed}</span>{" "}
                <span className="meta-pill">{activeRun.settings.num_paths.toLocaleString()} paths</span>{" "}
                <span className="meta-pill">{activeRun.sampler_version}</span>{" "}
                <span className="meta-pill">Paid AI calls: {activeRun.paid_calls}</span>{" "}
                <span className="meta-pill">{activeRun.runtime_ms}ms</span>{" "}
                <span className="meta-pill">
                  Peak batch: {(activeRun.peak_batch_memory_bytes / (1024 * 1024)).toFixed(1)} MiB
                </span>
              </div>
              <div className="wm-inline-row">
                <a
                  className="ghost-button"
                  href={predictiveRunExportUrl(activeRun.id, "csv")}
                  download
                >
                  <Download size={13} /> CSV
                </a>
                <a
                  className="ghost-button"
                  href={predictiveRunExportUrl(activeRun.id, "json")}
                  download
                >
                  <Download size={13} /> JSON
                </a>
              </div>
            </div>
            {activeRun.books_overlap && activeRun.overlap_warning ? (
              <p className="down" style={{ fontSize: "0.78rem", margin: "8px 0 0" }}>
                <AlertTriangle size={13} style={{ verticalAlign: "middle", marginRight: 4 }} />
                {activeRun.overlap_warning}
              </p>
            ) : null}
            {activeRun.books.length > 1 ? (
              <div className="wm-inline-row" style={{ marginTop: 8 }}>
                {activeRun.books.map((b, idx) => (
                  <button
                    key={`${b.book_id}-${idx}`}
                    type="button"
                    className={`wm-tab${idx === activeBookIdx ? " is-active" : ""}`}
                    onClick={() => setActiveBookIdx(idx)}
                  >
                    {b.book_name} ({fmtMoney(b.nav_reporting, b.reporting_currency, true)})
                  </button>
                ))}
              </div>
            ) : null}
          </div>

          {/* Executive 4-Card Hero VaR / ES KPI Strip */}
          <div className="wm-strip">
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

          {/* Baseline vs Conditional Loss Quantiles & Tail Means Table + Comparison Chart */}
          <div className="result-card" style={{ marginBottom: 12 }}>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
              <h4 style={{ margin: 0 }}>
                {isJa
                  ? `ベースライン VaR/ES と条件付きストレス損失比較 — ${activeBook.book_name}`
                  : `Baseline VaR/ES vs. Conditional Stress Loss Quantiles — ${activeBook.book_name}`}
              </h4>
              <span className="muted" style={{ fontSize: "0.75rem" }}>
                {isJa ? "行またはバーをクリックして分布・寄与を切替" : "Click any row or bar to inspect distribution & tail drivers"}
              </span>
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
                    <th>{isJa ? "区分" : "Classification"}</th>
                    <th className="num">95% Q / VaR</th>
                    <th className="num">95% Tail Mean (ES)</th>
                    <th className="num">99% Q / VaR</th>
                    <th className="num">99% Tail Mean (ES)</th>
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
                        <td>
                          <strong>{m.label}</strong>
                        </td>
                        <td>
                          <span className="meta-pill">
                            {m.metric_kind === "fhs_baseline"
                              ? "FHS Baseline VaR"
                              : m.metric_kind === "scenario_weighted_stress_result"
                                ? "Weighted Stress (Uncalibrated)"
                                : "Conditional Stress (Not VaR)"}
                          </span>
                        </td>
                        <td className="num down">
                          {fmtMoney(m.var_95_reporting, ccy)} ({fmtPct(m.var_95_pct, 1)})
                        </td>
                        <td className="num down">
                          {fmtMoney(m.es_95_reporting, ccy)} ({fmtPct(m.es_95_pct, 1)})
                        </td>
                        <td className="num down">
                          <strong>{fmtMoney(m.var_99_reporting, ccy)}</strong> ({fmtPct(m.var_99_pct, 1)})
                        </td>
                        <td className="num down">
                          <strong>{fmtMoney(m.es_99_reporting, ccy)}</strong> ({fmtPct(m.es_99_pct, 1)})
                        </td>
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
            {activeMetric.calibration_notice ? (
              <p className="muted" style={{ fontSize: "0.76rem", marginTop: 8 }}>
                {activeMetric.calibration_notice}
              </p>
            ) : null}
          </div>

          {/* Loss Distribution Histogram + Threshold Breaches */}
          <div className="wm-grid-2" style={{ marginBottom: 12 }}>
            <section className="result-card">
              <h4>
                {isJa ? "損失分布ヒストグラム" : "Loss Distribution"} — {activeMetric.label}
              </h4>
              {activeMetric.histogram.length > 0 ? (
                <LossDistributionSvg
                  metric={activeMetric}
                  baseline={activeBook.baseline}
                  currency={ccy}
                />
              ) : null}
              <div className="wm-inline-row" style={{ marginTop: 8, flexWrap: "wrap", gap: 6 }}>
                {activeMetric.threshold_breaches.map((tb, idx) => (
                  <span key={idx} className="meta-pill">
                    Loss ≥ {fmtPct(tb.threshold_loss_pct, 1)} ({fmtMoney(tb.threshold_loss_reporting, ccy, true)}):{" "}
                    <strong>{fmtPct(tb.breach_rate, 2)}</strong> (±{fmtPct(tb.standard_error, 2)})
                  </span>
                ))}
              </div>
            </section>

            {/* Representative Replayable Tail Path */}
            <section className="result-card">
              <h4>{isJa ? "代表テールパス（再現可能）" : "Replayable Representative Tail Path (~99.5th pct)"}</h4>
              <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
                Path #{activeMetric.representative_tail_path.path_index} · Rank{" "}
                {(activeMetric.representative_tail_path.percentile_rank * 100).toFixed(2)}% · Seed{" "}
                <code>{activeMetric.representative_tail_path.seed}</code> · Loss{" "}
                <strong className="down">
                  {fmtMoney(activeMetric.representative_tail_path.portfolio_loss_reporting, ccy)} (
                  {fmtPct(activeMetric.representative_tail_path.portfolio_loss_pct, 2)})
                </strong>
              </p>
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Position</th>
                      <th>CCY</th>
                      <th className="num">Return</th>
                      <th className="num">Loss ({ccy})</th>
                    </tr>
                  </thead>
                  <tbody>
                    {activeMetric.representative_tail_path.top_position_impacts.slice(0, 8).map((imp) => (
                      <tr key={imp.position_id}>
                        <td>
                          <strong>{imp.ticker}</strong>
                        </td>
                        <td>{imp.currency}</td>
                        <td className={`num ${imp.asset_return_reporting >= 0 ? "up" : "down"}`}>
                          {fmtPct(imp.asset_return_reporting, 2, true)}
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

          {/* Worst 1% Tail Drivers (Position, Factor, Currency, Tag with Overlap Explanation) */}
          <div className="result-card" style={{ marginBottom: 12 }}>
            <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
              <h4 style={{ margin: 0 }}>
                {isJa ? "ワースト1%（ES99）の主因分解" : "Drivers of the Worst 1% Tail (ES99 Decomposition)"}
              </h4>
              <div className="wm-tabs" role="tablist">
                {(
                  [
                    ["positions", isJa ? "銘柄別" : "Positions"],
                    ["factors", isJa ? "ファクター別" : "Factors + Residual + FX"],
                    ["currencies", isJa ? "通貨別" : "Currencies"],
                    ["tags", isJa ? "タグ別" : "Tags"]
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

            {driverTab === "positions" ? (
              <>
                {activeMetric.tail_drivers.positions.length > 0 ? (
                  <div style={{ marginBottom: 10 }}>
                    <TailRiskComparisonSvg
                      title={
                        isJa
                          ? "銘柄別：資本ウェイト vs ES99 テールリスク寄与率"
                          : "Capital Weight vs. Share of Worst-1% Tail Loss (ES99)"
                      }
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
                        <th>Ticker / Tags</th>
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
                        return (
                          <tr key={p.position_id}>
                            <td>
                              <strong>{p.ticker}</strong>{" "}
                              <span className="muted" style={{ fontSize: "0.75rem" }}>{p.name}</span>
                              {p.tags.length > 0 ? (
                                <div className="wm-inline-row" style={{ gap: 3, marginTop: 2 }}>
                                  {p.tags.slice(0, 4).map((tg) => (
                                    <span key={tg} className="wm-tag-pill">#{tg}</span>
                                  ))}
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

            {driverTab === "factors" ? (
              <>
                <p className="muted" style={{ fontSize: "0.76rem", marginTop: 0 }}>
                  Residual / specific tail loss:{" "}
                  <strong>{fmtMoney(activeMetric.tail_drivers.residual_tail_loss_reporting, ccy)}</strong> · FX
                  translation tail loss:{" "}
                  <strong>{fmtMoney(activeMetric.tail_drivers.fx_translation_tail_loss_reporting, ccy)}</strong> ·
                  Reconciliation gap:{" "}
                  <code>{activeMetric.tail_drivers.es99_reconciliation_gap_reporting.toFixed(4)}</code>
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
                          sharePct:
                            activeMetric.es_99_reporting > 1e-6
                              ? activeMetric.tail_drivers.residual_tail_loss_reporting / activeMetric.es_99_reporting
                              : 0,
                          anchored: false
                        },
                        {
                          id: "__fx__",
                          label: "FX Transl.",
                          lossAmt: activeMetric.tail_drivers.fx_translation_tail_loss_reporting,
                          sharePct:
                            activeMetric.es_99_reporting > 1e-6
                              ? activeMetric.tail_drivers.fx_translation_tail_loss_reporting / activeMetric.es_99_reporting
                              : 0,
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
                          <td>
                            <span className="meta-pill">
                              {f.is_anchored ? "Anchored shock" : "Conditional"}
                            </span>
                          </td>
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
                      title={
                        isJa
                          ? "通貨別：保有比率 vs ES99 テールリスク寄与率"
                          : "Currency Exposure Weight vs. Share of ES99"
                      }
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

            {driverTab === "tags" ? (
              <>
                <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
                  {activeMetric.tail_drivers.tag_overlap_explanation}
                </p>
                {activeMetric.tail_drivers.tags.length > 0 ? (
                  <div style={{ marginBottom: 10 }}>
                    <TailRiskComparisonSvg
                      title={
                        isJa
                          ? "タグ・テーマ別：資本ウェイト vs ES99 テールリスク寄与率（重複許容）"
                          : "Tag / Theme Weight vs. Share of ES99 (Overlapping Thematic)"
                      }
                      rows={activeMetric.tail_drivers.tags.slice(0, 10).map((t) => ({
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
                      {activeMetric.tail_drivers.tags.map((t) => {
                        const tagLossPct =
                          t.exposure_reporting > 1e-4 ? t.tail_mean_loss_reporting / t.exposure_reporting : null;
                        const ratio =
                          Math.abs(t.exposure_weight) > 1e-4 ? t.share_of_es99 / Math.abs(t.exposure_weight) : null;
                        return (
                          <tr key={t.tag}>
                            <td><strong>#{t.tag}</strong></td>
                            <td className="num">{t.position_count}</td>
                            <td className="num">
                              {fmtMoney(t.exposure_reporting, ccy)} ({fmtPct(t.exposure_weight, 1)})
                            </td>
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
          </div>

          {/* Before vs After Hypothetical Edit Deltas */}
          {activeBook.before_after.length > 0 ? (
            <div className="result-card" style={{ marginBottom: 12 }}>
              <h4>
                {isJa
                  ? "仮想変更のテール損失インパクト（保存保有は変更なし）"
                  : "Before vs. After Tail Loss Impact (Shared Seeded Paths · Saved Holdings Untouched)"}
              </h4>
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

          {/* Data Quality & Conditioning Diagnostics */}
          <div className="result-card" style={{ marginBottom: 12 }}>
            <h4>{isJa ? "データ品質・条件付け手法・除外エクスポージャー" : "Data Quality, Conditioning Method & Excluded Exposure"}</h4>
            <div className="wm-inline-row" style={{ flexWrap: "wrap", gap: 6, marginBottom: 6 }}>
              <span className="meta-pill">As-of: {activeBook.data_quality.as_of_date}</span>
              <span className="meta-pill">History: {activeBook.data_quality.factor_history_weeks}w</span>
              <span className="meta-pill">Modeled: {fmtPct(activeBook.data_quality.modeled_exposure_pct, 1)}</span>
              <span className="meta-pill">Excluded: {fmtPct(activeBook.data_quality.excluded_exposure_pct, 1)}</span>
              <span className="meta-pill">Method: {activeMetric.conditioning.method}</span>
              <span className="meta-pill">LW δ: {activeMetric.conditioning.shrinkage_delta.toFixed(3)}</span>
              <span className="meta-pill">κ: {activeMetric.conditioning.condition_number.toFixed(1)}</span>
              <span className="meta-pill">Fallback: {activeMetric.conditioning.fallback_used ? "Yes" : "No"}</span>
            </div>
            {activeBook.data_quality.warnings.map((w, i) => (
              <p key={i} className="muted" style={{ fontSize: "0.76rem", margin: "2px 0" }}>
                • {w}
              </p>
            ))}
          </div>
        </div>
      ) : null}

      {/* Walk-Forward Forecast & Realized Outcome Ledger */}
      {forecasts ? (
        <section className="result-card" style={{ marginTop: 12 }}>
          <h4>{isJa ? "ウォークフォワード検証台帳（予測日 vs 実績）" : "Walk-Forward Forecast Validation Ledger"}</h4>
          <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
            {forecasts.summary.status_message}
          </p>
          <div className="wm-inline-row" style={{ flexWrap: "wrap", gap: 6, marginBottom: 8 }}>
            <span className="meta-pill">
              Evaluated: <strong>{forecasts.summary.evaluated_sample_size}</strong> / {forecasts.summary.min_required_samples}
            </span>
            <span className="meta-pill">
              95% breaches: {forecasts.summary.breach_count_95} (max streak {forecasts.summary.clustering_95.max_consecutive_breaches})
            </span>
            <span className="meta-pill">
              99% breaches: {forecasts.summary.breach_count_99} (max streak {forecasts.summary.clustering_99.max_consecutive_breaches})
            </span>
            <span className="meta-pill">
              Calibration gate: <strong>{forecasts.summary.calibration_gate_passed ? "PASS" : "NOT MET"}</strong>
            </span>
          </div>
          {forecasts.forecasts.length > 0 ? (
            <TableScroll>
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Forecast → Target</th>
                    <th>Book</th>
                    <th className="num">VaR95 / VaR99</th>
                    <th className="num">Realized 1W Loss</th>
                    <th>Record Outcome (%)</th>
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
                            style={{ width: 70 }}
                            placeholder="e.g. 3.2"
                            value={outcomeInputs[f.id] ?? ""}
                            onChange={(e) =>
                              setOutcomeInputs((p) => ({ ...p, [f.id]: e.target.value }))
                            }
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
        </section>
      ) : null}

      {/* Recent Runs History Switcher (Read-Only, $0 AI) */}
      {runs.length > 1 ? (
        <section className="result-card" style={{ marginTop: 12 }}>
          <h4>{isJa ? "保存済みシミュレーション履歴（$0）" : "Saved Simulation Runs ($0 Read)"}</h4>
          <div className="wm-inline-row" style={{ flexWrap: "wrap", gap: 6 }}>
            {runs.slice(0, 8).map((r) => (
              <button
                key={r.id}
                type="button"
                className={`wm-tab${activeRun?.id === r.id ? " is-active" : ""}`}
                onClick={() => {
                  setActiveRun(r);
                  setActiveBookIdx(0);
                  setActiveMetricKey("baseline");
                }}
              >
                {r.market_as_of_date} · {r.mode} · seed {r.seed} ({r.settings.num_paths / 1000}k)
              </button>
            ))}
          </div>
        </section>
      ) : null}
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
    <svg
      className="wm-svg"
      viewBox={`0 0 ${W} ${H}`}
      role="img"
      aria-label={`Loss distribution for ${metric.label}`}
    >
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
      {/* Baseline ES99 reference line when inspecting conditional stress */}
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
      {/* VaR 95 marker */}
      <line
        x1={x95}
        y1={pad.t}
        x2={x95}
        y2={H - pad.b}
        stroke="var(--warn)"
        strokeDasharray="3 3"
        strokeWidth={1.3}
      />
      <text x={x95} y={13} fontSize={8.5} fill="var(--warn)" textAnchor="middle">
        VaR95 {fmtPct(metric.var_95_pct, 1)}
      </text>
      {/* VaR 99 marker */}
      <line
        x1={x99}
        y1={pad.t}
        x2={x99}
        y2={H - pad.b}
        stroke="var(--accent-2)"
        strokeDasharray="2 2"
        strokeWidth={1.2}
      />
      {/* ES 99 marker */}
      <line
        x1={xEs99}
        y1={pad.t}
        x2={xEs99}
        y2={H - pad.b}
        stroke="var(--down)"
        strokeWidth={1.7}
      />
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

/** Side-by-side 1W VaR 95% and ES 99% horizontal comparison bars across Baseline & Conditional scenarios. */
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
            {selected ? (
              <rect
                x={4}
                y={y - 2}
                width={W - 8}
                height={rowH - 2}
                rx={5}
                fill="var(--accent-soft)"
              />
            ) : null}
            <text
              x={pad.l - 8}
              y={y + 15}
              fontSize={10}
              fontWeight={selected ? 600 : 400}
              fill="var(--text)"
              textAnchor="end"
            >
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

/** Dual horizontal bar chart comparing Capital Weight % vs Share of Worst-1% Tail Risk (ES99) for Positions, Tags, or Currencies. */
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
            <rect
              x={pad.l}
              y={y + 12}
              width={wTail}
              height={9}
              rx={2}
              fill={hot ? "var(--down)" : "var(--accent)"}
              opacity={0.85}
            >
              <title>
                {r.label} ES99 Share: {fmtPct(r.tailSharePct, 1)} ({fmtMoney(r.lossAmt, currency)})
              </title>
            </rect>
            <text
              x={W - 8}
              y={y + 16}
              fontSize={9.5}
              fill={hot ? "var(--down)" : "var(--text-2)"}
              fontWeight={hot ? 600 : 400}
              textAnchor="end"
            >
              {fmtPct(r.tailSharePct, 1)} · {fmtMoney(r.lossAmt, currency, true)}
              {ratio != null ? ` (${ratio.toFixed(1)}×)` : ""}
            </text>
          </g>
        );
      })}
    </svg>
  );
}

/** Ranked horizontal bar chart for Factor + Residual + FX ES99 tail loss attribution. */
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
            <text
              x={W - 8}
              y={y + 14}
              fontSize={9.5}
              fill={isLoss ? "var(--down)" : "var(--up)"}
              textAnchor="end"
            >
              {fmtMoney(r.lossAmt, currency, true)} ({fmtPct(r.sharePct, 1)})
            </text>
          </g>
        );
      })}
    </svg>
  );
}
