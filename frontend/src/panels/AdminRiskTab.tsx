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
  UnifiedPortfolioSelector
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
  const [selectedScatterTicker, setSelectedScatterTicker] = useState<string | null>(null);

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

      {risk ? (
        <>
          {risk.run_manifest ? (
            <div className="wm-mtm-bar" style={{ marginBottom: 10, fontSize: "0.76rem" }}>
              <span>
                <strong>{risk.scope_label}</strong> · {ccy}
              </span>
              {risk.run_manifest.effective_pricing_date ? (
                <span>
                  {lang === "ja" ? "時価" : "Pricing"}: <code>{risk.run_manifest.effective_pricing_date}</code>
                </span>
              ) : null}
              {risk.run_manifest.effective_fx_date ? (
                <span>
                  FX: <code>{risk.run_manifest.effective_fx_date}</code>
                </span>
              ) : null}
              <span>
                {lang === "ja" ? "ファクター" : "Factor bar"}:{" "}
                <code>{risk.run_manifest.effective_factor_date || risk.as_of_date}</code>
              </span>
              <span>
                {lang === "ja" ? "直接/プロキシ/未モデル" : "Direct / Proxy / Unmodeled"}:{" "}
                <strong>{fmtCoveragePct(risk.coverage.direct_modeled_weight)}</strong> /{" "}
                <strong>{fmtCoveragePct(risk.coverage.proxy_modeled_weight)}</strong> /{" "}
                <strong>{fmtCoveragePct(risk.coverage.unmodeled_weight)}</strong>
              </span>
              {risk.valuation_unresolved ? (
                <span className="down">
                  <strong>
                    {lang === "ja" ? "未解決の集計重複あり" : "Unresolved household overlap"}
                  </strong>
                </span>
              ) : null}
              {(risk.run_manifest?.affected_instruments?.length ?? 0) > 0 ? (
                <span className="muted">
                  {lang === "ja" ? "注意銘柄" : "Affected"}:{" "}
                  {risk.run_manifest!.affected_instruments!.map((n) => n.ticker).join(", ")}
                </span>
              ) : null}
            </div>
          ) : null}
          <div className="wm-strip">
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "年率ボラティリティ" : "Annualized Vol"}</span>
              <span className="wm-kpi-val">{fmtPct(risk.annualized_vol, 1)}</span>
              <span className="wm-kpi-sub">
                {lang === "ja"
                  ? `分散比率: 要因 ${fmtPct(risk.systematic_variance_share, 0)} / 固有 ${fmtPct(risk.idiosyncratic_variance_share, 0)} (固有ボラ ${fmtPct(risk.specific_vol, 1)})`
                  : `Var share: Factor ${fmtPct(risk.systematic_variance_share, 0)} · Idio ${fmtPct(risk.idiosyncratic_variance_share, 0)} (spec vol ${fmtPct(risk.specific_vol, 1)})`}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{horizonLabel} VaR / ES (95%)</span>
              <span className="wm-kpi-val down">
                {fmtPct(-Math.abs(risk.var_es.var_95_pct), 1)} / {fmtPct(-Math.abs(risk.var_es.es_95_pct), 1)}
              </span>
              <span className="wm-kpi-sub">
                {risk.var_es.es_95_reporting != null
                  ? `ES95: ${fmtSignedMoney(-Math.abs(risk.var_es.es_95_reporting), ccy, true)} · ES99: ${fmtPct(-Math.abs(risk.var_es.es_99_pct), 1)}`
                  : `99% ES: ${fmtPct(-Math.abs(risk.var_es.es_99_pct), 1)}`}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "集中度 (Top5 / HHI)" : "Concentration"}</span>
              <span className="wm-kpi-val">{fmtPct(risk.concentration.top_5_weight, 1)}</span>
              <span className="wm-kpi-sub">
                Eff-N: {risk.concentration.effective_n_weights.toFixed(1)} · Risk ENB:{" "}
                {risk.concentration.effective_n_risk.toFixed(1)}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "分散倍率 / カバー率" : "Diversification / Cov"}</span>
              <span className="wm-kpi-val">{risk.diversification_ratio.toFixed(2)}×</span>
              <span className="wm-kpi-sub">
                Model cov: {fmtCoveragePct(risk.coverage.direct_modeled_weight + risk.coverage.proxy_modeled_weight)}
              </span>
            </div>
          </div>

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
                  ? "対角線より上の銘柄は、保有比率以上にリスクを支配しています。"
                  : "Positions above the diagonal contribute disproportionately more risk than capital."}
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
                    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Risk vs Capital">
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
                      <text x={sx(maxAxis * 0.84)} y={sy(maxAxis * 0.87)} fontSize={8} fill="var(--muted)" textAnchor="end">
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
                                {fmtPct(p.risk_contribution_share, 1)} ({p.risk_to_capital_ratio.toFixed(2)}×)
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
              {(() => {
                const picked = selectedScatterTicker
                  ? pts.find((p) => p.ticker === selectedScatterTicker)
                  : null;
                if (!picked) return null;
                return (
                  <div className="wm-drawer-box" style={{ marginTop: 8, padding: "7px 10px", fontSize: "0.78rem" }}>
                    <div className="wm-inline-row" style={{ justifyContent: "space-between" }}>
                      <strong>
                        <code>{picked.ticker}</code> — {picked.label}
                      </strong>
                      {onDrillToTicker ? (
                        <button
                          type="button"
                          className="ghost-button"
                          style={{ padding: "2px 8px", fontSize: "0.74rem" }}
                          onClick={() => onDrillToTicker(picked.ticker)}
                        >
                          {lang === "ja" ? "保有詳細を開く →" : "Inspect holding →"}
                        </button>
                      ) : null}
                    </div>
                    <div className="wm-inline-row" style={{ gap: 10, marginTop: 4 }}>
                      <span>Cap Wt: <strong>{fmtPct(picked.weight, 1)}</strong></span>
                      <span>Risk Share: <strong className={picked.risk_to_capital_ratio > 1.25 ? "down" : ""}>{fmtPct(picked.risk_contribution_share, 1)} ({picked.risk_to_capital_ratio.toFixed(2)}×)</strong></span>
                      <span>MCTR: <strong>{fmtPct(picked.marginal_risk, 2)}</strong></span>
                      {picked.account ? <span className="muted">{picked.account}</span> : null}
                    </div>
                  </div>
                );
              })()}
            </div>

            {/* Clustered Correlation Heatmap */}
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
                          <text
                            x={labelW - 4}
                            y={labelW + i * cell + cell * 0.65}
                            fontSize={8.5}
                            fill="var(--text-2)"
                            textAnchor="end"
                          >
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
                              <rect
                                key={`${t}-${t2}`}
                                x={labelW + j * cell + 1}
                                y={labelW + i * cell + 1}
                                width={cell - 2}
                                height={cell - 2}
                                rx={3}
                                fill={fill}
                              >
                                <title>
                                  {t} × {t2}: {v.toFixed(2)}
                                </title>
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
          </div>

          {/* Position-Level & Tag-Grouped Risk + Component VaR/ES */}
          {breakdownRows.length > 0 ? (
            <div className="result-card" style={{ marginBottom: 14 }}>
              <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 8 }}>
                <div>
                  <h4 style={{ margin: 0 }}>
                    {lang === "ja"
                      ? `銘柄別・タグ別 リスク寄与 & ${horizonLabel} Component VaR / ES`
                      : `Position & Tag-Grouped Risk Contribution + ${horizonLabel} Component VaR / ES`}
                  </h4>
                  <p className="muted" style={{ margin: "2px 0 0", fontSize: "0.76rem" }}>
                    {breakdownMode === "tag"
                      ? lang === "ja"
                        ? "重複テーマ集計：複数タグ銘柄は各タグに計上されます（合計は非加算）。"
                        : "Overlapping thematic view: multi-tag positions count in each tag (non-additive across tags; portfolio VaR is never inflated)."
                      : lang === "ja"
                        ? "オイラー分解による個別銘柄のリスク占有率およびVaR/ES寄与額。"
                        : "Euler decomposition of structural risk share and proportional Component VaR 95% / ES 99%."}
                  </p>
                </div>
                <div className="wm-inline-row">
                  <label className="wm-check-label" style={{ fontSize: "0.74rem" }}>
                    <input
                      type="checkbox"
                      checked={showImportTags}
                      onChange={(e) => setShowImportTags(e.target.checked)}
                    />
                    {lang === "ja" ? "取込タグ表示" : "Show import tags"}
                  </label>
                  <button
                    type="button"
                    className={`wm-tab${breakdownMode === "position" ? " is-active" : ""}`}
                    onClick={() => setBreakdownMode("position")}
                  >
                    {lang === "ja" ? "銘柄別" : "By Position"}
                  </button>
                  <button
                    type="button"
                    className={`wm-tab${breakdownMode === "tag" ? " is-active" : ""}`}
                    onClick={() => setBreakdownMode("tag")}
                  >
                    {lang === "ja" ? "タグ・テーマ別" : "By Tag / Theme"}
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

              {/* Capital % vs Risk Share % Dual Bar Chart SVG */}
              {(() => {
                const top = breakdownRows.slice(0, 10);
                const W = 680;
                const rowH = 26;
                const pad = { l: 118, r: 155, t: 22, b: 8 };
                const H = pad.t + top.length * rowH + pad.b;
                const maxP = Math.max(0.15, ...top.map((r) => Math.max(Math.abs(r.weight), Math.abs(r.riskShare)))) * 1.1;
                const sx = scaleLinear().domain([0, maxP]).range([pad.l, W - pad.r]);
                return (
                  <svg
                    className="wm-svg"
                    style={{ marginBottom: 10 }}
                    viewBox={`0 0 ${W} ${H}`}
                    role="img"
                    aria-label="Capital Weight vs Risk Share"
                  >
                    <rect x={pad.l} y={6} width={9} height={7} rx={2} fill="var(--muted)" opacity={0.5} />
                    <text x={pad.l + 13} y={13} fontSize={8.5} fill="var(--muted)">Capital Wt %</text>
                    <rect x={pad.l + 96} y={6} width={9} height={7} rx={2} fill="var(--down)" opacity={0.85} />
                    <text x={pad.l + 109} y={13} fontSize={8.5} fill="var(--muted)">Risk / VaR Share %</text>
                    {top.map((r, idx) => {
                      const y = pad.t + idx * rowH;
                      const wCap = Math.max(1, sx(Math.max(0, r.weight)) - pad.l);
                      const wRisk = Math.max(1, sx(Math.max(0, r.riskShare)) - pad.l);
                      const hot = r.ratio > 1.25;
                      return (
                        <g key={r.id}>
                          <text x={pad.l - 8} y={y + 15} fontSize={10} fontWeight={500} fill="var(--text)" textAnchor="end">
                            {r.label.slice(0, 15)}
                          </text>
                          <rect x={pad.l} y={y + 3} width={wCap} height={7} rx={2} fill="var(--muted)" opacity={0.48} />
                          <rect
                            x={pad.l}
                            y={y + 12}
                            width={wRisk}
                            height={9}
                            rx={2}
                            fill={hot ? "var(--down)" : "var(--accent)"}
                            opacity={0.85}
                          />
                          <text
                            x={W - 8}
                            y={y + 16}
                            fontSize={9.5}
                            fill={hot ? "var(--down)" : "var(--text-2)"}
                            fontWeight={hot ? 600 : 400}
                            textAnchor="end"
                          >
                            {fmtPct(r.riskShare, 1)} · {r.ratio.toFixed(2)}×
                            {r.compEs99Amt != null ? ` · ES99 ${fmtMoney(r.compEs99Amt, ccy, true)}` : ""}
                          </text>
                        </g>
                      );
                    })}
                  </svg>
                );
              })()}

              <TableScroll>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{breakdownMode === "tag" ? (lang === "ja" ? "タグ" : "Tag") : "Ticker"}</th>
                      <th className="num">MTM</th>
                      <th className="num">{lang === "ja" ? "資本比率" : "Cap Wt"}</th>
                      <th className="num">{lang === "ja" ? "リスク寄与" : "Risk Share"}</th>
                      <th className="num">Risk / Cap</th>
                      <th className="num">{horizonLabel} Comp VaR 95%</th>
                      <th className="num">{horizonLabel} Comp ES 99%</th>
                    </tr>
                  </thead>
                  <tbody>
                    {breakdownRows.slice(0, 18).map((r) => (
                      <tr key={r.id}>
                        <td>
                          <strong>{r.label}</strong>
                          {r.sub ? <div className="muted" style={{ fontSize: "0.72rem" }}>{r.sub}</div> : null}
                        </td>
                        <td className="num">{r.mtm != null ? fmtMoney(r.mtm, ccy, true) : "—"}</td>
                        <td className="num">{fmtPct(r.weight, 1)}</td>
                        <td className="num"><strong>{fmtPct(r.riskShare, 1)}</strong></td>
                        <td className={`num ${r.ratio > 1.25 ? "down" : ""}`}>{r.ratio.toFixed(2)}×</td>
                        <td className="num down">
                          {breakdownUnit === "amt" && r.compVar95Amt != null
                            ? fmtMoney(r.compVar95Amt, ccy, true)
                            : fmtPct(r.compVar95Pct, 2)}
                        </td>
                        <td className="num down">
                          {breakdownUnit === "amt" && r.compEs99Amt != null
                            ? fmtMoney(r.compEs99Amt, ccy, true)
                            : fmtPct(r.compEs99Pct, 2)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableScroll>
            </div>
          ) : null}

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
      ) : null}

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
