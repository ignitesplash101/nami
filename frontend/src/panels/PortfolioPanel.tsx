import { useEffect, useRef, useState } from "react";
import type { RefObject } from "react";
import { Table2, Trash2, Upload } from "lucide-react";
import { toApiError, validatePortfolio } from "../api";
import { ChoiceGroup } from "../ChoiceGroup";
import { formatPercent, normalizeTicker } from "../charts";
import { holdingsFromRows, parseCsv } from "../holdings";
import type { HoldingRow, HoldingUnits, PortfolioMode } from "../holdings";
import { useLanguage } from "../i18n";
import type { AccessResponse, SamplePortfolio } from "../types";

export function PortfolioPanel({
  access,
  portfolioSelectRef,
  portfolios,
  portfolioKey,
  setPortfolioKey,
  portfolioMode,
  setPortfolioMode,
  customName,
  setCustomName,
  customRows,
  setCustomRows,
  customUnits,
  setCustomUnits,
  customBenchmark,
  setCustomBenchmark
}: {
  access: AccessResponse | null;
  portfolioSelectRef?: RefObject<HTMLSelectElement>;
  portfolios: SamplePortfolio[];
  portfolioKey: string;
  setPortfolioKey: (key: string) => void;
  portfolioMode: PortfolioMode;
  setPortfolioMode: (mode: PortfolioMode) => void;
  customName: string;
  setCustomName: (name: string) => void;
  customRows: HoldingRow[];
  setCustomRows: (rows: HoldingRow[]) => void;
  customUnits: HoldingUnits;
  setCustomUnits: (units: HoldingUnits) => void;
  customBenchmark: string;
  setCustomBenchmark: (ticker: string) => void;
}) {
  const { lang, ja, t } = useLanguage();
  const selected = portfolios.find((portfolio) => portfolio.key === portfolioKey);
  const selectedJa = selected && lang === "ja" ? ja?.portfolios[selected.key] : undefined;
  const hasCash = customRows.some((row) => normalizeTicker(row.ticker) === "CASH");
  const [validation, setValidation] = useState<string[]>([]);
  const operationGenerationRef = useRef(0);
  const isShares = customUnits === "shares";

  function beginPortfolioOperation() {
    operationGenerationRef.current += 1;
    setValidation([]);
    return operationGenerationRef.current;
  }

  async function validateCustom(rows = customRows) {
    if (isShares) return;
    const requestId = beginPortfolioOperation();
    try {
      const response = await validatePortfolio(holdingsFromRows(rows));
      if (operationGenerationRef.current === requestId) setValidation(response.errors);
    } catch (exc) {
      if (operationGenerationRef.current === requestId) {
        setValidation([toApiError(exc).message]);
      }
    }
  }

  async function handleCsv(file: File | null) {
    if (!file) return;
    const uploadGeneration = beginPortfolioOperation();
    const text = await file.text();
    if (operationGenerationRef.current !== uploadGeneration) return;
    const rows = parseCsv(text);
    setCustomRows(rows);
    await validateCustom(rows);
  }

  function updateCustomRows(rows: HoldingRow[]) {
    beginPortfolioOperation();
    setCustomRows(rows);
  }

  function removeCustomRow(index: number) {
    const rows = customRows.filter((_, rowIndex) => rowIndex !== index);
    updateCustomRows(
      rows.length ? rows : [{ id: `row-${crypto.randomUUID()}`, ticker: "", weight: "" }]
    );
  }

  const admin = Boolean(access?.permissions.custom_portfolio);
  const weightSumInfo = (() => {
    if (isShares) return null;
    let total = 0;
    let count = 0;
    for (const row of customRows) {
      if (!normalizeTicker(row.ticker)) continue;
      const val = Number(row.weight);
      if (Number.isFinite(val) && val > 0) {
        total += val;
        count += 1;
      }
    }
    if (count === 0) return null;
    const isPctScale = total > 2;
    const pctDisplay = isPctScale ? total : total * 100;
    const balanced = Math.abs(pctDisplay - 100) <= 0.5;
    return { total, isPctScale, pctDisplay, balanced };
  })();

  function normalizeCustomWeights() {
    if (!weightSumInfo || weightSumInfo.total <= 0) return;
    const targetScale = weightSumInfo.isPctScale ? 100 : 1;
    const digits = weightSumInfo.isPctScale ? 2 : 4;
    const next = customRows.map((row) => {
      const val = Number(row.weight);
      if (!normalizeTicker(row.ticker) || !Number.isFinite(val) || val <= 0) return row;
      return {
        ...row,
        weight: ((val / weightSumInfo.total) * targetScale).toFixed(digits)
      };
    });
    updateCustomRows(next);
  }
  return (
    <section className="panel">
      <div className="panel-title">
        <Table2 size={16} />
        <span>{t("Portfolio")}</span>
      </div>
      {admin ? (
        <ChoiceGroup<PortfolioMode>
          ariaLabel="Portfolio source"
          className="segmented"
          value={portfolioMode}
          onChange={setPortfolioMode}
          options={[
            { key: "sample", label: t("Sample") },
            { key: "custom", label: t("Custom") }
          ]}
        />
      ) : null}

      {portfolioMode === "sample" || !admin ? (
        <>
          <label>
            {t("Sample book")}
            <select
              ref={portfolioSelectRef}
              value={portfolioKey}
              onChange={(event) => setPortfolioKey(event.target.value)}
            >
              {portfolios.map((portfolio) => (
                <option key={portfolio.key} value={portfolio.key}>
                  {(lang === "ja" && ja?.portfolios[portfolio.key]?.name) || portfolio.name}
                </option>
              ))}
            </select>
          </label>
          <p className="muted">{selectedJa?.description ?? selected?.description}</p>
          {selected?.benchmark ? (
            <p className="muted">
              {t("Benchmark:")} <code>{selected.benchmark}</code>
            </p>
          ) : null}
          <MiniHoldings holdings={selected?.holdings ?? {}} />
        </>
      ) : (
        <>
          <label>
            {t("Portfolio name")}
            <input value={customName} onChange={(event) => setCustomName(event.target.value)} />
          </label>
          <label>
            {t("Benchmark (optional)")}
            <input
              value={customBenchmark}
              onChange={(event) => setCustomBenchmark(normalizeTicker(event.target.value))}
              placeholder="e.g. SPY, QQQ, URTH"
              aria-label="Benchmark ticker"
            />
          </label>
          <ChoiceGroup<HoldingUnits>
            ariaLabel="Holding units"
            className="segmented"
            value={customUnits}
            onChange={(units) => {
              beginPortfolioOperation();
              setCustomUnits(units);
            }}
            options={[
              { key: "weights", label: t("Weights") },
              {
                key: "shares",
                label: t("Shares (MTM)"),
                title:
                  "Mark-to-market: enter share counts; nami marks each position to the as-of close and converts to USD"
              }
            ]}
          />
          <div className="upload-control">
            <Upload size={15} />
            <input
              type="file"
              accept=".csv,text/csv"
              aria-label="Upload holdings CSV"
              onChange={(e) => handleCsv(e.target.files?.[0] ?? null)}
            />
          </div>
          <div className="holding-editor">
            <div className="holding-row holding-row-head" aria-hidden="true">
              <span>{t("Ticker")}</span>
              <span>{isShares ? t("Shares") : t("Weight")}</span>
              <span />
            </div>
            {customRows.map((row, index) => (
              <div className="holding-row" key={row.id}>
                <input
                  value={row.ticker}
                  onChange={(event) => {
                    const next = [...customRows];
                    next[index] = { ...row, ticker: normalizeTicker(event.target.value) };
                    updateCustomRows(next);
                  }}
                  placeholder={t("Ticker")}
                  aria-label={`Ticker for holding ${index + 1}`}
                />
                <input
                  value={row.weight}
                  onChange={(event) => {
                    const next = [...customRows];
                    next[index] = { ...row, weight: event.target.value };
                    updateCustomRows(next);
                  }}
                  placeholder={isShares ? "100" : "0.25"}
                  inputMode={isShares ? "numeric" : "decimal"}
                  aria-label={`${isShares ? "Shares" : "Weight"} for holding ${index + 1}`}
                />
                <button
                  type="button"
                  className="holding-remove-button"
                  aria-label={`Remove ${
                    normalizeTicker(row.ticker)
                      ? `${normalizeTicker(row.ticker)} holding`
                      : `holding ${index + 1}`
                  }`}
                  onClick={() => removeCustomRow(index)}
                >
                  <Trash2 size={16} aria-hidden="true" />
                </button>
              </div>
            ))}
          </div>
          {weightSumInfo ? (
            <div className={`weight-total-bar ${weightSumInfo.balanced ? "is-ok" : "is-warn"}`}>
              <span>
                {lang === "ja"
                  ? `合計ウェイト: ${weightSumInfo.pctDisplay.toFixed(1)}%`
                  : `Total weight: ${weightSumInfo.pctDisplay.toFixed(1)}%`}
              </span>
              {!weightSumInfo.balanced ? (
                <button
                  type="button"
                  className="weight-normalize-btn"
                  onClick={normalizeCustomWeights}
                >
                  {lang === "ja" ? "100%に正規化" : "Normalize to 100%"}
                </button>
              ) : null}
            </div>
          ) : null}
          <div className="button-row">
            <button
              className="ghost-button"
              onClick={() =>
                updateCustomRows([
                  ...customRows,
                  { id: `row-${crypto.randomUUID()}`, ticker: "", weight: "0" }
                ])
              }
            >
              {t("Add row")}
            </button>
            <button
              className="ghost-button"
              disabled={hasCash}
              title={
                isShares
                  ? "Add a cash sleeve (USD amount, not shares)"
                  : "Add a cash sleeve (zero-exposure weight)"
              }
              onClick={() =>
                updateCustomRows([
                  ...customRows,
                  { id: `row-${crypto.randomUUID()}`, ticker: "CASH", weight: "0" }
                ])
              }
            >
              {t("Add cash")}
            </button>
            {!isShares ? (
              <button className="ghost-button" onClick={() => validateCustom()}>
                {t("Validate")}
              </button>
            ) : null}
          </div>
          {isShares ? (
            <p className="muted">
              {t(
                "Enter share counts. nami marks each position to the as-of close, converts to USD, and derives weights — true mark-to-market."
              )}
            </p>
          ) : validation.length ? (
            <div className="inline-error" role="alert">
              {validation.join(" ")}
            </div>
          ) : (
            <p className="muted">
              {t("Weights may be decimals near 1.0 or percentages near 100.")}
            </p>
          )}
        </>
      )}
    </section>
  );
}

export interface TopHoldingsSummary {
  rows: Array<{ ticker: string; weight: number }>;
  coverage: number;
  remaining: number;
}

export function summarizeTopHoldings(
  holdings: Record<string, number>,
  limit: number
): TopHoldingsSummary {
  const rowLimit = Math.max(0, Math.floor(limit));
  const entries = Object.entries(holdings)
    .map(([ticker, weight]) => ({ ticker, weight: Number(weight) }))
    .sort((left, right) => {
      const byWeight = right.weight - left.weight;
      if (byWeight !== 0) return byWeight;
      if (left.ticker < right.ticker) return -1;
      if (left.ticker > right.ticker) return 1;
      return 0;
    });
  const rows = entries.slice(0, rowLimit);

  return {
    rows,
    coverage: rows.reduce((total, row) => total + row.weight, 0),
    remaining: Math.max(0, entries.length - rows.length)
  };
}

function MiniHoldings({ holdings }: { holdings: Record<string, number> }) {
  const { lang, t } = useLanguage();
  const [expanded, setExpanded] = useState(false);
  useEffect(() => {
    setExpanded(false);
  }, [holdings]);
  const totalCount = Object.keys(holdings).length;
  const topSummary = summarizeTopHoldings(holdings, 8);
  const summary = expanded ? summarizeTopHoldings(holdings, totalCount) : topSummary;
  if (!summary.rows.length) {
    return <p className="muted mini-holdings-empty">{t("No holdings available.")}</p>;
  }

  const largest = Math.max(...summary.rows.map((row) => row.weight), 0);
  return (
    <div className="mini-holdings">
      <p className="mini-holdings-summary">
        {t("Top {count} · {coverage} of book", {
          count: summary.rows.length,
          coverage: formatPercent(summary.coverage, 1)
        })}
      </p>
      <ol
        className={`mini-holdings-list${expanded ? " is-expanded" : ""}`}
        aria-label="Largest holdings"
      >
        {summary.rows.map((row) => (
          <li key={row.ticker}>
            <span className="mini-holding-ticker">{row.ticker}</span>
            <span className="mini-holding-bar" aria-hidden="true">
              <span style={{ width: `${largest > 0 ? (row.weight / largest) * 100 : 0}%` }} />
            </span>
            <span className="mini-holding-weight">{formatPercent(row.weight, 1)}</span>
          </li>
        ))}
      </ol>
      {topSummary.remaining > 0 ? (
        <button
          type="button"
          className="mini-holdings-more mini-holdings-more-btn"
          aria-expanded={expanded}
          onClick={() => setExpanded((prev) => !prev)}
        >
          {expanded
            ? lang === "ja"
              ? "上位8件のみ表示"
              : "Show top 8"
            : t("+{count} more", { count: topSummary.remaining })}
        </button>
      ) : null}
    </div>
  );
}
