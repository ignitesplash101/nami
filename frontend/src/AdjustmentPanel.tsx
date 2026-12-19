import { useEffect, useMemo, useRef, useState } from "react";
import { RotateCcw, Sliders, X } from "lucide-react";
import { adjustScenarioShocks, toApiError } from "./api";
import type { ApiError } from "./api";
import { formatPercent } from "./charts";
import { ErrorNotice } from "./ErrorNotice";
import {
  factorDisplayName,
  factorShockToInputValue,
  factorUnit,
  formatFactorShock,
  inputValueToFactorShock
} from "./factors";
import { formatDateTime } from "./format";
import { useLanguage } from "./i18n";
import { previewAdjustedPnl } from "./results/adjustPreview";
import { useToasts } from "./toast";
import type {
  FactorMetadataMap,
  ScenarioResult,
  ScenarioRunResponse,
  ShockAdjustment
} from "./types";

interface AdjustmentPanelProps {
  envelope: ScenarioRunResponse;
  canonicalSnapshot: ScenarioResult;
  factorMeta: FactorMetadataMap;
  onResult: (response: ScenarioRunResponse) => void;
  prefillRerun: (text: string) => void;
  onForbidden?: () => void;
}

interface SliderRow {
  factor: string;
  value: number;
}

function rowsFromResult(result: ScenarioResult): SliderRow[] {
  return result.factor_shocks.map((shock) => ({
    factor: shock.factor,
    value: shock.shock
  }));
}

function clampPhysicalShock(unit: string, value: number): number {
  if (!Number.isFinite(value)) return 0;
  if (unit === "yield_change") return Math.max(-0.25, Math.min(0.25, value));
  if (unit === "log_return") return Math.max(-3.5, Math.min(3.5, value));
  return Math.max(-0.949, Math.min(5.0, value));
}

export function AdjustmentPanel({
  envelope,
  canonicalSnapshot,
  factorMeta,
  onResult,
  prefillRerun,
  onForbidden
}: AdjustmentPanelProps) {
  const result = envelope.result;
  const cacheKey = envelope.cache_key;
  const { lang, ja, t } = useLanguage();
  const { push } = useToasts();
  const factorLabel = (key: string) =>
    lang === "ja" && ja?.factors[key]
      ? `${ja.factors[key].full} (${key})`
      : factorDisplayName(factorMeta, key);

  const [rows, setRows] = useState<SliderRow[]>(() => rowsFromResult(result));
  const [adjustmentText, setAdjustmentText] = useState("");
  const [isAdjusting, setIsAdjusting] = useState(false);
  const [error, setError] = useState<ApiError | string | null>(null);
  const [rerunSuggestion, setRerunSuggestion] = useState<string | null>(null);
  const reqGenRef = useRef(0);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      reqGenRef.current += 1;
    };
  }, []);

  // Reset slider state when a new canonical scenario lands and invalidate in-flight adjustments.
  useEffect(() => {
    reqGenRef.current += 1;
    setRows(rowsFromResult(result));
    setRerunSuggestion(null);
    setError(null);
    setIsAdjusting(false);
  }, [result]);

  const canonicalShocks = useMemo(() => {
    const map = new Map<string, number>();
    for (const fs of canonicalSnapshot.factor_shocks) {
      map.set(fs.factor, fs.shock);
    }
    return map;
  }, [canonicalSnapshot]);

  // All canonical factors are freely tunable within physical sanity bounds
  // (analog ranges are advisory references, never locks). Sorted by |naive
  // contribution| so the impactful drivers lead.
  const orderedRows = useMemo(() => {
    const naive = result.portfolio_pnl.by_factor_naive;
    return rows
      .map((row, index) => {
        const env = result.factor_envelope[row.factor];
        const envLo = env?.min ?? env?.p10 ?? null;
        const envHi = env?.max ?? env?.p90 ?? null;
        return {
          row,
          index,
          envLo,
          envHi,
          count: env?.count ?? 0,
          impact: Math.abs(naive[row.factor] ?? 0)
        };
      })
      .sort((a, b) => b.impact - a.impact);
  }, [rows, result]);

  const preview = useMemo(() => previewAdjustedPnl(result, rows), [result, rows]);
  const changedFromCanonical = rows.filter(
    (row) => Math.abs(row.value - (canonicalShocks.get(row.factor) ?? row.value)) > 1e-9
  ).length;

  if (!cacheKey) {
    return null;
  }

  function setValue(index: number, value: number) {
    setRows((prev) => {
      const next = [...prev];
      next[index] = { ...next[index], value };
      return next;
    });
  }

  function resetAll() {
    setRows(rowsFromResult(canonicalSnapshot));
  }

  async function applyManual() {
    if (!cacheKey) return;
    const gen = ++reqGenRef.current;
    setError(null);
    setRerunSuggestion(null);
    setIsAdjusting(true);
    try {
      const overrides: Record<string, number> = {};
      for (const row of rows) {
        overrides[row.factor] = row.value;
      }
      const response = await adjustScenarioShocks({
        cache_key: cacheKey,
        overrides,
        benchmark: result.benchmark_ticker
      });
      if (!mountedRef.current || reqGenRef.current !== gen) return;
      onResult(response);
      push({ variant: "success", message: t("Adjustment applied.") });
    } catch (exc) {
      if (!mountedRef.current || reqGenRef.current !== gen) return;
      const err = toApiError(exc);
      if (err.kind === "forbidden") onForbidden?.();
      setError(err);
    } finally {
      if (mountedRef.current && reqGenRef.current === gen) setIsAdjusting(false);
    }
  }

  async function applyPrompt() {
    if (!cacheKey || !adjustmentText.trim()) return;
    const gen = ++reqGenRef.current;
    setError(null);
    setRerunSuggestion(null);
    setIsAdjusting(true);
    try {
      const response = await adjustScenarioShocks({
        cache_key: cacheKey,
        adjustment_text: adjustmentText.trim(),
        benchmark: result.benchmark_ticker
      });
      if (!mountedRef.current || reqGenRef.current !== gen) return;
      onResult(response);
      push({ variant: "success", message: t("Adjustment applied.") });
      setAdjustmentText("");
    } catch (exc) {
      if (!mountedRef.current || reqGenRef.current !== gen) return;
      const err = toApiError(exc);
      if (err.kind === "forbidden") onForbidden?.();
      // kind dispatch via X-Error-Code — the rejection_reason detail is LLM
      // free text, so string-matching it can never be sound.
      if (err.kind === "rerun_required") {
        setRerunSuggestion(err.detail);
      } else {
        setError(err);
      }
    } finally {
      if (mountedRef.current && reqGenRef.current === gen) setIsAdjusting(false);
    }
  }

  const previewTone =
    preview.total != null ? (preview.total > 0 ? "up" : preview.total < 0 ? "down" : "") : "";

  return (
    <section className="result-card adjustment-card">
      <div className="card-heading">
        <div>
          <p className="eyebrow">{lang === "ja" ? "反復調整" : "Iterate"}</p>
          <h3>{t("Adjust factor shocks")}</h3>
          <p className="muted card-subtitle">
            {lang === "ja"
              ? "元のナラティブと類似イベントを再利用するため数秒で再計算できます。"
              : "Edits reuse the original narrative and analogs — they run in seconds."}
          </p>
        </div>
        <Sliders size={18} />
      </div>

      <div className="adjust-prompt">
        <label htmlFor="adjustment-text">
          {lang === "ja" ? "調整内容を自然言語で指定" : "Describe an adjustment"}
        </label>
        <textarea
          id="adjustment-text"
          value={adjustmentText}
          onChange={(event) => setAdjustmentText(event.target.value)}
          placeholder={
            lang === "ja"
              ? "例：「金利ショックを強める」「クレジット要因を除外する」"
              : 'e.g. "make rates shock larger", "remove the credit component"'
          }
          disabled={isAdjusting}
        />
        <div className="button-row adjust-prompt-actions">
          <button
            className="ghost-button"
            onClick={applyPrompt}
            disabled={isAdjusting || !adjustmentText.trim()}
          >
            {lang === "ja" ? "調整を適用" : "Apply adjustment"}
          </button>
          <span className="meta-pill" data-testid="adjust-nl-cost-disclosure">
            {lang === "ja"
              ? "サービスAI利用 · 利用者課金なし"
              : "Uses service AI · no end-user charge"}
          </span>
        </div>
      </div>

      {preview.editedCount > 0 ? (
        <div className="adjust-preview" role="status">
          {preview.total != null ? (
            <span>
              {lang === "ja" ? "編集後の試算: " : "After your edits: "}
              <strong className={previewTone}>{formatPercent(preview.total)}</strong>{" "}
              <span className="muted">
                {lang === "ja"
                  ? "プレビュー — 正確な寄与度には「P&Lを再計算」を実行"
                  : "preview — Recalculate for exact attribution"}
              </span>
            </span>
          ) : (
            <span className="muted">
              {lang === "ja"
                ? "0から再調整されたファクターはプレビュー不可 — 正確な結果には再計算を実行してください。"
                : "Preview unavailable for factors re-tuned from 0 — Recalculate for the exact result."}
            </span>
          )}
        </div>
      ) : null}

      <div className="button-row adjust-actions">
        <button className="primary-button" onClick={applyManual} disabled={isAdjusting}>
          {isAdjusting
            ? lang === "ja"
              ? "再計算中…"
              : "Recalculating..."
            : lang === "ja"
              ? "P&Lを再計算"
              : "Recalculate P&L"}
        </button>
        <button className="ghost-button" onClick={resetAll} disabled={isAdjusting}>
          {lang === "ja" ? "正規値に戻す" : "Reset to canonical"}
        </button>
        <span className="meta-pill" data-testid="adjust-manual-cost-disclosure">
          {lang === "ja" ? "$0 · AI不使用（エンジン再計算）" : "$0 · No AI (engine recalculate)"}
        </span>
        {changedFromCanonical > 0 ? (
          <span className="muted adjust-changed-count">
            {lang === "ja"
              ? `${rows.length} 件中 ${changedFromCanonical} 件を変更`
              : `${changedFromCanonical} of ${rows.length} changed`}
          </span>
        ) : null}
      </div>

      {orderedRows.length > 0 ? (
        <>
          <h4 className="adjust-section-title">{t("Fine-tune shocks")}</h4>
          <div className="adjust-tunable">
            {orderedRows.map(({ row, index, envLo, envHi, count }) => {
              const canonical = canonicalShocks.get(row.factor) ?? row.value;
              const changed = Math.abs(row.value - canonical) > 1e-9;
              const isRemoved = row.value === 0 && canonical !== 0;
              const unit = factorUnit(factorMeta, row.factor);
              const isBps = unit === "yield_change";
              const isLog = unit === "log_return";
              const fmtShock = (val: number) => formatFactorShock(row.factor, val, factorMeta, isBps ? 1 : 2);
              const defaultSpan = isBps ? 0.03 : isLog ? 1.0 : 0.4;
              const sliderLo = clampPhysicalShock(
                unit,
                Math.min(envLo ?? -defaultSpan, canonical, row.value, -defaultSpan)
              );
              const sliderHi = clampPhysicalShock(
                unit,
                Math.max(envHi ?? defaultSpan, canonical, row.value, defaultSpan)
              );
              const sliderStep = isBps || row.factor === "SHY" ? 0.0005 : 0.005;
              const hasAdvisoryRange = count >= 3 && envLo != null && envHi != null;
              const outsideAnalogs =
                hasAdvisoryRange &&
                Math.abs(row.value) > 1e-9 &&
                (row.value < envLo! - 1e-9 || row.value > envHi! + 1e-9);
              return (
                <div key={row.factor} className={`adjust-row${changed ? " changed" : ""}`}>
                  <div className="adjust-row-head">
                    <strong>{factorLabel(row.factor)}</strong>
                    <span className="muted">
                      {hasAdvisoryRange
                        ? lang === "ja"
                          ? `参考アナログ幅 ${fmtShock(envLo!)} 〜 ${fmtShock(envHi!)}${outsideAnalogs ? " · 類似レンジ外" : ""}`
                          : `analog ref ${fmtShock(envLo!)} to ${fmtShock(envHi!)}${outsideAnalogs ? " · outside analogs" : ""}`
                        : lang === "ja"
                          ? `類似観測少 (n=${count}) · 自由に調整可`
                          : `thin analog evidence (n=${count}) · freely tunable`}
                    </span>
                  </div>
                  <div className="adjust-row-controls">
                    <input
                      type="range"
                      min={sliderLo}
                      max={sliderHi}
                      step={sliderStep}
                      value={row.value}
                      onChange={(event) => setValue(index, Number(event.target.value))}
                      disabled={isAdjusting}
                      aria-label={`${factorDisplayName(factorMeta, row.factor)} shock (slider)`}
                    />
                    <span className="pct-input">
                      <input
                        type="number"
                        step={isBps ? 5 : 0.5}
                        value={factorShockToInputValue(row.factor, row.value, factorMeta)}
                        onChange={(event) =>
                          setValue(
                            index,
                            clampPhysicalShock(
                              unit,
                              inputValueToFactorShock(row.factor, Number(event.target.value), factorMeta)
                            )
                          )
                        }
                        onBlur={() =>
                          setValue(
                            index,
                            row.value === 0 ? 0 : clampPhysicalShock(unit, row.value)
                          )
                        }
                        disabled={isAdjusting}
                        aria-label={`${factorDisplayName(factorMeta, row.factor)} shock value (${isBps ? "bps" : "percent"})`}
                      />
                      <span aria-hidden="true">{isBps ? "bps" : "%"}</span>
                    </span>
                    <button
                      className="ghost-button"
                      onClick={() => setValue(index, isRemoved ? canonical : 0)}
                      disabled={isAdjusting}
                      title={
                        isRemoved
                          ? "Restore this factor's proposed shock"
                          : "Remove this factor from the scenario"
                      }
                    >
                      {isRemoved ? (
                        <>
                          <RotateCcw size={13} /> Restore
                        </>
                      ) : (
                        <>
                          <X size={13} /> Remove
                        </>
                      )}
                    </button>
                  </div>
                  {changed ? (
                    <div className="adjust-row-meta">
                      <span>
                        Canonical {fmtShock(canonical)} {"->"} Current {fmtShock(row.value)}
                      </span>
                    </div>
                  ) : null}
                </div>
              );
            })}
          </div>
        </>
      ) : null}

      {error ? (
        <ErrorNotice
          variant="inline"
          error={error}
          onRerun={
            typeof error !== "string" && error.kind === "expired"
              ? () => prefillRerun(result.scenario_text)
              : undefined
          }
        />
      ) : null}
      {rerunSuggestion ? (
        <div className="rerun-suggestion">
          <p>{rerunSuggestion}</p>
          <button
            className="ghost-button"
            onClick={() =>
              prefillRerun(`${result.scenario_text}\n\nAlso: ${adjustmentText.trim()}`)
            }
          >
            Pre-fill rerun in Scenario panel
          </button>
        </div>
      ) : null}

      {result.adjustment_history.length > 0 ? (
        <AdjustmentHistory history={result.adjustment_history} factorMeta={factorMeta} />
      ) : null}
    </section>
  );
}

function AdjustmentHistory({
  history,
  factorMeta
}: {
  history: ShockAdjustment[];
  factorMeta: FactorMetadataMap;
}) {
  return (
    <div className="adjustment-history">
      <h4>Adjustment history</h4>
      <ol>
        {history.map((entry, index) => (
          <li key={index}>
            <span className="kind">{entry.kind}</span>
            <span className="time">{formatDateTime(entry.timestamp)}</span>
            {entry.prompt_text ? <em>{entry.prompt_text}</em> : null}
            <span className="changes">
              {Object.entries(entry.changed_factors)
                .map(([factor, [before, after]]) => {
                  const isBps = factorUnit(factorMeta, factor) === "yield_change";
                  const fmt = (v: number) =>
                    formatFactorShock(factor, v, factorMeta, isBps ? 1 : 2);
                  return `${factorDisplayName(factorMeta, factor)}: ${fmt(before)} -> ${fmt(after)}`;
                })
                .join(" | ")}
            </span>
          </li>
        ))}
      </ol>
    </div>
  );
}
