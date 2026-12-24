import { ArrowUpRight, Download, Play, Sparkles } from "lucide-react";
import { useMemo, useState } from "react";
import { formatCurrency, formatSignedCurrency, signedPercent } from "../charts";
import { csvFilename, downloadCsv } from "../csv";
import { factorDisplayName } from "../factors";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type { FactorMetadataMap, StressPackResponse, StressPackScenarioRow } from "../types";

export interface CustomStressPackSpec {
  name: string;
  holdings: Record<string, number>;
}

/** Parse lightweight pasted holdings (`NVDA 30, AAPL 20, GLD 15` or CSV lines
 * `ticker,weight`). Equal-weights tickers when no numbers are given. */
export function parseQuickHoldings(raw: string): {
  holdings: Record<string, number>;
  error: string | null;
} {
  const cleaned = raw.trim();
  if (!cleaned) {
    return { holdings: {}, error: "Enter at least one ticker (e.g. NVDA 30, AAPL 25, GLD 20, SHY 25)." };
  }
  // Split on newlines/semicolons first, skip CSV header lines, then handle comma lists.
  const lines = cleaned
    .split(/\r?\n|;/)
    .flatMap((chunk) => {
      const t = chunk.trim();
      if (!t) return [];
      if (/^(ticker|symbol)\b[\s,:\t]*(weight|pct|allocation|shares)?$/i.test(t)) return [];
      // Single CSV row `TICKER, 25` vs comma-separated `NVDA 25, AAPL 25`.
      const commaParts = t.split(",").map((p) => p.trim()).filter(Boolean);
      if (commaParts.length === 2 && /^[A-Za-z0-9.^=-]+$/.test(commaParts[0]) && /^-?\d/.test(commaParts[1])) {
        return [`${commaParts[0]} ${commaParts[1]}`];
      }
      return commaParts;
    })
    .filter(Boolean);

  const pairs: Array<[string, number | null]> = [];
  for (const line of lines) {
    const tokens = line.split(/[\s:=,\t]+/).filter(Boolean);
    if (!tokens.length) continue;
    const rawTicker = tokens[0].toUpperCase();
    // Skip header row like `ticker,weight`
    if (rawTicker === "TICKER" || rawTicker === "SYMBOL") continue;
    if (!/^[A-Z0-9.^=-]{1,16}$/.test(rawTicker)) {
      return { holdings: {}, error: `Invalid ticker token "${tokens[0]}".` };
    }
    if (tokens.length >= 2) {
      const parsed = Number(tokens[1].replace(/%$/, ""));
      if (!Number.isFinite(parsed) || parsed === 0) {
        return { holdings: {}, error: `Weight for ${rawTicker} must be a non-zero number.` };
      }
      pairs.push([rawTicker, parsed]);
    } else {
      pairs.push([rawTicker, null]);
    }
  }
  if (!pairs.length) {
    return { holdings: {}, error: "No valid tickers found." };
  }
  if (pairs.length > 50) {
    return { holdings: {}, error: "Maximum 50 tickers per stress pack." };
  }
  const hasExplicit = pairs.some(([, w]) => w !== null);
  const acc: Record<string, number> = {};
  for (const [ticker, weight] of pairs) {
    const w = hasExplicit ? weight ?? 0 : 1;
    if (w === 0) {
      return { holdings: {}, error: `Provide a weight for ${ticker} or omit all weights for equal weight.` };
    }
    acc[ticker] = (acc[ticker] ?? 0) + w;
  }
  const values = Object.values(acc);
  const hasShort = values.some((v) => v < 0);
  if (!hasShort) {
    const total = values.reduce((sum, v) => sum + v, 0);
    if (total <= 0) return { holdings: {}, error: "Total weight must be positive." };
    const normalized: Record<string, number> = {};
    for (const [ticker, w] of Object.entries(acc)) {
      normalized[ticker] = w / total;
    }
    return { holdings: normalized, error: null };
  }
  const rawGross = values.reduce((sum, v) => sum + Math.abs(v), 0);
  const scale = rawGross > 5 ? 100 : 1;
  const scaled: Record<string, number> = {};
  let net = 0;
  let gross = 0;
  for (const [ticker, w] of Object.entries(acc)) {
    const sw = w / scale;
    scaled[ticker] = sw;
    net += sw;
    gross += Math.abs(sw);
  }
  if (gross > 5.0 + 1e-6) {
    return { holdings: {}, error: "Gross exposure cannot exceed 500% (5.0x)." };
  }
  const funded = Math.abs(net - 1) <= 0.005;
  const dollarNeutral = Math.abs(net) <= 0.005 && gross >= 0.1;
  if (!funded && !dollarNeutral) {
    return {
      holdings: {},
      error: "Long/short books must have net weight near 100% (e.g. 130/30) or 0% (dollar-neutral)."
    };
  }
  return { holdings: scaled, error: null };
}

const SAMPLE_PASTE_PRESET = "NVDA 25, AAPL 20, MSFT 20, GLD 15, SHY 20";

export function StressPackBody({
  bookName,
  pack,
  busy,
  unavailableReason,
  factorMeta,
  nav,
  currency = "USD",
  canCustomPortfolio = false,
  onRunActiveBook,
  onRunCustomHoldings,
  onSeedScenario
}: {
  bookName?: string;
  pack: StressPackResponse | null;
  busy: boolean;
  unavailableReason: string | null;
  factorMeta: FactorMetadataMap;
  nav: number | null;
  currency?: string;
  canCustomPortfolio?: boolean;
  onRunActiveBook: () => void;
  onRunCustomHoldings: (spec: CustomStressPackSpec) => void;
  onSeedScenario?: (row: StressPackScenarioRow) => void;
}) {
  const { lang, ja, t } = useLanguage();
  const [showCustomPaste, setShowCustomPaste] = useState(false);
  const [customTitle, setCustomTitle] = useState("My Portfolio");
  const [customRaw, setCustomRaw] = useState("");
  const [parseError, setParseError] = useState<string | null>(null);

  const averageCount = pack?.summary.n_historical_average ?? 0;
  const { lo, span } = useMemo(() => {
    const values = (pack?.scenarios ?? []).map((row) => row.total_pnl).filter(Number.isFinite);
    const minVal = Math.min(0, ...values);
    const maxVal = Math.max(0, ...values);
    return { lo: minVal, span: maxVal - minVal || 1 };
  }, [pack]);
  const pctOf = (value: number) => ((value - lo) / span) * 100;
  const zeroPct = pctOf(0);

  function handleCustomSubmit() {
    const parsed = parseQuickHoldings(customRaw);
    if (parsed.error) {
      setParseError(parsed.error);
      return;
    }
    setParseError(null);
    onRunCustomHoldings({
      name: customTitle.trim() || "Custom Stress Pack",
      holdings: parsed.holdings
    });
  }

  function exportCsv() {
    if (!pack) return;
    downloadCsv(
      csvFilename(pack.portfolio_name, "9-scenario-pack", pack.as_of, "stress-pack"),
      [
        "scenario",
        "key",
        "source",
        "modeled_pnl",
        "benchmark_pnl",
        "active_return",
        "factors_shocked",
        "top_driver"
      ],
      pack.scenarios.map((row) => [
        row.name,
        row.key,
        row.source,
        row.total_pnl,
        row.benchmark_pnl ?? "",
        row.active_return ?? "",
        row.n_factors_shocked,
        row.top_drivers[0] ? `${row.top_drivers[0].factor}:${row.top_drivers[0].pnl.toFixed(4)}` : ""
      ])
    );
  }

  const factorLabel = (key: string) => {
    const jaFactor = lang === "ja" ? ja?.factors[key] : undefined;
    return jaFactor ? `${jaFactor.short} (${key})` : factorDisplayName(factorMeta, key, "short");
  };

  return (
    <div className="know-book-body stress-pack-body" aria-label={t("9-scenario stress pack")}>
      <div className="stress-pack-controls">
        <div className="stress-pack-actions">
          <button
            type="button"
            className="primary-button stress-pack-run-btn"
            onClick={onRunActiveBook}
            disabled={busy || Boolean(unavailableReason)}
          >
            <Play size={14} aria-hidden="true" />{" "}
            {busy
              ? t("Scoring 9 scenarios…")
              : pack
                ? t("Refresh active book")
                : t("Score all 9 scenarios")}
          </button>
          {canCustomPortfolio ? (
            <button
              type="button"
              className={`ghost-button${showCustomPaste ? " is-active" : ""}`}
              onClick={() => setShowCustomPaste((v) => !v)}
              disabled={busy}
            >
              <Sparkles size={14} aria-hidden="true" />{" "}
              {showCustomPaste ? t("Hide custom tickers") : t("Score any custom tickers ($0 LLM)")}
            </button>
          ) : null}
        </div>
        {unavailableReason ? <span className="field-note">{unavailableReason}</span> : null}
        <p className="muted stress-pack-lead">
          {canCustomPortfolio
            ? lang === "ja"
              ? "9つの代表マクロシナリオをファクターエンジンで一括試算（LLM呼び出しゼロ・任意のティッカー構成も試算可能）。"
              : `Scores ${bookName ?? "this book"} — or any custom holdings you paste — across all 9 curated macro shocks in one vectorized pass. Zero LLM calls.`
            : lang === "ja"
              ? "選択中のサンプルポートフォリオに対して、9つの代表マクロシナリオをファクターエンジンで一括試算します（LLM呼び出しゼロ）。"
              : `Scores ${bookName ?? "this sample book"} across all 9 curated macro shocks in one vectorized pass. Zero LLM calls.`}
        </p>
      </div>

      {canCustomPortfolio && showCustomPaste ? (
        <div className="stress-pack-custom-box">
          <div className="stress-pack-custom-row">
            <label className="stress-pack-custom-name">
              <span>{t("Portfolio name")}</span>
              <input
                type="text"
                value={customTitle}
                onChange={(e) => setCustomTitle(e.target.value)}
                placeholder="My Portfolio"
              />
            </label>
            <button
              type="button"
              className="ghost-button stress-pack-sample-fill"
              onClick={() => {
                setCustomRaw(SAMPLE_PASTE_PRESET);
                setParseError(null);
              }}
            >
              {t("Fill example")}
            </button>
          </div>
          <label className="stress-pack-custom-input">
            <span>{t("Tickers & weights (comma, newline, or CSV)")}</span>
            <textarea
              rows={2}
              value={customRaw}
              onChange={(e) => {
                setCustomRaw(e.target.value);
                if (parseError) setParseError(null);
              }}
              placeholder={SAMPLE_PASTE_PRESET}
            />
          </label>
          {parseError ? <p className="field-note stress-pack-error">{parseError}</p> : null}
          <div className="stress-pack-custom-foot">
            <button
              type="button"
              className="primary-button"
              onClick={handleCustomSubmit}
              disabled={busy}
            >
              {busy ? t("Scoring 9 scenarios…") : t("Run stress pack on pasted book")}
            </button>
            <span className="hint">
              {t("Weights auto-normalize to 100%; omit weights for equal-weight. Uses Yahoo Finance tickers (e.g. NVDA, 7203.T, GLD).")}
            </span>
          </div>
        </div>
      ) : null}

      {pack ? (
        <>
          <div className="stress-pack-kpi-grid" role="group" aria-label={t("Vulnerability scorecard")}>
            <div className="stress-pack-kpi is-worst">
              <span className="stress-pack-kpi-label">{t("Worst scenario")}</span>
              <strong className={pack.summary.worst_pnl != null && pack.summary.worst_pnl < 0 ? "down" : ""}>
                {pack.summary.worst_pnl != null ? signedPercent(pack.summary.worst_pnl) : "—"}
              </strong>
              <span className="stress-pack-kpi-sub">
                {pack.summary.worst_scenario_key && lang === "ja" && ja?.samples[pack.summary.worst_scenario_key]
                  ? ja.samples[pack.summary.worst_scenario_key].name
                  : pack.summary.worst_scenario_name ?? "—"}
              </span>
            </div>

            <div className="stress-pack-kpi">
              <span className="stress-pack-kpi-label">{t("Most resilient")}</span>
              <strong
                className={
                  pack.summary.best_pnl != null
                    ? pack.summary.best_pnl >= 0
                      ? "up"
                      : "down"
                    : ""
                }
              >
                {pack.summary.best_pnl != null ? signedPercent(pack.summary.best_pnl) : "—"}
              </strong>
              <span className="stress-pack-kpi-sub">
                {pack.summary.best_scenario_key && lang === "ja" && ja?.samples[pack.summary.best_scenario_key]
                  ? ja.samples[pack.summary.best_scenario_key].name
                  : pack.summary.best_scenario_name ?? "—"}
              </span>
            </div>

            <div className="stress-pack-kpi">
              <span className="stress-pack-kpi-label">{t("Most fragile factor")}</span>
              <strong>
                {pack.summary.most_fragile_factor
                  ? factorLabel(pack.summary.most_fragile_factor)
                  : "—"}
              </strong>
              <span className="stress-pack-kpi-sub">
                {t("Largest cumulative drawdown driver")}
              </span>
            </div>

            <div className="stress-pack-kpi">
              <span className="stress-pack-kpi-label">{t("Most impacted holding")}</span>
              <strong>{pack.summary.most_fragile_ticker ?? "—"}</strong>
              <span className="stress-pack-kpi-sub">
                {t("Avg across 9 scenarios:")} {signedPercent(pack.summary.avg_pnl)}
              </span>
            </div>
          </div>

          <div className="know-book-subhead">
            <p className="muted book-profile-asof">
              {lang === "ja"
                ? `${pack.portfolio_name || bookName} · 基準日 ${pack.as_of} · ${pack.n_factors} ファクター · マクロ試算 ${pack.summary.n_cached_macro} 件 / 類似中央値 ${pack.summary.n_historical_median} 件${averageCount ? ` / 類似平均 ${averageCount} 件` : ""}`
                : `${pack.portfolio_name || bookName} · as of ${pack.as_of} · ${pack.n_factors} factors · ${pack.summary.n_cached_macro} cached macro / ${pack.summary.n_historical_median} analog median${averageCount ? ` / ${averageCount} analog average` : ""}`}
            </p>
            <button
              type="button"
              className="ghost-button table-export-btn"
              onClick={exportCsv}
              aria-label={lang === "ja" ? "ストレステスト一覧をCSV書き出し" : "Export stress pack as CSV"}
              title={lang === "ja" ? "ストレステスト一覧をCSV書き出し" : "Export stress pack as CSV"}
            >
              <Download size={13} /> CSV
            </button>
          </div>

          <TableScroll>
            <table className="stress-pack-table">
              <thead>
                <tr>
                  <th>{t("Scenario")}</th>
                  <th className="num">{t("Modeled P&L")}</th>
                  {nav != null ? <th className="num">{currency === "JPY" ? "Δ¥" : "Δ$"}</th> : null}
                  {pack.benchmark_ticker ? (
                    <th className="num">{t("Active vs {ticker}", { ticker: pack.benchmark_ticker })}</th>
                  ) : null}
                  <th>{t("Top drivers")}</th>
                  <th>{t("Source")}</th>
                  {onSeedScenario ? <th /> : null}
                </tr>
              </thead>
              <tbody>
                {pack.scenarios.map((row) => {
                  const localizedName =
                    lang === "ja" && ja?.samples[row.key] ? ja.samples[row.key].name : row.name;
                  return (
                    <tr key={row.key}>
                      <td>
                        <div className="stress-pack-name-cell">
                          <strong>{localizedName}</strong>
                          {row.top_holdings[0] ? (
                            <span className="muted stress-pack-holding-hint">
                              {t("Top hit:")} {row.top_holdings[0].ticker}{" "}
                              ({signedPercent(row.top_holdings[0].pnl)})
                            </span>
                          ) : null}
                        </div>
                      </td>
                      <td className={`num ${row.total_pnl < 0 ? "loss" : "gain"}`}>
                        <span className="replay-pnl">
                          <span className="replay-pnl-track" aria-hidden="true">
                            <span className="replay-pnl-zero" style={{ left: `${zeroPct}%` }} />
                            <span
                              className={`replay-pnl-bar ${row.total_pnl < 0 ? "down" : "up"}`}
                              style={{
                                left: `${Math.min(zeroPct, pctOf(row.total_pnl))}%`,
                                width: `${Math.max(Math.abs(pctOf(row.total_pnl) - zeroPct), 0.5)}%`
                              }}
                            />
                          </span>
                          <span className="replay-pnl-value">{signedPercent(row.total_pnl)}</span>
                        </span>
                      </td>
                      {nav != null ? (
                        <td className={`num ${row.total_pnl < 0 ? "loss" : "gain"}`}>
                          {formatSignedCurrency(row.total_pnl * nav, currency)}
                        </td>
                      ) : null}
                      {pack.benchmark_ticker ? (
                        <td
                          className={`num ${
                            (row.active_return ?? 0) < 0 ? "loss" : (row.active_return ?? 0) > 0 ? "gain" : ""
                          }`}
                        >
                          {row.active_return != null ? signedPercent(row.active_return) : "—"}
                        </td>
                      ) : null}
                      <td>
                        <div className="stress-pack-drivers">
                          {row.top_drivers.slice(0, 2).map((d) => (
                            <span key={d.factor} className="stress-pack-driver-chip">
                              {factorLabel(d.factor)} {signedPercent(d.pnl)}
                            </span>
                          ))}
                        </div>
                      </td>
                      <td>
                        <span
                          className={`stress-pack-source-pill is-${row.source === "cached_macro_shocks" ? "cached" : "median"}`}
                          title={
                            row.source === "cached_macro_shocks"
                              ? lang === "ja"
                                ? "本日のキャッシュ済みマクロショックを再利用（ファクターモデル試算）"
                                : "Reuses today's cached grounded macro shocks (factor-model only)"
                              : row.source === "historical_average"
                                ? lang === "ja"
                                  ? "関連する歴史イベントをイベント単位で平均した実現ファクター変動を使用"
                                  : "Average of the matching historical stress analogs, each kept whole"
                                : lang === "ja"
                                  ? "関連する歴史イベント群の実現ファクター変動の中央値を使用"
                                  : "Median realized factor moves across matching historical stress analogs"
                          }
                        >
                          {row.source === "cached_macro_shocks"
                            ? t("Macro shocks")
                            : row.source === "historical_average"
                              ? t("Analog average")
                              : t("Analog median")}
                        </span>
                      </td>
                      {onSeedScenario ? (
                        <td className="num">
                          <button
                            type="button"
                            className="ghost-button event-seed-btn"
                            onClick={() => onSeedScenario(row)}
                          >
                            <ArrowUpRight size={13} aria-hidden="true" /> {t("Deep run")}
                          </button>
                        </td>
                      ) : null}
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </TableScroll>

          <p className="hint">
            {nav != null
              ? `${t("Illustrative NAV")}: ${formatCurrency(nav, currency)}. `
              : ""}
            {lang === "ja"
              ? "全9シナリオを現在のファクターベータで一括試算（個別銘柄ショックなし）。キャッシュ済みマクロショックを優先し、未キャッシュのシナリオは該当歴史イベントの中央値（AI関連の急落は平均）を使用します。予測・投資助言ではありません。"
              : "Vectorized factor-model screen across all 9 curated shocks (no single-name periphery). Uses today's cached macro shocks where warmed and falls back to the median of matching historical episodes otherwise (the average for the AI selloff). Educational severity screen, not a forecast."}
          </p>
        </>
      ) : null}
    </div>
  );
}
