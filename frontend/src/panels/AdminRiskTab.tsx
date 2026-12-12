/** Admin-only Enhanced Risk Analytics, Reverse Stress & Multi-Book Matrix (Phases 9 & 10). */
import { scaleLinear } from "d3-scale";
import { AlertTriangle, Play, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { ApiError } from "../api";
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
import { fmtMoney, fmtPct, fmtSignedMoney } from "../wealthFormat";

export function AdminRiskTab({
  selector,
  currency,
  savedPortfolios,
  groups,
  onForbidden
}: {
  selector: UnifiedPortfolioSelector;
  currency: string;
  savedPortfolios: SavedPortfolioRecord[];
  groups: PortfolioGroupRecord[];
  onForbidden?: () => void;
}) {
  const { lang } = useLanguage();
  const [risk, setRisk] = useState<RiskAnalyticsResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Reverse stress state
  const [targetLossPct, setTargetLossPct] = useState("15");
  const [revBusy, setRevBusy] = useState(false);
  const [revResult, setRevResult] = useState<ReverseStressResponse | null>(null);

  // Stress comparison matrix state
  const [matrixBusy, setMatrixBusy] = useState(false);
  const [matrixRows, setMatrixRows] = useState<StressMatrixRow[]>([]);
  const [matrixUnit, setMatrixUnit] = useState<"pct" | "amt">("amt");

  const selectorKey = JSON.stringify(selector);

  const loadRisk = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      const parsedSel = JSON.parse(selectorKey) as UnifiedPortfolioSelector;
      const r = await evaluateRiskAnalytics(parsedSel);
      setRisk(r);
    } catch (exc) {
      if (exc instanceof ApiError && exc.status === 403) onForbidden?.();
      setError(exc instanceof Error ? exc.message : "Failed to compute risk analytics.");
    } finally {
      setBusy(false);
    }
  }, [selectorKey, onForbidden]);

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
        horizon_weeks: 4.0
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
  const pts = risk?.risk_vs_capital ?? [];
  const corrTickers = risk?.correlation?.tickers ?? [];
  const corrMat = risk?.correlation?.matrix ?? [];

  return (
    <div className="wm-risk-tab">
      <div className="wm-inline-row" style={{ justifyContent: "space-between", marginBottom: 12 }}>
        <span className="muted">
          {lang === "ja"
            ? "28ファクター Ledoit–Wolf 構造共分散 · 銘柄別限界リスク寄与 · 逆ストレステスト"
            : "28-factor Ledoit–Wolf structural covariance · Euler MCTR/CCTR · Reverse stress"}
        </span>
        <button type="button" className="ghost-button" disabled={busy} onClick={() => void loadRisk()}>
          <RefreshCw size={14} /> {lang === "ja" ? "再計算" : "Recalculate"}
        </button>
      </div>

      {error ? <p className="down">{error}</p> : null}

      {risk ? (
        <>
          <div className="wm-strip">
            <div className="wm-kpi">
              <span className="wm-kpi-label">{lang === "ja" ? "年率ボラティリティ" : "Annualized Vol"}</span>
              <span className="wm-kpi-val">{fmtPct(risk.annualized_vol, 1)}</span>
              <span className="wm-kpi-sub">
                Factor {fmtPct(risk.systematic_variance_share, 0)} · Idio {fmtPct(risk.specific_vol, 1)}
              </span>
            </div>
            <div className="wm-kpi">
              <span className="wm-kpi-label">1M VaR / ES (95%)</span>
              <span className="wm-kpi-val down">
                {fmtPct(-Math.abs(risk.var_es.var_95_pct), 1)} / {fmtPct(-Math.abs(risk.var_es.es_95_pct), 1)}
              </span>
              <span className="wm-kpi-sub">
                {risk.var_es.es_95_reporting != null
                  ? `ES: ${fmtSignedMoney(-Math.abs(risk.var_es.es_95_reporting), ccy, true)}`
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
                Model cov: {fmtPct(risk.coverage.direct_modeled_weight + risk.coverage.proxy_modeled_weight, 0)}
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
                  return (
                    <svg className="wm-svg" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="Risk vs Capital">
                      <line
                        x1={sx(0)}
                        y1={sy(0)}
                        x2={sx(maxAxis)}
                        y2={sy(maxAxis)}
                        stroke="var(--line-strong)"
                        strokeDasharray="4 4"
                      />
                      {pts.map((p) => {
                        const r = 4 + 12 * Math.sqrt(Math.abs(p.mtm_reporting ?? p.weight) / maxVal);
                        const over = p.risk_contribution_share > p.weight * 1.15;
                        return (
                          <g key={p.ticker}>
                            <circle
                              cx={sx(Math.max(0, p.weight))}
                              cy={sy(Math.max(0, p.risk_contribution_share))}
                              r={r}
                              fill={over ? "var(--down-soft)" : "var(--accent-soft)"}
                              stroke={over ? "var(--down-text)" : "var(--accent)"}
                              strokeWidth={1.5}
                            >
                              <title>
                                {p.ticker}: Weight {fmtPct(p.weight, 1)} → Risk Share{" "}
                                {fmtPct(p.risk_contribution_share, 1)} ({p.risk_to_capital_ratio.toFixed(2)}×)
                              </title>
                            </circle>
                            {p.weight >= 0.05 || p.risk_contribution_share >= 0.08 ? (
                              <text
                                x={sx(Math.max(0, p.weight)) + r + 3}
                                y={sy(Math.max(0, p.risk_contribution_share)) + 3}
                                fontSize={9.5}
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
                ? "指定損失率を引き起こす最も蓋然性の高いファクターショックの組み合わせを逆算します。"
                : "Find the most plausible factor-shock combination that produces your chosen loss threshold."}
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
                    <code>{factor}</code> {fmtPct(shock, 1, true)} (P&L{" "}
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
