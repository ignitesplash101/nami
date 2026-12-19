/** Admin-only Enhanced Risk Analytics, Reverse Stress & Multi-Book Matrix (Phases 9 & 10). */
import { scaleLinear } from "d3-scale";
import { AlertTriangle, Play, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "../api";
import { formatFactorShock } from "../factors";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type {
  PortfolioGroupRecord,
  ReverseStressResponse,
  RiskAnalyticsResponse,
  SavedPortfolioRecord,
  StressMatrixRow,
  UnifiedPortfolioSelector,
  WorkspacePositionSelection
} from "../types";
import { evaluateRiskAnalytics, runReverseStress, runStressMatrix } from "../wealthApi";
import { filterDisplayTags, fmtCoveragePct, fmtMoney, fmtPct, fmtSignedMoney } from "../wealthFormat";

export function AdminRiskTab({
  selector,
  currency,
  savedPortfolios,
  groups,
  horizonWeeks,
  onChangeHorizonWeeks,
  focusedTicker,
  focusedSelection,
  onStressExposure,
  onForbidden,
  onDrillToTicker,
  onOpenVarStudio
}: {
  selector: UnifiedPortfolioSelector;
  currency: string;
  savedPortfolios: SavedPortfolioRecord[];
  groups: PortfolioGroupRecord[];
  horizonWeeks?: number;
  onChangeHorizonWeeks?: (weeks: number) => void;
  focusedTicker?: string | null;
  focusedSelection?: WorkspacePositionSelection | null;
  onStressExposure?: (
    ticker: string,
    account?: string | null,
    meta?: {
      positionId?: string | null;
      instrumentId?: string | null;
      portfolioId?: string | null;
      weightPct?: number | null;
      dailyPnlText?: string | null;
      combinedAccountsLabel?: string | null;
      fromRisk?: boolean;
      triggerId?: string | null;
    }
  ) => void;
  onForbidden?: () => void;
  onDrillToTicker?: (ticker: string) => void;
  onOpenVarStudio?: () => void;
}) {
  const { lang } = useLanguage();
  const [risk, setRisk] = useState<RiskAnalyticsResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [localHorizonWeeks, setLocalHorizonWeeks] = useState<number>(horizonWeeks ?? 4);
  const varHorizonWeeks = horizonWeeks ?? localHorizonWeeks;
  const setVarHorizonWeeks = (w: number) => {
    setLocalHorizonWeeks(w);
    onChangeHorizonWeeks?.(w);
  };
  const [breakdownMode, setBreakdownMode] = useState<"position" | "tag">("position");
  const [breakdownUnit, setBreakdownUnit] = useState<"amt" | "pct">("amt");
  const [showImportTags, setShowImportTags] = useState(false);
  const effectiveFocusTicker = focusedSelection?.ticker ?? focusedTicker ?? null;
  const [selectedScatterTicker, setSelectedScatterTicker] = useState<string | null>(
    effectiveFocusTicker
  );

  useEffect(() => {
    setSelectedScatterTicker(effectiveFocusTicker);
  }, [effectiveFocusTicker]);

  // Reverse stress state
  const [targetLossPct, setTargetLossPct] = useState("15");
  const [revBusy, setRevBusy] = useState(false);
  const [revResult, setRevResult] = useState<ReverseStressResponse | null>(null);

  // Stress comparison matrix state
  const [matrixBusy, setMatrixBusy] = useState(false);
  const [matrixRows, setMatrixRows] = useState<StressMatrixRow[]>([]);
  const [matrixUnit, setMatrixUnit] = useState<"pct" | "amt">("amt");

  const selectorKey = JSON.stringify(selector);
  const reqSeqRef = useRef(0);

  const loadRisk = useCallback(async () => {
    const seq = ++reqSeqRef.current;
    setBusy(true);
    setError(null);
    setRisk(null);
    setRevResult(null);
    setMatrixRows([]);
    try {
      const parsedSel = JSON.parse(selectorKey) as UnifiedPortfolioSelector;
      const r = await evaluateRiskAnalytics(parsedSel, varHorizonWeeks);
      if (reqSeqRef.current !== seq) return;
      setRisk(r);
    } catch (exc) {
      if (reqSeqRef.current !== seq) return;
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Failed to compute risk analytics.");
    } finally {
      if (reqSeqRef.current === seq) setBusy(false);
    }
  }, [selectorKey, varHorizonWeeks, onForbidden]);

  useEffect(() => {
    void loadRisk();
  }, [loadRisk]);

  async function handleRunReverse() {
    const pct = -Math.max(1, Math.min(90, Number(targetLossPct) || 15)) / 100;
    setRevBusy(true);
    setError(null);
    try {
      const res = await runReverseStress({
        selector,
        target_loss_pct: pct,
        horizon_weeks: varHorizonWeeks
      });
      setRevResult(res);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Reverse stress failed.");
    } finally {
      setRevBusy(false);
    }
  }

  async function handleRunMatrix() {
    setMatrixBusy(true);
    setError(null);
    try {
      const selectors: UnifiedPortfolioSelector[] = [
        ...groups.slice(0, 4).map((g) => ({
          group_id: g.id,
          reporting_currency: currency
        })),
        ...savedPortfolios
          .filter((p) => !p.archived)
          .slice(0, 6)
          .map((p) => ({
            portfolio_id: p.id,
            reporting_currency: currency
          }))
      ];
      if (selectors.length === 0) selectors.push(selector);
      const rows = await runStressMatrix(selectors);
      setMatrixRows(rows);
    } catch (exc) {
      setError(exc instanceof Error ? exc.message : "Stress matrix failed.");
    } finally {
      setMatrixBusy(false);
    }
  }

  const ccy = risk?.reporting_currency || currency;
  const pts = useMemo(() => risk?.risk_vs_capital ?? [], [risk?.risk_vs_capital]);
  const corrTickers = risk?.correlation?.tickers ?? [];
  const corrMat = risk?.correlation?.matrix ?? [];

  const horizonLabel = varHorizonWeeks === 1 ? "1W" : varHorizonWeeks === 13 ? "3M (13W)" : "1M (4W)";

  const breakdownRows = useMemo(() => {
    if (!risk) return [];
    const var95Amt =
      risk.var_es.var_95_reporting ??
      (risk.nav_reporting != null ? Math.abs(risk.var_es.var_95_pct) * risk.nav_reporting : null);
    const es99Amt =
      risk.var_es.es_99_reporting ??
      (risk.nav_reporting != null ? Math.abs(risk.var_es.es_99_pct) * risk.nav_reporting : null);
    const var95Pct = Math.abs(risk.var_es.var_95_pct);
    const es99Pct = Math.abs(risk.var_es.es_99_pct);

    if (breakdownMode === "position") {
      return [...pts]
        .sort((a, b) => b.risk_contribution_share - a.risk_contribution_share)
        .map((p) => {
          const cleanTags = filterDisplayTags(p.tags, showImportTags);
          return {
            id: p.ticker,
            label: p.ticker,
            sub: cleanTags.length > 0 ? cleanTags.slice(0, 3).map((t) => `#${t}`).join(" ") : p.sector || "",
            count: 1,
            mtm: p.mtm_reporting ?? null,
            weight: p.weight,
            riskShare: p.risk_contribution_share,
            ratio: p.risk_to_capital_ratio,
            compVar95Amt: var95Amt != null ? p.risk_contribution_share * Math.abs(var95Amt) : null,
            compVar95Pct: p.risk_contribution_share * var95Pct,
            compEs99Amt: es99Amt != null ? p.risk_contribution_share * Math.abs(es99Amt) : null,
            compEs99Pct: p.risk_contribution_share * es99Pct
          };
        });
    }

    const buckets = new Map<
      string,
      { count: number; mtm: number; hasMtm: boolean; weight: number; riskShare: number }
    >();
    for (const p of pts) {
      const cleanTags = filterDisplayTags(p.tags, showImportTags);
      const tagKeys = cleanTags.length > 0 ? cleanTags : ["Untagged"];
      for (const tg of tagKeys) {
        const cur = buckets.get(tg) ?? { count: 0, mtm: 0, hasMtm: false, weight: 0, riskShare: 0 };
        cur.count += 1;
        if (p.mtm_reporting != null) {
          cur.mtm += p.mtm_reporting;
          cur.hasMtm = true;
        }
        cur.weight += p.weight;
        cur.riskShare += p.risk_contribution_share;
        buckets.set(tg, cur);
      }
    }
    return Array.from(buckets.entries())
      .map(([tag, b]) => ({
        id: tag,
        label: tag === "Untagged" ? "Untagged" : `#${tag}`,
        sub: `${b.count} pos`,
        count: b.count,
        mtm: b.hasMtm ? b.mtm : null,
        weight: b.weight,
        riskShare: b.riskShare,
        ratio: Math.abs(b.weight) > 1e-4 ? b.riskShare / Math.abs(b.weight) : 0,
        compVar95Amt: var95Amt != null ? b.riskShare * Math.abs(var95Amt) : null,
        compVar95Pct: b.riskShare * var95Pct,
        compEs99Amt: es99Amt != null ? b.riskShare * Math.abs(es99Amt) : null,
        compEs99Pct: b.riskShare * es99Pct
      }))
      .sort((a, b) => b.riskShare - a.riskShare);
  }, [risk, pts, breakdownMode, showImportTags]);

  return (
    <div className="wm-risk-tab">
      <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 12 }}>
        <span className="muted">
          {lang === "ja"
            ? "28ファクター Ledoit–Wolf 構造共分散 · 銘柄別限界リスク寄与 · 逆ストレステスト"
            : "28-factor Ledoit–Wolf structural covariance · Euler MCTR/CCTR · Reverse stress"}
        </span>
        <div className="wm-inline-row">
          <select
            aria-label={lang === "ja" ? "VaRホライズン" : "VaR horizon"}
            value={varHorizonWeeks}
            onChange={(e) => setVarHorizonWeeks(Number(e.target.value))}
          >
            <option value={1}>VaR: 1W</option>
            <option value={4}>VaR: 1M (4W)</option>
            <option value={13}>VaR: 3M (13W)</option>
          </select>
          {onOpenVarStudio ? (
            <button type="button" className="primary-button" onClick={onOpenVarStudio}>
              {lang === "ja" ? "1W モンテカルロ VaR スタジオ →" : "Open 1W MC VaR Studio →"}
            </button>
          ) : null}
          <button type="button" className="ghost-button" disabled={busy} onClick={() => void loadRisk()}>
            <RefreshCw size={14} /> {lang === "ja" ? "再計算" : "Recalculate"}
          </button>
        </div>
      </div>

      {error ? <p className="down">{error}</p> : null}

      {risk ? (() => {
        const sortedPts = [...pts].sort((a, b) => b.risk_contribution_share - a.risk_contribution_share);
        const top1 = sortedPts[0] ?? null;
        const top2Share = sortedPts.slice(0, 2).reduce((acc, p) => acc + p.risk_contribution_share, 0);
        const unmodeledW = risk.coverage?.unmodeled_weight ?? 0;
        const proxyW = risk.coverage?.proxy_modeled_weight ?? 0;
        const modelCov = (risk.coverage?.direct_modeled_weight ?? 0) + proxyW;
        const picked =
          (selectedScatterTicker ? pts.find((p) => p.ticker === selectedScatterTicker) : null) ??
          top1;
        const leadHeadline = top1
          ? lang === "ja"
            ? `${top1.ticker} が資本比率 ${fmtPct(top1.weight, 1)} に対してポートフォリオリスクの ${fmtPct(top1.risk_contribution_share, 1)}（${Number.isFinite(top1.risk_to_capital_ratio) ? `${top1.risk_to_capital_ratio.toFixed(2)}×` : "—"}）を占有しています。上位2銘柄でリスクの ${fmtPct(top2Share, 1)}。`
            : `${top1.ticker} drives ${fmtPct(top1.risk_contribution_share, 1)} of portfolio risk on ${fmtPct(top1.weight, 1)} of capital (${Number.isFinite(top1.risk_to_capital_ratio) ? `${top1.risk_to_capital_ratio.toFixed(2)}×` : "—"} risk-to-capital). Top 2 holdings account for ${fmtPct(top2Share, 1)} of modeled risk.`
          : lang === "ja"
            ? "モデル対象銘柄のリスク分解データがありません。"
            : "No modeled holdings available for risk decomposition.";
        return (
        <>
          <div className="risk-lead-banner">
            <p className="risk-lead-statement">{leadHeadline}</p>
            <div className="risk-provenance-inline muted">
              <span>{horizonLabel} · 95%/99%</span>
              <span>28-factor Ledoit–Wolf · {risk.var_es.sample_weeks}W sample</span>
              <span>
                {lang === "ja" ? "モデルカバー" : "Modeled"}: <strong>{fmtCoveragePct(modelCov)}</strong>
                {proxyW > 0.005 ? ` (${fmtCoveragePct(proxyW)} proxy)` : ""}
                {unmodeledW > 0.005 ? ` · ${fmtCoveragePct(unmodeledW)} ${lang === "ja" ? "未モデル" : "excluded"}` : ""}
              </span>
              <span>{ccy} · {risk.run_manifest?.effective_factor_date || risk.as_of_date}</span>
              {risk.valuation_unresolved ? (
                <span className="down">
                  <strong>{lang === "ja" ? "未解決の集計重複あり" : "Unresolved household overlap"}</strong>
                </span>
              ) : null}
            </div>
          </div>

          <div className="wm-strip">
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "年率ボラティリティ" : "Annualized Vol"}</span>
              <span className="wm-kpi-val">{fmtPct(risk.annualized_vol, 1)}</span>
              <span className="wm-kpi-sub">
                {lang === "ja"
                  ? `要因 ${fmtPct(risk.systematic_variance_share, 0)} / 固有 ${fmtPct(risk.idiosyncratic_variance_share, 0)}`
                  : `Factor ${fmtPct(risk.systematic_variance_share, 0)} · Idio ${fmtPct(risk.idiosyncratic_variance_share, 0)}`}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{horizonLabel} VaR / ES (95% · {ccy})</span>
              <span className="wm-kpi-val down">
                {fmtPct(-Math.abs(risk.var_es.var_95_pct), 1)} / {fmtPct(-Math.abs(risk.var_es.es_95_pct), 1)}
              </span>
              <span className="wm-kpi-sub">
                {risk.var_es.es_95_reporting != null
                  ? `ES95 ${fmtSignedMoney(-Math.abs(risk.var_es.es_95_reporting), ccy, true)} · ES99 ${fmtPct(-Math.abs(risk.var_es.es_99_pct), 1)}`
                  : `ES99 ${fmtPct(-Math.abs(risk.var_es.es_99_pct), 1)}`}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "実効銘柄数 (リスク)" : "Risk Breadth"}</span>
              <span className="wm-kpi-val">
                {Number.isFinite(risk.concentration?.effective_n_risk)
                  ? risk.concentration.effective_n_risk.toFixed(1)
                  : "—"}
              </span>
              <span className="wm-kpi-sub">
                Cap Eff-N:{" "}
                {Number.isFinite(risk.concentration?.effective_n_weights)
                  ? risk.concentration.effective_n_weights.toFixed(1)
                  : "—"}{" "}
                · Div:{" "}
                {Number.isFinite(risk.diversification_ratio)
                  ? `${risk.diversification_ratio.toFixed(2)}×`
                  : "—"}
              </span>
            </div>
          </div>

          {/* Primary Paired View: Capital vs Risk Scatterplot (Left) + Synchronized Ranked Driver Table (Right) */}
          <div className="wm-grid-2">
            {/* Risk vs Capital Scatter Plot */}
            <div className="result-card">
              <h4>
                {lang === "ja"
                  ? "リスク寄与 vs 資本配分 (バブル＝時価)"
                  : "Risk Contribution vs. Capital Weight"}
              </h4>
              <p className="muted" style={{ fontSize: "0.78rem", marginTop: 0 }}>
                {lang === "ja"
                  ? "対角線より上の銘柄は、保有比率以上にリスクを支配しています。点または右表を選択すると連動します。"
                  : "Above the diagonal = risk exceeds capital share. Select any point or table row to inspect."}
              </p>
              {pts.length > 0 ? (
                (() => {
                  const W = 440;
                  const H = 260;
                  const pad = { l: 46, r: 18, t: 16, b: 36 };
                  const maxAxis = Math.max(
                    0.15,
                    ...pts.map((p) => Math.max(Math.abs(p.weight), Math.abs(p.risk_contribution_share)))
                  ) * 1.12;
                  const sx = scaleLinear().domain([0, maxAxis]).range([pad.l, W - pad.r]);
                  const sy = scaleLinear().domain([0, maxAxis]).range([H - pad.b, pad.t]);
                  const maxVal = Math.max(1, ...pts.map((p) => Math.abs(p.mtm_reporting ?? p.weight)));
                  const ticks = sx.ticks(4);
                  return (
                    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="group" aria-label="Risk vs Capital">
                      {ticks.map((tk) => (
                        <g key={tk}>
                          <line x1={sx(tk)} y1={pad.t} x2={sx(tk)} y2={H - pad.b} stroke="var(--line)" strokeWidth={0.6} />
                          <line x1={pad.l} y1={sy(tk)} x2={W - pad.r} y2={sy(tk)} stroke="var(--line)" strokeWidth={0.6} />
                          <text x={sx(tk)} y={H - pad.b + 13} fontSize={8.5} fill="var(--muted)" textAnchor="middle">
                            {fmtPct(tk, 0)}
                          </text>
                          <text x={pad.l - 5} y={sy(tk) + 3} fontSize={8.5} fill="var(--muted)" textAnchor="end">
                            {fmtPct(tk, 0)}
                          </text>
                        </g>
                      ))}
                      <line
                        x1={sx(0)}
                        y1={sy(0)}
                        x2={sx(maxAxis)}
                        y2={sy(maxAxis)}
                        stroke="var(--line-strong)"
                        strokeDasharray="4 4"
                      />
                      <text
                        x={sx(maxAxis * 0.96)}
                        y={sy(maxAxis * 0.96) + 12}
                        fontSize={8}
                        fill="var(--muted)"
                        textAnchor="end"
                      >
                        Risk = Cap
                      </text>
                      {pts.map((p, idx) => {
                        const r = 4 + 12 * Math.sqrt(Math.abs(p.mtm_reporting ?? p.weight) / maxVal);
                        const over = p.risk_contribution_share > p.weight * 1.15;
                        const active = selectedScatterTicker === p.ticker;
                        const cx = sx(Math.max(0, p.weight));
                        const cy = sy(Math.max(0, p.risk_contribution_share));
                        const nearRight = cx + r + 58 > W - pad.r;
                        const labelX = nearRight ? cx - r - 4 : cx + r + 3;
                        const labelAnchor = nearRight ? "end" : "start";
                        const lowRiskSlot = p.risk_contribution_share < 0.01 ? (idx % 2 === 0 ? -7 : 8) : 3;
                        return (
                          <g
                            key={p.ticker}
                            tabIndex={0}
                            role="button"
                            aria-pressed={active}
                            aria-label={`${p.ticker}: weight ${fmtPct(p.weight, 1)}, risk share ${fmtPct(p.risk_contribution_share, 1)}`}
                            style={{ cursor: "pointer" }}
                            onClick={() =>
                              setSelectedScatterTicker((prev) => (prev === p.ticker ? null : p.ticker))
                            }
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                setSelectedScatterTicker((prev) => (prev === p.ticker ? null : p.ticker));
                              }
                            }}
                          >
                            <circle
                              cx={cx}
                              cy={cy}
                              r={active ? r + 2 : r}
                              fill={over ? "var(--down-soft)" : "var(--accent-soft)"}
                              stroke={active ? "var(--text)" : over ? "var(--down-text)" : "var(--accent)"}
                              strokeWidth={active ? 2.4 : 1.5}
                            >
                              <title>
                                {p.ticker}: Weight {fmtPct(p.weight, 1)} → Risk Share{" "}
                                {fmtPct(p.risk_contribution_share, 1)} (
                                {Number.isFinite(p.risk_to_capital_ratio)
                                  ? `${p.risk_to_capital_ratio.toFixed(2)}×`
                                  : "—"}
                                )
                              </title>
                            </circle>
                            {p.weight >= 0.05 || p.risk_contribution_share >= 0.08 || active ? (
                              <text
                                x={labelX}
                                y={cy + lowRiskSlot}
                                textAnchor={labelAnchor}
                                fontSize={9.5}
                                fontWeight={active ? 700 : 400}
                                fill="var(--text)"
                              >
                                {p.ticker}
                              </text>
                            ) : null}
                          </g>
                        );
                      })}
                      <text x={W / 2} y={H - 6} fontSize={10} fill="var(--muted)" textAnchor="middle">
                        {lang === "ja" ? "資本ウェイト (%)" : "Portfolio Capital Weight"}
                      </text>
                      <text
                        x={12}
                        y={H / 2}
                        fontSize={10}
                        fill="var(--muted)"
                        textAnchor="middle"
                        transform={`rotate(-90 12 ${H / 2})`}
                      >
                        {lang === "ja" ? "リスク寄与 (%)" : "Risk Contribution"}
                      </text>
                    </svg>
                  );
                })()
              ) : (
                <p className="muted">—</p>
              )}
              {picked ? (
                <div className="wm-drawer-box" style={{ marginTop: 8, padding: "8px 10px", fontSize: "0.79rem" }}>
                  <div className="wm-inline-row" style={{ justifyContent: "space-between", gap: 6 }}>
                    <strong>
                      <code>{picked.ticker}</code> — {picked.label}
                    </strong>
                    <div className="wm-inline-row" style={{ gap: 6 }}>
                      {onStressExposure ? (
                        <button
                          type="button"
                          className="primary-button"
                          style={{ padding: "3px 9px", fontSize: "0.74rem" }}
                          onClick={() =>
                            onStressExposure(picked.ticker, picked.account ?? null, {
                              combinedAccountsLabel: picked.account ?? null,
                              fromRisk: true
                            })
                          }
                        >
                          {lang === "ja" ? `${picked.ticker} をストレス検証 →` : `Stress ${picked.ticker} →`}
                        </button>
                      ) : null}
                      {onDrillToTicker ? (
                        <button
                          type="button"
                          className="ghost-button"
                          style={{ padding: "3px 8px", fontSize: "0.74rem" }}
                          onClick={() => onDrillToTicker(picked.ticker)}
                        >
                          {lang === "ja" ? "保有詳細 →" : "Inspect →"}
                        </button>
                      ) : null}
                    </div>
                  </div>
                  {focusedSelection &&
                  focusedSelection.ticker.toUpperCase() === picked.ticker.toUpperCase() &&
                  focusedSelection.accountLabel ? (
                    <div
                      className="wm-inline-row"
                      style={{ gap: 6, flexWrap: "wrap", marginTop: 6, marginBottom: 4 }}
                      data-testid="risk-selection-vs-scope"
                    >
                      <span className="meta-pill" data-testid="risk-selected-position-badge">
                        {lang === "ja"
                          ? `選択ポジション · ${focusedSelection.accountLabel}${focusedSelection.weightPct != null ? ` (${fmtPct(focusedSelection.weightPct, 1)})` : ""}${focusedSelection.dailyPnlText ? ` · ${focusedSelection.dailyPnlText}` : ""}`
                          : `Selected position · ${focusedSelection.accountLabel}${focusedSelection.weightPct != null ? ` (${fmtPct(focusedSelection.weightPct, 1)})` : ""}${focusedSelection.dailyPnlText ? ` · ${focusedSelection.dailyPnlText}` : ""}`}
                      </span>
                      {picked.account &&
                      picked.account.toLowerCase() !== focusedSelection.accountLabel.toLowerCase() ? (
                        <span className="meta-pill" data-testid="risk-calculation-scope-note">
                          {lang === "ja"
                            ? `リスク計算範囲: 合算口座（${picked.account} · 資本 ${fmtPct(picked.weight, 1)} / リスク ${fmtPct(picked.risk_contribution_share, 1)}）`
                            : `Risk measured across accounts (${picked.account} · ${fmtPct(picked.weight, 1)} capital, ${fmtPct(picked.risk_contribution_share, 1)} risk)`}
                        </span>
                      ) : null}
                    </div>
                  ) : null}
                  <p style={{ margin: "5px 0 4px" }}>
                    {picked.risk_coverage_status === "unmodeled"
                      ? lang === "ja"
                        ? `${picked.ticker} は資本比率 ${fmtPct(picked.weight, 1)} の非モデル資産（現金等）のため、株式ファクター共分散からは除外されています。`
                        : `${picked.ticker} represents ${fmtPct(picked.weight, 1)} of capital and is excluded from equity factor covariance (${picked.pricing_status || "unmodeled"}).`
                      : lang === "ja"
                        ? `資本比率 ${fmtPct(picked.weight, 1)} に対しリスク寄与 ${fmtPct(picked.risk_contribution_share, 1)}（${Number.isFinite(picked.risk_to_capital_ratio) ? `${picked.risk_to_capital_ratio.toFixed(2)}×` : "—"}）${picked.risk_proxy_summary ? ` · プロキシ: ${picked.risk_proxy_summary}` : ""}${picked.account ? ` · ${picked.account}` : ""}。`
                        : `Holds ${fmtPct(picked.weight, 1)} of capital while contributing ${fmtPct(picked.risk_contribution_share, 1)} of risk (${Number.isFinite(picked.risk_to_capital_ratio) ? `${picked.risk_to_capital_ratio.toFixed(2)}×` : "—"})${picked.risk_proxy_summary ? ` · Proxy: ${picked.risk_proxy_summary}` : ""}${picked.account ? ` · ${picked.account}` : ""}.`}
                  </p>
                </div>
              ) : null}
            </div>

            {/* Synchronized Ranked Risk Contribution Table */}
            <div className="result-card">
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
                <h4 style={{ margin: 0 }}>
                  {lang === "ja"
                    ? `リスク寄与ランキング (${horizonLabel})`
                    : `Ranked Risk Drivers (${horizonLabel})`}
                </h4>
                <div className="wm-inline-row" style={{ gap: 4 }}>
                  <button
                    type="button"
                    className={`wm-tab${breakdownMode === "position" ? " is-active" : ""}`}
                    onClick={() => setBreakdownMode("position")}
                  >
                    {lang === "ja" ? "銘柄" : "Positions"}
                  </button>
                  <button
                    type="button"
                    className={`wm-tab${breakdownMode === "tag" ? " is-active" : ""}`}
                    onClick={() => setBreakdownMode("tag")}
                  >
                    {lang === "ja" ? "タグ" : "Tags"}
                  </button>
                  <button
                    type="button"
                    className={`wm-tab${breakdownUnit === "amt" ? " is-active" : ""}`}
                    onClick={() => setBreakdownUnit("amt")}
                  >
                    {ccy}
                  </button>
                  <button
                    type="button"
                    className={`wm-tab${breakdownUnit === "pct" ? " is-active" : ""}`}
                    onClick={() => setBreakdownUnit("pct")}
                  >
                    %
                  </button>
                </div>
              </div>
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{breakdownMode === "tag" ? (lang === "ja" ? "タグ" : "Tag") : "Ticker"}</th>
                      <th className="num">{lang === "ja" ? "資本" : "Cap"}</th>
                      <th className="num">{lang === "ja" ? "リスク" : "Risk"}</th>
                      <th className="num">Ratio</th>
                      <th className="num">Comp ES99</th>
                    </tr>
                  </thead>
                  <tbody>
                    {breakdownRows.slice(0, 12).map((r) => {
                      const isRowSel = breakdownMode === "position" && picked?.ticker === r.id;
                      return (
                        <tr
                          key={r.id}
                          className={isRowSel ? "is-selected-row" : undefined}
                          tabIndex={breakdownMode === "position" ? 0 : undefined}
                          style={{ cursor: breakdownMode === "position" ? "pointer" : "default" }}
                          aria-selected={isRowSel}
                          onClick={() => {
                            if (breakdownMode === "position") setSelectedScatterTicker(r.id);
                          }}
                          onKeyDown={(e) => {
                            if (breakdownMode === "position" && (e.key === "Enter" || e.key === " ")) {
                              e.preventDefault();
                              setSelectedScatterTicker(r.id);
                            }
                          }}
                        >
                          <td>
                            <strong>{r.label}</strong>
                            {r.sub ? <div className="muted" style={{ fontSize: "0.72rem" }}>{r.sub}</div> : null}
                          </td>
                          <td className="num">{fmtPct(r.weight, 1)}</td>
                          <td className="num"><strong>{fmtPct(r.riskShare, 1)}</strong></td>
                          <td className={`num ${r.ratio > 1.25 ? "down" : ""}`}>
                            {Number.isFinite(r.ratio) ? `${r.ratio.toFixed(2)}×` : "—"}
                          </td>
                          <td className="num down">
                            {breakdownUnit === "amt" && r.compEs99Amt != null
                              ? fmtMoney(r.compEs99Amt, ccy, true)
                              : fmtPct(r.compEs99Pct, 2)}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          </div>

          {/* Secondary Risk Details (Correlation, Dual Bars, Tag filter) on demand */}
          <details className="overview-secondary-details" style={{ marginBottom: 14 }}>
            <summary className="overview-secondary-summary">
              <span>{lang === "ja" ? "相関ヒートマップ・資本vsリスク棒グラフ" : "Correlation matrix & capital vs risk bars"}</span>
              <span className="muted">
                {corrTickers.length >= 2
                  ? `${lang === "ja" ? "平均相関" : "Avg corr"} ${risk.correlation.avg_pairwise_correlation.toFixed(2)}`
                  : ""}
              </span>
            </summary>
            <div className="overview-secondary-body">
              <div className="wm-grid-2">
                <div className="result-card">
                  <h4>{lang === "ja" ? "クラスター相関ヒートマップ" : "Clustered Correlation Matrix"}</h4>
                  {corrTickers.length >= 2 ? (
                    (() => {
                      const n = Math.min(corrTickers.length, 14);
                      const cell = 24;
                      const labelW = 62;
                      const size = labelW + n * cell + 28;
                      return (
                        <svg
                          className="wm-svg"
                          viewBox={`0 0 ${size} ${size}`}
                          role="img"
                          aria-label="Clustered Correlation Matrix"
                        >
                          {corrTickers.slice(0, n).map((t, i) => (
                            <g key={t}>
                              <text x={labelW - 4} y={labelW + i * cell + cell * 0.65} fontSize={8.5} fill="var(--text-2)" textAnchor="end">
                                {t.slice(0, 8)}
                              </text>
                              <text
                                x={labelW + i * cell + cell * 0.5}
                                y={labelW - 5}
                                fontSize={8.5}
                                fill="var(--text-2)"
                                textAnchor="start"
                                transform={`rotate(-45 ${labelW + i * cell + cell * 0.5} ${labelW - 5})`}
                              >
                                {t.slice(0, 8)}
                              </text>
                              {corrTickers.slice(0, n).map((t2, j) => {
                                const v = corrMat[i]?.[j] ?? 0;
                                const alpha = Math.min(0.85, Math.abs(v) * 0.85);
                                const fill =
                                  v >= 0
                                    ? `color-mix(in srgb, var(--accent) ${Math.round(alpha * 100)}%, var(--surface))`
                                    : `color-mix(in srgb, var(--down-text) ${Math.round(alpha * 100)}%, var(--surface))`;
                                return (
                                  <rect key={`${t}-${t2}`} x={labelW + j * cell + 1} y={labelW + i * cell + 1} width={cell - 2} height={cell - 2} rx={3} fill={fill}>
                                    <title>{t} × {t2}: {v.toFixed(2)}</title>
                                  </rect>
                                );
                              })}
                            </g>
                          ))}
                        </svg>
                      );
                    })()
                  ) : (
                    <p className="muted">
                      {lang === "ja" ? "相関計算には2銘柄以上が必要です。" : "Need 2+ modeled holdings for correlation matrix."}
                    </p>
                  )}
                </div>

                {breakdownRows.length > 0 ? (
                  <div className="result-card">
                    <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 6 }}>
                      <h4 style={{ margin: 0 }}>{lang === "ja" ? "資本比率 vs リスク占有率" : "Capital vs Risk Share"}</h4>
                      <label className="wm-check-label" style={{ fontSize: "0.74rem" }}>
                        <input
                          type="checkbox"
                          checked={showImportTags}
                          onChange={(e) => setShowImportTags(e.target.checked)}
                        />
                        {lang === "ja" ? "取込タグ表示" : "Show import tags"}
                      </label>
                    </div>
                    {(() => {
                      const top = breakdownRows.slice(0, 8);
                      const W = 520;
                      const rowH = 26;
                      const pad = { l: 92, r: 120, t: 20, b: 8 };
                      const H = pad.t + top.length * rowH + pad.b;
                      const maxP = Math.max(0.15, ...top.map((r) => Math.max(Math.abs(r.weight), Math.abs(r.riskShare)))) * 1.1;
                      const sx = scaleLinear().domain([0, maxP]).range([pad.l, W - pad.r]);
                      return (
                        <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Capital Weight vs Risk Share">
                          {top.map((r, idx) => {
                            const y = pad.t + idx * rowH;
                            const wCap = Math.max(1, sx(Math.max(0, r.weight)) - pad.l);
                            const wRisk = Math.max(1, sx(Math.max(0, r.riskShare)) - pad.l);
                            const hot = r.ratio > 1.25;
                            return (
                              <g key={r.id}>
                                <text x={pad.l - 8} y={y + 15} fontSize={10} fontWeight={500} fill="var(--text)" textAnchor="end">
                                  {r.label.slice(0, 12)}
                                </text>
                                <rect x={pad.l} y={y + 3} width={wCap} height={7} rx={2} fill="var(--muted)" opacity={0.48} />
                                <rect x={pad.l} y={y + 12} width={wRisk} height={9} rx={2} fill={hot ? "var(--down)" : "var(--accent)"} opacity={0.85} />
                                <text x={W - 6} y={y + 16} fontSize={9.5} fill={hot ? "var(--down)" : "var(--text-2)"} textAnchor="end">
                                  {fmtPct(r.riskShare, 1)} · {Number.isFinite(r.ratio) ? `${r.ratio.toFixed(2)}×` : "—"}
                                </text>
                              </g>
                            );
                          })}
                        </svg>
                      );
                    })()}
                  </div>
                ) : null}
              </div>
            </div>
          </details>

          {risk.overlapping_exposures.length > 0 ? (
            <div className="result-card" style={{ marginBottom: 14 }}>
              <h4>
                <AlertTriangle size={14} style={{ verticalAlign: "middle", marginRight: 5 }} />
                {lang === "ja" ? "口座横断の重複エクスポージャー" : "Cross-Account Overlapping Holdings"}
              </h4>
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Ticker</th>
                      <th className="num">{lang === "ja" ? "合計比率" : "Total Weight"}</th>
                      <th className="num">{lang === "ja" ? "合計時価" : "Total MTM"}</th>
                      <th>{lang === "ja" ? "内訳" : "Accounts"}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {risk.overlapping_exposures.map((ov) => (
                      <tr key={ov.ticker}>
                        <td>
                          <code>{ov.ticker}</code>
                        </td>
                        <td className="num">{fmtPct(ov.total_weight, 1)}</td>
                        <td className="num">{fmtMoney(ov.total_mtm_reporting, ccy)}</td>
                        <td>{ov.portfolios.join(" · ") || ov.accounts.join(" · ")}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}
        </>
      );
      })() : null}

      {/* Reverse Stress Test */}
      <div className="result-card" style={{ marginBottom: 14 }}>
        <div className="wm-inline-row" style={{ justifyContent: "space-between" }}>
          <div>
            <h4 style={{ margin: 0 }}>
              {lang === "ja" ? "逆ストレステスト (最小マハラノビス距離ショック)" : "Reverse Stress Test"}
            </h4>
            <p className="muted" style={{ margin: "2px 0 8px", fontSize: "0.78rem" }}>
              {lang === "ja"
                ? "指定損失率を引き起こす最小マハラノビス距離のファクターショック組み合わせを逆算します。"
                : "Solve for the minimum-Mahalanobis-distance factor-shock vector matching your chosen loss threshold."}
            </p>
          </div>
          <div className="wm-inline-row">
            <label className="wm-inline-row" style={{ fontSize: "0.8rem" }}>
              <span>{lang === "ja" ? "目標損失 (%)" : "Target loss (%)"}</span>
              <input
                type="number"
                min="2"
                max="80"
                step="1"
                value={targetLossPct}
                onChange={(e) => setTargetLossPct(e.target.value)}
                style={{ width: 68 }}
              />
            </label>
            <button
              type="button"
              className="primary-button"
              disabled={revBusy}
              onClick={() => void handleRunReverse()}
            >
              <Play size={14} /> {revBusy ? "…" : lang === "ja" ? "逆算実行" : "Solve"}
            </button>
          </div>
        </div>
        {revResult ? (
          <>
            <div className="wm-mtm-bar">
              <span>
                {lang === "ja" ? "達成損失" : "Achieved Loss"}:{" "}
                <strong className="down">
                  {fmtPct(revResult.achieved_loss_pct, 1, true)} (
                  {fmtSignedMoney(revResult.achieved_loss_reporting, ccy)})
                </strong>
              </span>
              <span>
                {lang === "ja" ? "期間" : "Horizon"}: <strong>{revResult.horizon_weeks}W</strong>
              </span>
              <span>
                Mahalanobis: <strong>{revResult.mahalanobis_distance.toFixed(2)}σ</strong> (
                {revResult.plausibility_label})
              </span>
              {revResult.remaining_liquid_assets != null ? (
                <span>
                  {lang === "ja" ? "残存流動資産" : "Remaining Liquid"}:{" "}
                  <strong>{fmtMoney(revResult.remaining_liquid_assets, ccy)}</strong>
                </span>
              ) : null}
            </div>
            <div className="wm-inline-row">
              {Object.entries(revResult.factor_shocks)
                .slice(0, 8)
                .map(([factor, shock]) => (
                  <span key={factor} className="wm-tag-pill">
                    <code>{factor}</code> {formatFactorShock(factor, shock, undefined, 1)} (P&L{" "}
                    {fmtPct(revResult.factor_pnl_contributions[factor] ?? 0, 1, true)})
                  </span>
                ))}
            </div>
          </>
        ) : null}
      </div>

      {/* Multi-Book Scenario Comparison Matrix */}
      <div className="result-card">
        <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
          <h4 style={{ margin: 0 }}>
            {lang === "ja" ? "ポートフォリオ横断ストレス比較マトリクス" : "Multi-Book Stress Comparison Matrix"}
          </h4>
          <div className="wm-inline-row">
            <button
              type="button"
              className={`wm-tab${matrixUnit === "amt" ? " is-active" : ""}`}
              onClick={() => setMatrixUnit("amt")}
            >
              {ccy}
            </button>
            <button
              type="button"
              className={`wm-tab${matrixUnit === "pct" ? " is-active" : ""}`}
              onClick={() => setMatrixUnit("pct")}
            >
              %
            </button>
            <button
              type="button"
              className="ghost-button"
              disabled={matrixBusy}
              onClick={() => void handleRunMatrix()}
            >
              <Play size={14} /> {matrixBusy ? "…" : lang === "ja" ? "マトリクス生成" : "Compare books"}
            </button>
          </div>
        </div>
        {matrixRows.length > 0 ? (
          (() => {
            const cols = matrixRows[0]?.cells ?? [];
            return (
              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{lang === "ja" ? "ブック / グループ" : "Book / Group"}</th>
                      <th className="num">NAV</th>
                      {cols.map((c) => (
                        <th key={c.scenario_key} className="num">
                          {c.scenario_name}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {matrixRows.map((row) => (
                      <tr key={row.scope_label}>
                        <td>
                          <strong>{row.scope_label}</strong>
                        </td>
                        <td className="num">{fmtMoney(row.starting_nav, row.reporting_currency, true)}</td>
                        {row.cells.map((cell) => (
                          <td
                            key={cell.scenario_key}
                            className={`num ${cell.pnl_pct < -0.001 ? "down" : cell.pnl_pct > 0.001 ? "up" : ""}`}
                          >
                            {matrixUnit === "amt"
                              ? fmtSignedMoney(cell.pnl_reporting, row.reporting_currency, true)
                              : fmtPct(cell.pnl_pct, 1, true)}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            );
          })()
        ) : (
          <p className="muted">
            {lang === "ja"
              ? "「マトリクス生成」を押すと保存済みグループと各ポートフォリオの9シナリオ損失を一覧比較します。"
              : "Click Compare books to evaluate all saved groups and portfolios across the 9 stress scenarios side by side."}
          </p>
        )}
      </div>
    </div>
  );
}
