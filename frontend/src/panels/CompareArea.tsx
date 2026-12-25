import { useMemo, useState } from "react";
import type { ReactNode } from "react";
import { ArrowLeftRight, ExternalLink, Sparkles } from "lucide-react";
import {
  formatCurrency,
  signedPercent as signedPct,
  formatSignedCurrency,
  selectedFactorAttribution,
  selectMainAttribution
} from "../charts";
import { factorDisplayName, formatFactorShock } from "../factors";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import { comparisonEntries } from "../state/compareHistory";
import type { LocalSavedScenario } from "../localLibrary";
import type { FactorMetadataMap, ScenarioResult, ScenarioRunResponse } from "../types";

export interface SessionRunEntry {
  id: string;
  label: string;
  capturedAt: string;
  envelope: ScenarioRunResponse;
  canonical?: ScenarioResult | null;
}

function signedPp(value: number): string {
  const pp = value * 100;
  return `${pp > 0 ? "+" : ""}${pp.toFixed(1)} pp`;
}

function entryOptionLabel(item: SessionRunEntry, fallbackCcy: string): string {
  const res = item.envelope.result;
  const book = res.portfolio_name || res.portfolio_key || "Book";
  const date = res.market_date || "";
  const ccy = res.reporting_currency || fallbackCcy;
  return `${item.label} · ${book}${date ? ` · ${date}` : ""} · ${ccy} (${signedPct(res.portfolio_pnl.total_pnl)})`;
}

/** Client-side side-by-side scenario comparison studio. Lazy-loaded via React.lazy
 * from App.tsx so it adds zero bytes to the initial JS bundle. */
export function CompareArea({
  history,
  localScenarios,
  onNewRun,
  factorMeta,
  currency: displayCurrency,
  onOpenEnvelope,
  onExplainChange,
  localLibraryNode
}: {
  history: SessionRunEntry[];
  localScenarios?: LocalSavedScenario[];
  onNewRun?: () => void;
  factorMeta: FactorMetadataMap;
  nav?: number | null;
  currency?: string;
  onOpenEnvelope: (envelope: ScenarioRunResponse, canonical?: ScenarioResult | null) => void;
  onExplainChange?: (req: {
    baseline: ScenarioResult;
    target: ScenarioResult;
    focusTicker?: string;
    focusFactor?: string;
    currency: string;
  }) => void;
  localLibraryNode?: ReactNode;
}) {
  const { lang, ja, t } = useLanguage();
  const [selectedA, setSelectedA] = useState<string>("");
  const [selectedB, setSelectedB] = useState<string>("");
  const [hypoNotionalText, setHypoNotionalText] = useState<string>("");

  // Unify active session runs + browser-saved scenarios so side-by-side comparison
  // works seamlessly across page reloads without forcing re-runs.
  const combinedHistory = useMemo(
    () => localScenarios ? comparisonEntries(history, localScenarios) : history, [history, localScenarios]
  );

  const entryA = useMemo(() => {
    if (!combinedHistory.length) return null;
    return (
      combinedHistory.find((item) => item.id === selectedA) ??
      combinedHistory[combinedHistory.length - 1]
    );
  }, [combinedHistory, selectedA]);

  const entryB = useMemo(() => {
    if (combinedHistory.length < 2) return null;
    const found = combinedHistory.find((item) => item.id === selectedB);
    if (found && found.id !== entryA?.id) return found;
    return combinedHistory.find((item) => item.id !== entryA?.id) ?? combinedHistory[0];
  }, [combinedHistory, selectedB, entryA]);

  // A difference between two attributions only means something when both use the same method.
  const methods = [entryA, entryB].map((e) => (e ? selectMainAttribution(e.envelope.result).method : null));
  const mixedMethods = Boolean(entryA && entryB) && methods[0] !== methods[1];

  const factorDiffs = useMemo(() => {
    if (!entryA || !entryB) return [];
    const resA = entryA.envelope.result;
    const resB = entryB.envelope.result;
    const method = mixedMethods ? "naive" : selectMainAttribution(resA).method;
    const attrA = selectedFactorAttribution(resA, method);
    const attrB = selectedFactorAttribution(resB, method);
    const shockA = Object.fromEntries(resA.factor_shocks.map((fs) => [fs.factor, fs.shock]));
    const shockB = Object.fromEntries(resB.factor_shocks.map((fs) => [fs.factor, fs.shock]));
    const keys = Array.from(
      new Set([...Object.keys(attrA), ...Object.keys(attrB), ...Object.keys(shockA), ...Object.keys(shockB)])
    );
    return keys
      .map((key) => {
        const sA = shockA[key];
        const sB = shockB[key];
        const cA = attrA[key] ?? 0;
        const cB = attrB[key] ?? 0;
        const jaFactor = lang === "ja" ? ja?.factors[key] : undefined;
        const label = jaFactor ? `${jaFactor.full} (${key})` : factorDisplayName(factorMeta, key);
        return { key, label, sA, sB, cA, cB, delta: cB - cA };
      })
      .filter((row) => Math.abs(row.cA) > 1e-6 || Math.abs(row.cB) > 1e-6 || row.sA != null || row.sB != null)
      .sort((a, b) => Math.abs(b.delta) - Math.abs(a.delta));
  }, [entryA, entryB, mixedMethods, factorMeta, lang, ja]);

  const holdingDiffs = useMemo(() => {
    if (!entryA || !entryB) return [];
    const mapA = entryA.envelope.result.portfolio_pnl.by_ticker_total;
    const mapB = entryB.envelope.result.portfolio_pnl.by_ticker_total;
    const keys = Array.from(new Set([...Object.keys(mapA), ...Object.keys(mapB)]));
    return keys
      .map((ticker) => {
        const a = mapA[ticker] ?? 0;
        const b = mapB[ticker] ?? 0;
        return { ticker, a, b, delta: b - a };
      })
      .sort((x, y) => Math.abs(y.delta) - Math.abs(x.delta));
  }, [entryA, entryB]);

  if (combinedHistory.length < 2 || !entryA || !entryB) {
    return (
      <section className="compare-area" aria-label={t("Compare")}>
        <div className="result-card compare-empty">
          <h2>{t("Side-by-side comparison")}</h2>
          <p className="muted">
            {lang === "ja" ? "今回の実行結果とブラウザに保存したシナリオから選んでください。" : "Choose two runs from this session or scenarios saved in this browser."}
          </p>
          <p className="compare-empty-note">
            {t("Run or open at least two scenarios to compare them side by side.")}
          </p>
          {onNewRun && (
            <button className="primary-button" type="button" onClick={onNewRun}>
              {lang === "ja" ? "シナリオを作成" : "Create a scenario"}
            </button>
          )}
          {combinedHistory.length === 1 ? (
            <p className="muted">
              {t("Recent session runs ({n})", { n: combinedHistory.length })}:{" "}
              <button className="ghost-button" type="button"
                onClick={() => onOpenEnvelope(combinedHistory[0].envelope, combinedHistory[0].canonical)}>
                {combinedHistory[0].label}
              </button>
            </p>
          ) : null}
        </div>
        {localLibraryNode}
      </section>
    );
  }

  const resA = entryA.envelope.result;
  const resB = entryB.envelope.result;
  const pnlA = resA.portfolio_pnl.total_pnl;
  const pnlB = resB.portfolio_pnl.total_pnl;
  const deltaPnl = pnlB - pnlA;
  const ccyA = resA.reporting_currency ?? displayCurrency ?? "USD";
  const ccyB = resB.reporting_currency ?? displayCurrency ?? "USD";
  const sameBook =
    resA.portfolio_key === resB.portfolio_key &&
    resA.portfolio_name === resB.portfolio_name;
  const sameDate = resA.market_date === resB.market_date;
  const sameCurrency = ccyA === ccyB;
  // Strictly bind each run to its own pinned NAV — NEVER inherit the live sidebar NAV.
  // Optional user-entered hypothetical notional applies ONLY to unpinned runs and is labeled separately.
  const parsedHypo = Number(hypoNotionalText.replace(/[,\s]/g, ""));
  const hypoNotional = Number.isFinite(parsedHypo) && parsedHypo > 0 ? parsedHypo : null;
  const pinnedNavA = resA.portfolio_nav ?? null;
  const pinnedNavB = resB.portfolio_nav ?? null;
  const navA = pinnedNavA ?? hypoNotional;
  const navB = pinnedNavB ?? hypoNotional;
  const isHypoA = pinnedNavA == null && hypoNotional != null;
  const isHypoB = pinnedNavB == null && hypoNotional != null;
  const comparableNav =
    sameCurrency &&
    navA != null &&
    navB != null &&
    isHypoA === isHypoB &&
    Math.abs(navA - navB) <= Math.max(1, navA * 1e-4)
      ? navA
      : null;

  return (
    <section className="compare-area" aria-label={t("Compare")}>
      <div className="result-card compare-header-card">
        <div className="card-heading">
          <div>
            <h2>{t("Side-by-side comparison")}</h2>
            <p className="muted card-subtitle">
              {lang === "ja" ? "今回の実行結果とブラウザに保存したシナリオから選んでください。リターン差はパーセントポイント（pp）表示です。" : "Choose two runs from this session or saved library. Return differences are shown in percentage points (pp)."}
            </p>
          </div>
          <div className="wm-inline-row" style={{ gap: 6, flexWrap: "wrap" }}>
            {onExplainChange ? (
              <button
                type="button"
                className="primary-button"
                onClick={() =>
                  onExplainChange({
                    baseline: resA,
                    target: resB,
                    currency: ccyB || displayCurrency || "USD"
                  })
                }
              >
                <Sparkles size={14} aria-hidden="true" />{" "}
                {lang === "ja" ? "変化の理由を説明" : "Explain change"}
              </button>
            ) : null}
            <button
              type="button"
              className="ghost-button"
              onClick={() => {
                const prevA = entryA.id;
                const prevB = entryB.id;
                setSelectedA(prevB);
                setSelectedB(prevA);
              }}
            >
              <ArrowLeftRight size={14} aria-hidden="true" /> {t("Swap A ↔ B")}
            </button>
          </div>
        </div>

        <div className="compare-selectors">
          <div className="compare-slot">
            <label>
              <span>{t("Scenario A")}</span>
              <select value={entryA.id} onChange={(e) => setSelectedA(e.target.value)}>
                {combinedHistory.map((item) => (
                  <option key={item.id} value={item.id}>
                    {entryOptionLabel(item, displayCurrency ?? "USD")}
                  </option>
                ))}
              </select>
            </label>
            <div className="muted" style={{ fontSize: "0.75rem" }}>
              <strong>{resA.portfolio_name}</strong> · <code>{resA.market_date}</code> · {ccyA}
            </div>
            <button
              type="button"
              className="ghost-button compare-open-btn"
              onClick={() => onOpenEnvelope(entryA.envelope, entryA.canonical)}
            >
              <ExternalLink size={13} aria-hidden="true" /> {t("Open in Results")}
            </button>
          </div>

          <div className="compare-slot">
            <label>
              <span>{t("Scenario B")}</span>
              <select value={entryB.id} onChange={(e) => setSelectedB(e.target.value)}>
                {combinedHistory.map((item) => (
                  <option key={item.id} value={item.id}>
                    {entryOptionLabel(item, displayCurrency ?? "USD")}
                  </option>
                ))}
              </select>
            </label>
            <div className="muted" style={{ fontSize: "0.75rem" }}>
              <strong>{resB.portfolio_name}</strong> · <code>{resB.market_date}</code> · {ccyB}
            </div>
            <button
              type="button"
              className="ghost-button compare-open-btn"
              onClick={() => onOpenEnvelope(entryB.envelope, entryB.canonical)}
            >
              <ExternalLink size={13} aria-hidden="true" /> {t("Open in Results")}
            </button>
          </div>
        </div>

        {!sameBook || !sameDate || !sameCurrency ? (
          <div className="wm-alert" role="status" style={{ marginTop: 10 }}>
            {lang === "ja"
              ? `比較条件の差異: ${!sameBook ? `ブック (${resA.portfolio_name} vs ${resB.portfolio_name}) ` : ""}${!sameDate ? `基準日 (${resA.market_date} vs ${resB.market_date}) ` : ""}${!sameCurrency ? `通貨 (${ccyA} vs ${ccyB})` : ""}。各結果の金額はそれぞれの保存基準NAVで表示しています。`
              : `Comparison basis differs: ${!sameBook ? `book (${resA.portfolio_name} vs ${resB.portfolio_name}) ` : ""}${!sameDate ? `date (${resA.market_date} vs ${resB.market_date}) ` : ""}${!sameCurrency ? `currency (${ccyA} vs ${ccyB})` : ""}. Monetary amounts use each run's own pinned NAV.`}
          </div>
        ) : null}

        <div className="compare-kpi-grid">
          <div className="compare-kpi">
            <span className="compare-kpi-label">
              {t("Scenario A")} · {resA.portfolio_name} ({resA.market_date})
            </span>
            <strong className={pnlA < 0 ? "down" : "up"}>{signedPct(pnlA)}</strong>
            {navA != null ? (
              <span className="muted">
                {formatSignedCurrency(pnlA * navA, ccyA)} → {formatCurrency(navA * (1 + pnlA), ccyA)}
                {isHypoA ? ` (${lang === "ja" ? "仮想元本" : "hypothetical notional"})` : ""}
              </span>
            ) : (
              <span className="muted">
                {lang === "ja" ? "元NAV未記録（再実行で金額確定）" : "Original NAV unavailable — rerun to pin"}
              </span>
            )}
          </div>
          <div className="compare-kpi">
            <span className="compare-kpi-label">
              {t("Scenario B")} · {resB.portfolio_name} ({resB.market_date})
            </span>
            <strong className={pnlB < 0 ? "down" : "up"}>{signedPct(pnlB)}</strong>
            {navB != null ? (
              <span className="muted">
                {formatSignedCurrency(pnlB * navB, ccyB)} → {formatCurrency(navB * (1 + pnlB), ccyB)}
                {isHypoB ? ` (${lang === "ja" ? "仮想元本" : "hypothetical notional"})` : ""}
              </span>
            ) : (
              <span className="muted">
                {lang === "ja" ? "元NAV未記録（再実行で金額確定）" : "Original NAV unavailable — rerun to pin"}
              </span>
            )}
          </div>
          <div className="compare-kpi is-delta">
            <span className="compare-kpi-label">{t("Delta (B − A)")}</span>
            <strong className={deltaPnl < 0 ? "down" : deltaPnl > 0 ? "up" : ""}>
              {signedPp(deltaPnl)}
            </strong>
            {comparableNav != null ? (
              <span className="muted">
                {formatSignedCurrency(deltaPnl * comparableNav, ccyA)}
                {isHypoA ? ` (${lang === "ja" ? "仮想元本" : "hypothetical"})` : ""}
              </span>
            ) : (
              <span className="muted">
                {lang === "ja" ? "パーセントポイント差" : "Percentage-point spread"}
              </span>
            )}
          </div>
          <div className="compare-kpi">
            <span className="compare-kpi-label">{t("Active return")} / {t("Analog median")}</span>
            <span className="compare-kpi-pair">
              A: {resA.active_return != null ? signedPct(resA.active_return) : "—"} ·{" "}
              {resA.analog_replay ? signedPct(resA.analog_replay.median_pnl) : "—"}
            </span>
            <span className="compare-kpi-pair">
              B: {resB.active_return != null ? signedPct(resB.active_return) : "—"} ·{" "}
              {resB.analog_replay ? signedPct(resB.analog_replay.median_pnl) : "—"}
            </span>
          </div>
        </div>
        {(pinnedNavA == null || pinnedNavB == null) ? (
          <div className="wm-inline-row" style={{ marginTop: 8, fontSize: "0.76rem", gap: 8, alignItems: "center" }}>
            <label className="wm-inline-row" style={{ gap: 6, alignItems: "center" }}>
              <span className="muted">
                {lang === "ja"
                  ? "未固定ラン用 仮想元本（任意・サイドバーとは独立）:"
                  : "Optional hypothetical notional for unpinned runs (independent of sidebar):"}
              </span>
              <input
                type="text"
                inputMode="decimal"
                placeholder={lang === "ja" ? "例: 100000" : "e.g. 100000"}
                value={hypoNotionalText}
                onChange={(e) => setHypoNotionalText(e.target.value)}
                style={{ width: 112 }}
              />
            </label>
            {hypoNotionalText ? (
              <button type="button" className="ghost-button" onClick={() => setHypoNotionalText("")}>
                {lang === "ja" ? "クリア" : "Clear"}
              </button>
            ) : null}
          </div>
        ) : null}
        {(ccyA !== "USD" || ccyB !== "USD") ? (
          <p className="muted" style={{ marginTop: 8, fontSize: "0.75rem" }}>
            {lang === "ja"
              ? "※ 表示通貨への換算（静的なT-1レート換算）と、シナリオ内の為替ファクター（USDJPY等）のモデル変動は区別されています。"
              : "Note: display currency translation (static T-1 FX conversion) is separate from modeled FX factor shocks (e.g., USDJPY) inside each scenario."}
          </p>
        ) : null}
      </div>

      <div className="compare-tables">
        <div className="result-card">
          <h3>{t("Factor attribution comparison")}</h3>
          {mixedMethods ? (
            <p className="muted">
              {lang === "ja"
                ? "一方のケースに相関を考慮した要因分解がないため、両方とも直接寄与（感応度 × ショック）で比較しています。"
                : "One of these runs has no correlation-aware attribution, so both are compared by direct contribution (sensitivity × shock)."}
            </p>
          ) : null}
          <TableScroll>
            <table>
              <thead>
                <tr>
                  <th>{t("Factor")}</th>
                  <th className="num">{t("Shock A")}</th>
                  <th className="num">{t("Shock B")}</th>
                  <th className="num">{t("Contrib A")}</th>
                  <th className="num">{t("Contrib B")}</th>
                  <th className="num">{t("Delta (B − A)")} (pp)</th>
                </tr>
              </thead>
              <tbody>
                {factorDiffs.map((row) => (
                  <tr key={row.key}>
                    <td>{row.label}</td>
                    <td className="num">
                      {row.sA != null ? formatFactorShock(row.key, row.sA, factorMeta, 1) : "—"}
                    </td>
                    <td className="num">
                      {row.sB != null ? formatFactorShock(row.key, row.sB, factorMeta, 1) : "—"}
                    </td>
                    <td className="num">{signedPct(row.cA)}</td>
                    <td className="num">{signedPct(row.cB)}</td>
                    <td className={`num ${row.delta < 0 ? "loss" : row.delta > 0 ? "gain" : ""}`}>
                      {signedPp(row.delta)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
        </div>

        <div className="result-card">
          <h3>{t("Holding impact comparison")}</h3>
          <TableScroll>
            <table>
              <thead>
                <tr>
                  <th>{t("Ticker")}</th>
                  <th className="num">{t("Impact A")}</th>
                  <th className="num">{t("Impact B")}</th>
                  <th className="num">{t("Delta (B − A)")} (pp)</th>
                </tr>
              </thead>
              <tbody>
                {holdingDiffs.map((row) => (
                  <tr key={row.ticker}>
                    <td>
                      {onExplainChange ? (
                        <button
                          type="button"
                          className="ghost-button"
                          style={{ padding: "1px 6px", fontSize: "0.78rem" }}
                          onClick={() =>
                            onExplainChange({
                              baseline: resA,
                              target: resB,
                              focusTicker: row.ticker,
                              currency: ccyB || displayCurrency || "USD"
                            })
                          }
                        >
                          {row.ticker}
                        </button>
                      ) : (
                        row.ticker
                      )}
                    </td>
                    <td className="num">{signedPct(row.a)}</td>
                    <td className="num">{signedPct(row.b)}</td>
                    <td className={`num ${row.delta < 0 ? "loss" : row.delta > 0 ? "gain" : ""}`}>
                      {signedPp(row.delta)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
        </div>
      </div>
      {localLibraryNode}
    </section>
  );
}

export default CompareArea;
