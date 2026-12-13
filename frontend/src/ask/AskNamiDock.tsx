/** Lazy-loaded Phase 73 "Ask Nami" Interactive Portfolio Analysis Dock / Drawer.
 * Non-modal side dock on desktop (keeps workbench charts visible & clickable);
 * modal OverlayShell drawer on mobile/tablet. Strictly admin-only. */
import {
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
  X
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";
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
  const [activeChart, setActiveChart] = useState<AnalysisChartSpec | null>(null);
  const [localDiags, setLocalDiags] = useState<DeterministicDiagnostic[]>([]);
  const [pendingQuote, setPendingQuote] = useState<AnalysisCostQuote | null>(null);
  const [activeReview, setActiveReview] = useState<AnalysisReviewRecord | null>(null);
  const [copiedLink, setCopiedLink] = useState(false);

  const hydrateThread = useCallback(async (analysisId: string, preferredRunId?: string | null, preferredChartId?: string | null) => {
    setBusy(true);
    setError(null);
    try {
      const data = await getAnalysisThread(analysisId);
      setActiveThread(data.thread);
      setThreadRuns(data.runs);
      const targetRunId = preferredRunId || data.thread.active_run_id;
      setActiveRunId(targetRunId);
      const targetRun = data.runs.find((r) => r.run_id === targetRunId) ?? data.runs[0] ?? null;
      if (targetRun) {
        const ch =
          (preferredChartId ? targetRun.charts.find((c) => c.chart_id === preferredChartId) : null) ??
          targetRun.charts[0] ??
          null;
        setActiveChart(ch);
        setActiveReview(targetRun.reviews[targetRun.reviews.length - 1] ?? null);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to load analysis thread.");
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    if (!isOpen) return;
    if (isDesktop) {
      window.dispatchEvent(new Event("resize"));
    }
    void listAnalyses()
      .then((res) => setThreads(res.threads))
      .catch(() => {});
  }, [isOpen, isDesktop]);

  useEffect(() => {
    if (isOpen && initialDeepLink?.analysisId) {
      void hydrateThread(
        initialDeepLink.analysisId,
        initialDeepLink.runId,
        initialDeepLink.chartId
      );
    }
  }, [isOpen, initialDeepLink?.analysisId, initialDeepLink?.runId, initialDeepLink?.chartId, hydrateThread]);

  useEffect(() => {
    if (selectedMarkPrompt) {
      setPrompt(selectedMarkPrompt);
    }
  }, [selectedMarkPrompt]);

  async function submitPrompt(
    rawText: string,
    opts?: {
      selectedId?: string;
      selectedCell?: [number, number];
      allowPaidReview?: boolean;
      maxApprovedCostUsd?: number;
    }
  ) {
    const q = rawText.trim();
    if (!q || busy) return;
    setBusy(true);
    setError(null);
    setPendingQuote(null);
    try {
      const resp = await askAnalysisApi({
        prompt: q,
        analysis_id: activeThread?.analysis_id ?? null,
        run_id: activeRunId ?? null,
        expected_thread_version: activeThread?.version ?? null,
        selector: activeThread ? null : activeSelector,
        portfolio_holdings: activeThread || activeSelector ? null : activeHoldings ?? null,
        portfolio_name: activeScopeLabel,
        portfolio_nav: activeNav ?? null,
        reporting_currency: currency,
        selected_id: opts?.selectedId ?? null,
        selected_cell: opts?.selectedCell ?? null,
        allow_paid_review: opts?.allowPaidReview ?? false,
        allow_search: false,
        max_approved_cost_usd: opts?.maxApprovedCostUsd ?? null
      });
      setLastResponse(resp);
      setActiveRunId(resp.run_id);
      if (resp.chart) setActiveChart(resp.chart);
      if (resp.review) setActiveReview(resp.review);
      if (resp.cost_quote && !resp.review) setPendingQuote(resp.cost_quote);
      setPrompt("");
      const updated = await getAnalysisThread(resp.analysis_id);
      setActiveThread(updated.thread);
      setThreadRuns(updated.runs);
      const all = await listAnalyses();
      setThreads(all.threads);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Ask Nami request failed.");
    } finally {
      setBusy(false);
    }
  }

  async function handleEstimateReview() {
    if (!activeRunId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await reviewAnalysisApi({
        run_id: activeRunId,
        mode: "estimate",
        allow_search: false
      });
      setLocalDiags(res.deterministic_diagnostics ?? []);
      setPendingQuote(res.cost_quote ?? null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to estimate review cost.");
    } finally {
      setBusy(false);
    }
  }

  async function handleRunGeminiReview(checkAndRerun: boolean) {
    if (!activeRunId || !pendingQuote || busy) return;
    setBusy(true);
    setError(null);
    try {
      if (checkAndRerun) {
        const res = await rerunAnalysisApi({
          run_id: activeRunId,
          mode: "review_and_rerun",
          allow_search: false,
          max_approved_cost_usd: pendingQuote.max_cost_usd,
          language: lang
        });
        if (res.review) setActiveReview(res.review);
        if (res.run) {
          setActiveRunId(res.run.run_id);
          if (res.run.charts[0]) setActiveChart(res.run.charts[0]);
        }
        setPendingQuote(null);
        if (activeThread) await hydrateThread(activeThread.analysis_id, res.run?.run_id ?? activeRunId);
      } else {
        const res = await reviewAnalysisApi({
          run_id: activeRunId,
          mode: "gemini",
          allow_search: false,
          max_approved_cost_usd: pendingQuote.max_cost_usd
        });
        if (res.review) setActiveReview(res.review);
        setPendingQuote(null);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : "Gemini assumption review failed.");
    } finally {
      setBusy(false);
    }
  }

  async function handleSwitchChart(chartType: AnalysisChartSpec["chart_type"], ccyOverride?: string) {
    if (!activeRunId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const spec = await visualizeAnalysisApi({
        run_id: activeRunId,
        chart_type: chartType,
        reporting_currency: ccyOverride ?? null,
        language: lang
      });
      setActiveChart(spec);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Chart update failed.");
    } finally {
      setBusy(false);
    }
  }

  async function handleExactReplay() {
    if (!activeRunId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await rerunAnalysisApi({ run_id: activeRunId, mode: "replay", language: lang });
      if (res.summary_markdown) {
        setLastResponse((prev) =>
          prev
            ? { ...prev, answer_markdown: res.summary_markdown!, operation_kind: "replay", actual_cost_usd: 0 }
            : prev
        );
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : "Exact replay failed.");
    } finally {
      setBusy(false);
    }
  }

  async function handleBranchFromCell(cell: SensitivityHeatmapCell) {
    if (!activeRunId || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await rerunAnalysisApi({
        run_id: activeRunId,
        mode: "branch",
        factor_overrides: {
          [cell.x_factor]: cell.x_shock_native,
          [cell.y_factor]: cell.y_shock_native
        },
        locked_factors: [cell.x_factor, cell.y_factor],
        branch_label: `${cell.x_factor} ${cell.x_label} / ${cell.y_factor} ${cell.y_label}`,
        language: lang
      });
      if (res.run) {
        setActiveRunId(res.run.run_id);
        if (res.run.charts[0]) setActiveChart(res.run.charts[0]);
      }
      if (activeThread) await hydrateThread(activeThread.analysis_id, res.run?.run_id);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to branch from cell.");
    } finally {
      setBusy(false);
    }
  }

  function handleSelectChartMark(sel: ChartSelectionEvent) {
    if (sel.cell) {
      setPrompt(
        lang === "ja"
          ? `セル (${sel.cell.row_idx}, ${sel.cell.col_idx}) の ${sel.cell.x_factor} ${sel.cell.x_label}・${sel.cell.y_factor} ${sel.cell.y_label} を説明して`
          : `Explain cell (${sel.cell.row_idx}, ${sel.cell.col_idx}): ${sel.summary}`
      );
    } else {
      setPrompt(
        lang === "ja"
          ? `${sel.label} の寄与と計算根拠を教えて`
          : `Explain ${sel.label} and show me the calculation.`
      );
    }
  }

  function handleCopyLink() {
    if (!activeThread || !activeRunId) return;
    const url = `${window.location.origin}/?analysis=${encodeURIComponent(activeThread.analysis_id)}&run=${encodeURIComponent(activeRunId)}${activeChart ? `&chart=${encodeURIComponent(activeChart.chart_id)}` : ""}`;
    void navigator.clipboard?.writeText(url).then(() => {
      setCopiedLink(true);
      setTimeout(() => setCopiedLink(false), 1800);
    });
  }

  const quickChips =
    lang === "ja"
      ? [
          `AI投資減速ストレスを${currency}建てで実行し、銘柄別ウォーターフォールとリスク寄与比較を表示して`,
          "USD/JPYを-10%から+10%、SPYを-20%から0%まで5%刻みでヒートマップ",
          "元のケースに戻して、保有株数は変えずに円建てで表示して。為替換算と為替ショックの違いも説明して。",
          "10%回転率でボラティリティ最小化が実行不可な理由と最小緩和を教えて"
        ]
      : [
          `Run the AI capex unwind on ${activeScopeLabel} in ${currency}. Show the loss by holding as a waterfall and compare risk contribution with capital weight.`,
          "Keep all other shocks fixed. Set USD/JPY 8% below the starting spot and raise the US 10-year yield shock by another 50 basis points.",
          "Show a heatmap of portfolio P&L for USD/JPY moves from -10% to +10% and SPY moves from -20% to 0%, both in 5 percentage point steps. Explain the worst cell.",
          "Minimize volatility at 10% turnover. Why is it infeasible? Show the smallest relaxation, rerun that as a hypothetical only."
        ];

  const body = (
    <div className="ask-dock-body">
      <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "center", marginBottom: 8 }}>
        <div>
          <strong style={{ fontSize: "0.95rem" }}>
            <Sparkles size={14} style={{ verticalAlign: "-2px", marginRight: 5 }} aria-hidden="true" />
            {lang === "ja" ? "Ask Nami — 対話型ポートフォリオ分析" : "Ask Nami — Interactive Analysis"}
          </strong>
          <div className="muted" style={{ fontSize: "0.74rem" }}>
            {activeScopeLabel} · {currency}
            {activeThread ? ` · ${activeThread.analysis_id} (v${activeThread.version})` : ""}
          </div>
        </div>
        <div className="wm-inline-row" style={{ gap: 6 }}>
          {activeThread ? (
            <button type="button" className="ghost-button" onClick={handleCopyLink} title="Copy authenticated deep link">
              <Copy size={13} aria-hidden="true" /> {copiedLink ? (lang === "ja" ? "コピー済" : "Copied") : "Link"}
            </button>
          ) : null}
          {isDesktop ? (
            <button type="button" className="ghost-button" onClick={onClose} aria-label="Close Ask Nami">
              <X size={15} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      </div>

      {/* Existing thread picker */}
      {threads.length > 0 ? (
        <div className="wm-inline-row" style={{ gap: 6, marginBottom: 8, alignItems: "center" }}>
          <History size={13} aria-hidden="true" />
          <select
            aria-label={lang === "ja" ? "保存済み分析スレッド" : "Saved analysis thread"}
            value={activeThread?.analysis_id ?? ""}
            onChange={(e) => {
              if (e.target.value) void hydrateThread(e.target.value);
              else {
                setActiveThread(null);
                setThreadRuns([]);
                setActiveRunId(null);
                setActiveChart(null);
                setLastResponse(null);
              }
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

      {/* Version / branch breadcrumb */}
      {threadRuns.length > 0 ? (
        <div className="wm-inline-row" style={{ gap: 5, flexWrap: "wrap", marginBottom: 8, alignItems: "center" }}>
          <GitBranch size={13} aria-hidden="true" />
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
                  if (r.charts[0]) setActiveChart(r.charts[0]);
                  setActiveReview(r.reviews[r.reviews.length - 1] ?? null);
                }}
              >
                {r.branch_label}
              </button>
            ))}
          <button
            type="button"
            className="ghost-button"
            disabled={busy || !activeRunId}
            onClick={() => void submitPrompt("undo the last edit")}
          >
            <Undo2 size={12} aria-hidden="true" /> {lang === "ja" ? "戻す" : "Undo"}
          </button>
          <button
            type="button"
            className="ghost-button"
            disabled={busy || !activeRunId}
            onClick={() => void handleExactReplay()}
          >
            <RefreshCw size={12} aria-hidden="true" /> {lang === "ja" ? "再現 ($0)" : "Replay ($0)"}
          </button>
        </div>
      ) : null}

      {/* Open-ended prompt input (no mode picker required) */}
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void submitPrompt(prompt);
        }}
        style={{ display: "flex", gap: 6, marginBottom: 8 }}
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
          style={{ flex: 1 }}
          disabled={busy}
        />
        <button type="submit" className="primary-button" disabled={busy || !prompt.trim()}>
          <Send size={13} aria-hidden="true" /> {busy ? "…" : lang === "ja" ? "送信" : "Ask"}
        </button>
      </form>

      {/* Quick contextual prompts */}
      <div className="wm-inline-row" style={{ gap: 5, flexWrap: "wrap", marginBottom: 10 }}>
        {quickChips.map((chip, idx) => (
          <button
            key={idx}
            type="button"
            className="ghost-button"
            style={{ fontSize: "0.72rem", padding: "3px 7px" }}
            disabled={busy}
            onClick={() => void submitPrompt(chip)}
          >
            {chip.length > 48 ? `${chip.slice(0, 48)}…` : chip}
          </button>
        ))}
      </div>

      {/* Explicit chart switcher + Ask Gemini / Check Assumptions actions */}
      {activeRunId ? (
        <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap", marginBottom: 10 }}>
          <button
            type="button"
            className="wm-tab"
            disabled={busy}
            onClick={() => void handleSwitchChart("pnl_waterfall")}
          >
            {lang === "ja" ? "損益ウォーターフォール" : "Waterfall"}
          </button>
          <button
            type="button"
            className="wm-tab"
            disabled={busy}
            onClick={() => void handleSwitchChart("risk_vs_capital_scatter")}
          >
            {lang === "ja" ? "リスク vs 構成比" : "Risk vs Cap"}
          </button>
          <button
            type="button"
            className="wm-tab"
            disabled={busy}
            onClick={() => void handleEstimateReview()}
          >
            <ShieldAlert size={13} aria-hidden="true" />{" "}
            {lang === "ja" ? "前提チェック ($0) / Gemini確認" : "Check Assumptions ($0) / Ask Gemini"}
          </button>
        </div>
      ) : null}

      {error ? (
        <div className="wm-alert" role="alert" style={{ marginBottom: 8 }}>
          {error}
        </div>
      ) : null}

      {/* Preflight $0 quote & explicit confirmation for paid Gemini review or 1-step Check & Rerun */}
      {pendingQuote ? (
        <div className="result-card" style={{ marginBottom: 10 }}>
          <h4 style={{ margin: "0 0 4px" }}>
            {lang === "ja" ? "ローカル診断 ($0) & Gemini 事前見積" : "Local Checks ($0) & Gemini Preflight Quote"}
          </h4>
          {localDiags.length > 0 ? (
            <ul style={{ margin: "4px 0 8px", paddingLeft: 18, fontSize: "0.78rem" }}>
              {localDiags.map((d) => (
                <li key={d.code}>
                  <strong>[{d.severity}] {d.title}:</strong> {d.detail}
                </li>
              ))}
            </ul>
          ) : (
            <p className="muted" style={{ fontSize: "0.78rem", margin: "2px 0 6px" }}>
              {lang === "ja" ? "構造的な単位・重複エラーは検出されませんでした。" : "No unit, sign, or overlap anomalies flagged locally."}
            </p>
          )}
          <p style={{ fontSize: "0.78rem", margin: "4px 0" }}>
            Est. <strong>${pendingQuote.estimated_cost_usd.toFixed(4)}</strong> (max{" "}
            <strong>${pendingQuote.max_cost_usd.toFixed(4)}</strong>) · Daily remaining{" "}
            <strong>${pendingQuote.daily_remaining_usd.toFixed(2)}</strong> / ${pendingQuote.daily_cap_usd.toFixed(2)} ·
            Search: <strong>{pendingQuote.search_enabled ? "ON" : "OFF"}</strong> ·{" "}
            <span className="muted">Zero holdings or PII sent</span>
          </p>
          {pendingQuote.can_proceed ? (
            <div className="wm-inline-row" style={{ gap: 8, marginTop: 6 }}>
              <button
                type="button"
                className="primary-button"
                disabled={busy}
                onClick={() => void handleRunGeminiReview(false)}
              >
                <Sparkles size={13} aria-hidden="true" />{" "}
                {lang === "ja" ? "Gemini レビューのみ実行" : "Run Gemini Review Only"}
              </button>
              <button
                type="button"
                className="ghost-button"
                disabled={busy}
                onClick={() => void handleRunGeminiReview(true)}
              >
                <Play size={13} aria-hidden="true" />{" "}
                {lang === "ja" ? "検証＋1回再実行 (ロック維持)" : "Check & Rerun (1 step, keep locks)"}
              </button>
            </div>
          ) : (
            <p className="down" style={{ fontSize: "0.78rem" }}>
              {pendingQuote.block_reason}
            </p>
          )}
        </div>
      ) : null}

      {/* Gemini Review structured output */}
      {activeReview ? (
        <div className="result-card" style={{ marginBottom: 10, fontSize: "0.8rem" }}>
          <div className="wm-inline-row" style={{ justifyContent: "space-between" }}>
            <strong>
              <CheckCircle2 size={13} style={{ verticalAlign: "-2px", marginRight: 4 }} aria-hidden="true" />
              Gemini Review · as-of {activeReview.as_of_date} · ${activeReview.actual_cost_usd.toFixed(4)}
              {activeReview.deduplicated ? " (dedup)" : ""}
            </strong>
          </div>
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
              <p style={{ margin: "2px 0 6px" }}>
                <strong>{activeReview.suggested_patch.label}:</strong> {activeReview.suggested_patch.summary}
              </p>
              <button
                type="button"
                className="primary-button"
                disabled={busy}
                onClick={() => void submitPrompt("Run Gemini's alternative as a third case. Show the original, my edit and the reviewed version side by side.")}
              >
                <Play size={13} aria-hidden="true" />{" "}
                {lang === "ja" ? "この代替案を第3ケースとして実行・比較" : "Run Gemini's alternative & compare"}
              </button>
            </div>
          ) : activeReview.no_alternative_reason ? (
            <p className="muted" style={{ margin: "4px 0 0" }}>
              {activeReview.no_alternative_reason}
            </p>
          ) : null}
        </div>
      ) : null}

      {/* Clarification options (if material ambiguity detected) */}
      {lastResponse?.clarification ? (
        <div className="result-card" style={{ marginBottom: 10 }}>
          <p style={{ margin: "0 0 6px", fontWeight: 600 }}>{lastResponse.clarification.question}</p>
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
        <div className="result-card" style={{ marginBottom: 10, fontSize: "0.78rem" }}>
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

      {/* Traceable answer & calculation provenance */}
      {lastResponse ? (
        <div className="result-card" style={{ marginBottom: 10 }}>
          <pre
            style={{
              whiteSpace: "pre-wrap",
              fontFamily: "inherit",
              margin: 0,
              fontSize: "0.82rem",
              lineHeight: 1.5
            }}
          >
            {lastResponse.answer_markdown}
          </pre>
          {lastResponse.facts.length > 0 ? (
            <details style={{ marginTop: 8, fontSize: "0.75rem" }}>
              <summary className="muted" style={{ cursor: "pointer" }}>
                {lang === "ja"
                  ? `計算根拠・トレーサビリティ (${lastResponse.facts.length}件)`
                  : `Traceable formulas & calculation provenance (${lastResponse.facts.length})`}
              </summary>
              {lastResponse.facts.map((f, idx) => (
                <div key={idx} style={{ marginTop: 6 }}>
                  <strong>{f.label}:</strong> {f.value_display} · <code>{f.formula}</code>
                  {f.denominator ? ` · Denom: ${f.denominator}` : ""} · {f.sign_convention}
                </div>
              ))}
            </details>
          ) : null}
        </div>
      ) : null}

      {/* Shared interactive Chart Card */}
      {activeChart ? (
        <AnalysisChartCard
          spec={activeChart}
          onSelectMark={handleSelectChartMark}
          onBranchFromCell={(cell) => void handleBranchFromCell(cell)}
        />
      ) : null}
    </div>
  );

  if (!isOpen) return null;

  if (isDesktop) {
    return (
      <aside className="ask-dock" aria-label="Ask Nami interactive analysis dock">
        {body}
      </aside>
    );
  }

  return (
    <OverlayShell
      isOpen={isOpen}
      onClose={onClose}
      ariaLabel={lang === "ja" ? "Ask Nami 対話型分析" : "Ask Nami interactive analysis"}
      className="drawer-panel"
    >
      {body}
    </OverlayShell>
  );
}

export default AskNamiDock;
