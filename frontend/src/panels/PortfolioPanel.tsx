import { Suspense, lazy, useEffect, useRef, useState } from "react";
import type { RefObject } from "react";
import { Table2, Trash2, Upload } from "lucide-react";
import { toApiError, validatePortfolio } from "../api";
import { ChoiceGroup } from "../ChoiceGroup";
import { formatPercent, normalizeTicker } from "../charts";
import { holdingsFromRows, parseCsv } from "../holdings";
import type { HoldingRow, HoldingUnits, PortfolioMode } from "../holdings";
import { useLanguage } from "../i18n";
import type {
  AccessResponse,
  PortfolioGroupRecord,
  SamplePortfolio,
  SavedPortfolioRecord
} from "../types";

const AdminSavedPortfolioView = lazy(() =>
  import("./AdminPortfolioControls").then((m) => ({ default: m.AdminSavedPortfolioView }))
);
const AdminCustomSaveBar = lazy(() =>
  import("./AdminPortfolioControls").then((m) => ({ default: m.AdminCustomSaveBar }))
);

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
  setCustomBenchmark,
  savedPortfolios = [],
  savedPortfolioId = null,
  portfolioGroups = [],
  activeGroupId = null,
  onSelectSavedPortfolio,
  onSelectGroup,
  onEditSavedPortfolio,
  onCreateNewPortfolio,
  onManageLibrary,
  editingSavedPortfolio = null,
  onSavedPortfolioSaved,
  onUnlinkEditingPortfolio,
  navInput,
  onForbidden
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
  savedPortfolios?: SavedPortfolioRecord[];
  savedPortfolioId?: string | null;
  portfolioGroups?: PortfolioGroupRecord[];
  activeGroupId?: string | null;
  onSelectSavedPortfolio?: (id: string) => void;
  onSelectGroup?: (id: string) => void;
  onEditSavedPortfolio?: (rec: SavedPortfolioRecord) => void;
  onCreateNewPortfolio?: () => void;
  onManageLibrary?: () => void;
  editingSavedPortfolio?: SavedPortfolioRecord | null;
  onSavedPortfolioSaved?: (rec: SavedPortfolioRecord) => void;
  onUnlinkEditingPortfolio?: () => void;
  navInput?: string;
  onForbidden?: () => void;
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
    let net = 0;
    let gross = 0;
    let count = 0;
    let hasShort = false;
    for (const val of Object.values(holdingsFromRows(customRows))) {
      if (Number.isFinite(val) && val !== 0) {
        net += val;
        gross += Math.abs(val);
        if (val < 0) hasShort = true;
        count += 1;
      }
    }
    if (count === 0) return null;
    const isPctScale = hasShort ? gross > 5 : net > 2;
    const pctDisplay = isPctScale ? net : net * 100;
    const grossPctDisplay = isPctScale ? gross : gross * 100;
    const isFunded = Math.abs(pctDisplay - 100) <= 0.5 && grossPctDisplay <= 500;
    const isDollarNeutral =
      hasShort && Math.abs(pctDisplay) <= 0.5 && grossPctDisplay >= 10 && grossPctDisplay <= 500;
    const balanced = hasShort ? isFunded || isDollarNeutral : Math.abs(pctDisplay - 100) <= 0.5;
    return {
      total: net,
      gross,
      hasShort,
      isPctScale,
      pctDisplay,
      grossPctDisplay,
      balanced
    };
  })();

  function normalizeCustomWeights() {
    if (!weightSumInfo || weightSumInfo.hasShort || weightSumInfo.total <= 0) return;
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
          ariaLabel={lang === "ja" ? "ポートフォリオ種別" : "Portfolio source"}
          className="segmented"
          value={portfolioMode}
          onChange={setPortfolioMode}
          options={[
            { key: "sample", label: t("Sample") },
            { key: "saved", label: t("My portfolios") },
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
      ) : portfolioMode === "saved" ? (
        <Suspense fallback={null}>
          <AdminSavedPortfolioView
            portfolioSelectRef={portfolioSelectRef}
            savedPortfolios={savedPortfolios}
            savedPortfolioId={savedPortfolioId}
            portfolioGroups={portfolioGroups}
            activeGroupId={activeGroupId}
            onSelectSavedPortfolio={(id) => onSelectSavedPortfolio?.(id)}
            onSelectGroup={(id) => onSelectGroup?.(id)}
            onEditSavedPortfolio={(rec) => onEditSavedPortfolio?.(rec)}
            onCreateNewPortfolio={() =>
              onCreateNewPortfolio ? onCreateNewPortfolio() : setPortfolioMode("custom")
            }
            onManageLibrary={onManageLibrary}
          />
        </Suspense>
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
            ariaLabel={lang === "ja" ? "保有数量の単位" : "Holding units"}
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
                {weightSumInfo.hasShort
                  ? lang === "ja"
                    ? `ネット: ${weightSumInfo.pctDisplay.toFixed(1)}% · グロス: ${weightSumInfo.grossPctDisplay.toFixed(1)}%`
                    : `Net: ${weightSumInfo.pctDisplay.toFixed(1)}% · Gross: ${weightSumInfo.grossPctDisplay.toFixed(1)}%`
                  : lang === "ja"
                    ? `合計ウェイト: ${weightSumInfo.pctDisplay.toFixed(1)}%`
                    : `Total weight: ${weightSumInfo.pctDisplay.toFixed(1)}%`}
              </span>
              {!weightSumInfo.balanced && !weightSumInfo.hasShort ? (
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
              {lang === "ja"
                ? "ウェイトは合計1.0の小数または100%表記で入力可能。ショート（負ウェイト）による130/30やドル中立ブックにも対応。"
                : "Weights may be decimals near 1.0 or percentages near 100. Negative weights are supported for funded long/short (e.g. 130/30) and dollar-neutral books."}
            </p>
          )}
          {onSavedPortfolioSaved ? (
            <Suspense fallback={null}>
              <AdminCustomSaveBar
                customName={customName}
                customRows={customRows}
                customUnits={customUnits}
                customBenchmark={customBenchmark}
                navInput={navInput}
                editingPortfolio={editingSavedPortfolio}
                onReplaceRows={(rows) => {
                  updateCustomRows(rows);
                  void validateCustom(rows);
                }}
                onSaved={onSavedPortfolioSaved}
                onUnlinkEditing={onUnlinkEditingPortfolio}
                onForbidden={onForbidden}
              />
            </Suspense>
          ) : null}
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
      const byWeight = Math.abs(right.weight) - Math.abs(left.weight);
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

  const largest = Math.max(...summary.rows.map((row) => Math.abs(row.weight)), 0);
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
        aria-label={lang === "ja" ? "主要保有銘柄" : "Largest holdings"}
      >
        {summary.rows.map((row) => (
          <li key={row.ticker}>
            <span className="mini-holding-ticker">{row.ticker}</span>
            <span className="mini-holding-bar" aria-hidden="true">
              <span style={{ width: `${largest > 0 ? (Math.abs(row.weight) / largest) * 100 : 0}%` }} />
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
