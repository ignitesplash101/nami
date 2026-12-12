import { Suspense, lazy, useEffect, useMemo, useState } from "react";
import { Search, X } from "lucide-react";
import {
  buildPositionValuations,
  formatCurrency,
  formatPercent,
  formatSignedCurrency,
  summarizeNameTable
} from "../charts";
import { ChoiceGroup } from "../ChoiceGroup";
import { CollapsibleCard } from "../CollapsibleCard";
import { CURRENCY_META } from "../currency";
import { formatFxRate, formatMarkPrice, formatShares } from "../format";
import { useLanguage } from "../i18n";
import { buildHoldingImpactModel } from "../impact";
import { TableScroll } from "../TableScroll";
import type { DisplayCurrency, ScenarioResult } from "../types";
import { SortableTh } from "./primitives";
import type { ValuationSort, ValuationSortKey } from "./ResultsPanel";

const ExposureBreakdown = lazy(() =>
  import("./ExposureBreakdown").then((m) => ({ default: m.ExposureBreakdown }))
);
const HoldingImpactChart = lazy(() =>
  import("./HoldingImpactChart").then((m) => ({ default: m.HoldingImpactChart }))
);

export function ResultsPositionsTab({
  result,
  isPhone,
  isMarked,
  showDollars,
  hasNav,
  nav,
  stressedNav,
  fxScale,
  currency,
  ccySymbol,
  activeCurrency,
  valuationSort,
  setValuationSort
}: {
  result: ScenarioResult;
  isPhone: boolean;
  isMarked: boolean;
  showDollars: boolean;
  hasNav: boolean;
  nav: number | null;
  stressedNav: number | null;
  fxScale: number;
  currency: string;
  ccySymbol: string;
  activeCurrency: DisplayCurrency;
  valuationSort: ValuationSort;
  setValuationSort: (sort: ValuationSort) => void;
}) {
  const { lang, t } = useLanguage();
  const [holdingQuery, setHoldingQuery] = useState("");
  const [holdingPolarity, setHoldingPolarity] = useState<"all" | "losses" | "gains">("all");

  useEffect(() => {
    setHoldingQuery("");
    setHoldingPolarity("all");
  }, [result]);

  const holding = useMemo(() => buildHoldingImpactModel(result), [result]);
  const valuations = useMemo(
    () => (nav != null ? buildPositionValuations(result, nav, fxScale) : []),
    [result, nav, fxScale]
  );
  const sortedValuations = useMemo(
    () =>
      [...valuations].sort((a, b) => {
        const { key, dir } = valuationSort;
        const sign = dir === "asc" ? 1 : -1;
        if (key === "ticker") return sign * a.ticker.localeCompare(b.ticker);
        const av = (a[key] as number | undefined) ?? 0;
        const bv = (b[key] as number | undefined) ?? 0;
        return sign * (av - bv);
      }),
    [valuations, valuationSort]
  );
  const nameTableSummary = useMemo(() => {
    if (lang !== "ja") return summarizeNameTable(result);
    const entries = Object.entries(result.portfolio_pnl.by_ticker_total);
    if (!entries.length) return undefined;
    const worst = [...entries].sort((a, b) => a[1] - b[1])[0];
    return `${entries.length} 銘柄 · 最大影響 ${worst[0]} ${worst[1] > 0 ? "+" : ""}${formatPercent(worst[1])}`;
  }, [result, lang]);
  const sortedTickerTotals = useMemo(
    () => Object.entries(result.portfolio_pnl.by_ticker_total).sort((a, b) => a[1] - b[1]),
    [result]
  );
  const holdingFilterCounts = useMemo(() => {
    const rows = holding?.rows ?? [];
    let losses = 0;
    let gains = 0;
    for (const row of rows) {
      if (row.total < 0) losses += 1;
      else if (row.total > 0) gains += 1;
    }
    return { total: rows.length, losses, gains };
  }, [holding]);

  const normalizedHoldingQuery = holdingQuery.trim().toUpperCase();
  const holdingFilterActive = normalizedHoldingQuery.length > 0 || holdingPolarity !== "all";
  const filteredHoldingMemo = useMemo(() => {
    if (!holding) return null;
    if (!holdingFilterActive) return holding;
    return {
      ...holding,
      rows: holding.rows.filter((row) => {
        if (normalizedHoldingQuery && !row.ticker.toUpperCase().includes(normalizedHoldingQuery)) {
          return false;
        }
        if (holdingPolarity === "losses" && row.total >= 0) return false;
        if (holdingPolarity === "gains" && row.total <= 0) return false;
        return true;
      })
    };
  }, [holding, holdingFilterActive, normalizedHoldingQuery, holdingPolarity]);
  const filteredTickerTotals = useMemo(() => {
    if (!holdingFilterActive) return sortedTickerTotals;
    return sortedTickerTotals.filter(([ticker, total]) => {
      if (normalizedHoldingQuery && !ticker.toUpperCase().includes(normalizedHoldingQuery)) {
        return false;
      }
      if (holdingPolarity === "losses" && total >= 0) return false;
      if (holdingPolarity === "gains" && total <= 0) return false;
      return true;
    });
  }, [sortedTickerTotals, holdingFilterActive, normalizedHoldingQuery, holdingPolarity]);
  const filteredValuations = useMemo(() => {
    if (!holdingFilterActive) return sortedValuations;
    return sortedValuations.filter((row) => {
      if (normalizedHoldingQuery && !row.ticker.toUpperCase().includes(normalizedHoldingQuery)) {
        return false;
      }
      if (holdingPolarity === "losses" && row.delta >= 0) return false;
      if (holdingPolarity === "gains" && row.delta <= 0) return false;
      return true;
    });
  }, [sortedValuations, holdingFilterActive, normalizedHoldingQuery, holdingPolarity]);

  const toggleSort = (key: ValuationSortKey) =>
    setValuationSort(
      valuationSort.key === key
        ? { key, dir: valuationSort.dir === "asc" ? "desc" : "asc" }
        : { key, dir: key === "ticker" ? "asc" : "desc" }
    );
  const sortHeader = (label: string, key: ValuationSortKey, numeric = true) => (
    <SortableTh
      label={label}
      active={valuationSort.key === key}
      dir={valuationSort.dir}
      onToggle={() => toggleSort(key)}
      numeric={numeric}
    />
  );

  return (
    <>
      {holding ? (
        <div className="result-card holding-card">
          <div className="card-heading">
            <div>
              <h3>{t("Which holdings take the hit")}</h3>
              <p className="muted card-subtitle">
                {t("Each holding's effect on the portfolio, largest first")}
              </p>
            </div>
          </div>
          {holdingFilterCounts.total >= 5 ? (
            <div
              className="holdings-filter-bar"
              role="search"
              aria-label={lang === "ja" ? "銘柄を絞り込む" : "Filter holdings"}
            >
              <div className="holdings-search-box">
                <Search size={14} aria-hidden="true" />
                <input
                  type="search"
                  value={holdingQuery}
                  onChange={(event) => setHoldingQuery(event.target.value)}
                  placeholder={
                    lang === "ja"
                      ? "銘柄コードで絞り込み（例: NVDA, 7203.T）…"
                      : "Filter by ticker (e.g. NVDA, AAPL)…"
                  }
                  aria-label={lang === "ja" ? "銘柄コードで絞り込み" : "Filter holdings by ticker"}
                />
                {holdingQuery ? (
                  <button
                    type="button"
                    className="holdings-clear-btn"
                    aria-label={lang === "ja" ? "検索をクリア" : "Clear ticker filter"}
                    onClick={() => setHoldingQuery("")}
                  >
                    <X size={13} aria-hidden="true" />
                  </button>
                ) : null}
              </div>
              <ChoiceGroup<"all" | "losses" | "gains">
                ariaLabel={lang === "ja" ? "損益方向フィルター" : "Holding direction filter"}
                className="segmented holdings-polarity"
                value={holdingPolarity}
                onChange={setHoldingPolarity}
                options={[
                  {
                    key: "all",
                    label:
                      lang === "ja"
                        ? `すべて (${holdingFilterCounts.total})`
                        : `All (${holdingFilterCounts.total})`
                  },
                  {
                    key: "losses",
                    label:
                      lang === "ja"
                        ? `下落 (${holdingFilterCounts.losses})`
                        : `Losses (${holdingFilterCounts.losses})`,
                    disabled: holdingFilterCounts.losses === 0
                  },
                  {
                    key: "gains",
                    label:
                      lang === "ja"
                        ? `上昇 (${holdingFilterCounts.gains})`
                        : `Gains (${holdingFilterCounts.gains})`,
                    disabled: holdingFilterCounts.gains === 0
                  }
                ]}
              />
              {holdingFilterActive ? (
                <span className="holdings-filter-meta">
                  {lang === "ja"
                    ? `${holdingFilterCounts.total}銘柄中 ${filteredHoldingMemo?.rows.length ?? 0}件を表示`
                    : `Showing ${filteredHoldingMemo?.rows.length ?? 0} of ${holdingFilterCounts.total}`}
                  <button
                    type="button"
                    className="scenario-clear-btn"
                    onClick={() => {
                      setHoldingQuery("");
                      setHoldingPolarity("all");
                    }}
                  >
                    {lang === "ja" ? "リセット" : "Reset"}
                  </button>
                </span>
              ) : null}
            </div>
          ) : null}
          {filteredHoldingMemo && filteredHoldingMemo.rows.length > 0 ? (
            <Suspense fallback={null}>
              <HoldingImpactChart
                model={filteredHoldingMemo}
                showDollars={showDollars}
                nav={nav}
                currency={currency}
                initialRows={
                  holdingFilterActive ? filteredHoldingMemo.rows.length : isPhone ? 6 : 10
                }
              />
            </Suspense>
          ) : (
            <p className="muted holdings-empty-match">
              {lang === "ja"
                ? `「${holdingQuery.trim() || holdingPolarity}」に一致する銘柄がありません。`
                : `No holdings match "${holdingQuery.trim() || holdingPolarity}".`}
            </p>
          )}
        </div>
      ) : null}
      <Suspense fallback={null}>
        <ExposureBreakdown result={result} />
      </Suspense>
      <CollapsibleCard
        className="table-card"
        title={t("Name-level contribution")}
        summary={nameTableSummary}
        fullscreenable
        surface="name-level contribution"
      >
        <TableScroll>
          <table>
            <thead>
              <tr>
                <th>{t("Ticker")}</th>
                <th className="num">{t("Weight")}</th>
                <th className="num">{t("Factor")}</th>
                <th className="num">{t("Periphery")}</th>
                <th className="num">{t("Total")}</th>
              </tr>
            </thead>
            <tbody>
              {filteredTickerTotals.map(([ticker, total]) => (
                <tr key={ticker}>
                  <td>{ticker}</td>
                  <td className="num">{formatPercent(result.portfolio_holdings[ticker] ?? 0)}</td>
                  <td className="num">
                    {formatPercent(result.portfolio_pnl.by_ticker_factor[ticker] ?? 0)}
                  </td>
                  <td className="num">
                    {formatPercent(result.portfolio_pnl.by_ticker_periphery[ticker] ?? 0)}
                  </td>
                  <td className="num">{formatPercent(total)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </TableScroll>
      </CollapsibleCard>
      {hasNav ? (
        <CollapsibleCard
          title={t("Position valuation — original → stressed")}
          summary={
            stressedNav != null
              ? `NAV ${formatCurrency(nav ?? 0, currency)} → ${formatCurrency(
                  stressedNav,
                  currency
                )} ${t("stressed")}`
              : undefined
          }
          fullscreenable
          surface="position valuation"
        >
          <TableScroll>
            <table className="valuation-table">
              <thead>
                <tr>
                  {sortHeader(t("Ticker"), "ticker", false)}
                  {sortHeader(t("Weight"), "weight")}
                  {isMarked ? sortHeader(t("Shares"), "shares") : null}
                  {isMarked ? sortHeader(t("Mark"), "mark") : null}
                  {sortHeader(t("Value"), "value")}
                  {sortHeader(t("Stressed"), "stressed")}
                  {sortHeader(`Δ${ccySymbol}`, "delta")}
                  {sortHeader("Δ%", "deltaPct")}
                </tr>
              </thead>
              <tbody>
                {filteredValuations.map((row) => (
                  <tr key={row.ticker}>
                    <td>{row.ticker}</td>
                    <td className="num">{formatPercent(row.weight, 1)}</td>
                    {isMarked ? <td className="num">{formatShares(row.shares)}</td> : null}
                    {isMarked ? <td className="num">{formatMarkPrice(row.mark)}</td> : null}
                    <td className="num">{formatCurrency(row.value, currency)}</td>
                    <td className="num">{formatCurrency(row.stressed, currency)}</td>
                    <td className="num">{formatSignedCurrency(row.delta, currency)}</td>
                    <td className="num">{formatPercent(row.deltaPct)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </TableScroll>
          {isMarked && result.fx_rates && Object.keys(result.fx_rates).length > 1 ? (
            <p className="muted">
              FX → USD:{" "}
              {Object.entries(result.fx_rates)
                .filter(([ccy]) => ccy !== "USD")
                .map(
                  ([ccy, rate]) =>
                    `${formatFxRate(ccy, rate)} (${result.fx_date_by_currency?.[ccy] ?? "?"})`
                )
                .join(" · ")}
            </p>
          ) : (
            <p className="muted">
              {activeCurrency !== "USD"
                ? lang === "ja"
                  ? `名目${CURRENCY_META[activeCurrency].nameJa}換算表示 — サンプルウェイト × 運用額を T-1 為替レートで換算（時価評価ではありません）。`
                  : `Notional ${activeCurrency} view — sample weights × portfolio value converted at T-1 FX (positions are not marked).`
                : lang === "ja"
                  ? "名目ドル表示 — サンプルウェイト × 運用額（時価評価ではありません）。"
                  : "Notional dollar view — sample weights × the portfolio value (positions are not marked)."}
            </p>
          )}
        </CollapsibleCard>
      ) : null}
    </>
  );
}
