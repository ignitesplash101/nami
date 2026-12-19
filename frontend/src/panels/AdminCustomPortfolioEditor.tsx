import { Suspense, lazy, useRef, useState } from "react";
import { Trash2, Upload } from "lucide-react";
import { toApiError, validatePortfolio } from "../api";
import { ChoiceGroup } from "../ChoiceGroup";
import { holdingsFromRows, parseCsv } from "../holdings";
import type { HoldingRow, HoldingUnits } from "../holdings";
import { useLanguage } from "../i18n";
import { normalizeTicker } from "../numberFormat";
import type { SavedPortfolioRecord } from "../types";

const AdminCustomSaveBar = lazy(() =>
  import("./AdminPortfolioControls").then((m) => ({ default: m.AdminCustomSaveBar }))
);

export interface AdminCustomPortfolioEditorProps {
  customName: string;
  setCustomName: (name: string) => void;
  customRows: HoldingRow[];
  setCustomRows: (rows: HoldingRow[]) => void;
  customUnits: HoldingUnits;
  setCustomUnits: (units: HoldingUnits) => void;
  customBenchmark: string;
  setCustomBenchmark: (ticker: string) => void;
  editingSavedPortfolio: SavedPortfolioRecord | null;
  onSavedPortfolioSaved?: (rec: SavedPortfolioRecord) => void;
  onUnlinkEditingPortfolio?: () => void;
  navInput?: string;
  onForbidden?: () => void;
}

export function AdminCustomPortfolioEditor({
  customName,
  setCustomName,
  customRows,
  setCustomRows,
  customUnits,
  setCustomUnits,
  customBenchmark,
  setCustomBenchmark,
  editingSavedPortfolio,
  onSavedPortfolioSaved,
  onUnlinkEditingPortfolio,
  navInput,
  onForbidden
}: AdminCustomPortfolioEditorProps) {
  const { lang, t } = useLanguage();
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
  );
}
