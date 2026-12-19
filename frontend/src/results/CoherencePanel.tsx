import { Activity, Sparkles } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { completeShocks } from "../api";
import { formatPercent, signedPercent } from "../charts";
import { factorDisplayName, formatFactorShock } from "../factors";
import { useLanguage } from "../i18n";
import type {
  AnalogEvent,
  FactorMetadataMap,
  PlausibilityBand,
  ScenarioResult,
  ShockCompletionResponse
} from "../types";

function bandLabel(band: PlausibilityBand, lang: "en" | "ja"): string {
  if (lang === "ja") {
    if (band === "typical") return "通常レンジ";
    if (band === "stressed") return "ストレス圏";
    if (band === "extreme") return "極端イベント";
    return "テール領域";
  }
  if (band === "typical") return "Typical";
  if (band === "stressed") return "Stressed";
  if (band === "extreme") return "Extreme";
  return "Tail";
}

function medianHorizonWeeks(
  result: ScenarioResult,
  analogEvents: Record<string, AnalogEvent>
): number {
  const engineHorizon = result.pnl_uncertainty?.horizon_weeks;
  if (typeof engineHorizon === "number" && Number.isFinite(engineHorizon) && engineHorizon > 0) {
    return Math.max(1, Math.min(26, Math.round(engineHorizon * 10) / 10));
  }
  const days = result.analogs_selected
    .map((a) => {
      const ev = analogEvents[a.event_id];
      if (!ev) return null;
      const start = Date.parse(ev.start_date);
      const end = Date.parse(ev.end_date);
      if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) return null;
      return (end - start) / 86_400_000;
    })
    .filter((d): d is number => d !== null)
    .sort((a, b) => a - b);
  if (!days.length) return 4;
  const midIdx = Math.floor(days.length / 2);
  const medianDays =
    days.length % 2 === 1 ? days[midIdx] : (days[midIdx - 1] + days[midIdx]) / 2;
  return Math.max(1, Math.min(26, Math.round((medianDays / 7) * 10) / 10));
}

function isCompleteShockCompletion(
  d: ShockCompletionResponse | null | undefined
): d is ShockCompletionResponse {
  return (
    d != null &&
    typeof d.horizon_weeks === "number" &&
    Number.isFinite(d.horizon_weeks) &&
    typeof d.mahalanobis_distance === "number" &&
    Number.isFinite(d.mahalanobis_distance) &&
    typeof d.shrinkage_delta === "number" &&
    Number.isFinite(d.shrinkage_delta) &&
    typeof d.chi2_tail_prob === "number" &&
    Number.isFinite(d.chi2_tail_prob)
  );
}

/** Lazy-loaded zero-LLM coherence audit panel on the Results Drivers tab.
 * Hydrates directly from `result.shock_completion` on Phase 58+ payloads, or
 * evaluates on demand against the as-of Ledoit-Wolf shrunk covariance matrix
 * (with AR(1) VIX horizon scaling & Student-t5 plausibility) for legacy payloads. */
export function CoherencePanel({
  result,
  analogEvents,
  factorMeta
}: {
  result: ScenarioResult;
  analogEvents: Record<string, AnalogEvent>;
  factorMeta: FactorMetadataMap;
}) {
  const { lang, ja, t } = useLanguage();
  const [data, setData] = useState<ShockCompletionResponse | null>(() =>
    isCompleteShockCompletion(result.shock_completion) ? result.shock_completion : null
  );
  const [malformedInline, setMalformedInline] = useState<boolean>(
    () => result.shock_completion != null && !isCompleteShockCompletion(result.shock_completion)
  );
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    const valid = isCompleteShockCompletion(result.shock_completion);
    setData(valid ? result.shock_completion! : null);
    setMalformedInline(result.shock_completion != null && !valid);
    setErr(null);
  }, [result]);

  const anchors = useMemo(() => {
    const map: Record<string, number> = {};
    for (const s of result.factor_shocks) {
      if (Math.abs(s.shock) > 1e-6) map[s.factor] = s.shock;
    }
    return map;
  }, [result.factor_shocks]);

  const horizonWeeks = useMemo(
    () => medianHorizonWeeks(result, analogEvents),
    [result, analogEvents]
  );

  if (Object.keys(anchors).length === 0) return null;

  async function handleRunAudit() {
    setBusy(true);
    setErr(null);
    try {
      const resp = await completeShocks({
        anchors,
        horizon_weeks: horizonWeeks,
        as_of_date: result.market_date,
        ...(result.portfolio_key && result.portfolio_key !== "custom"
          ? { portfolio_key: result.portfolio_key }
          : {
              portfolio_holdings: result.portfolio_holdings,
              portfolio_name: result.portfolio_name
            })
      });
      if (isCompleteShockCompletion(resp)) {
        setData(resp);
        setMalformedInline(false);
      } else {
        setErr(
          lang === "ja"
            ? "共分散整合性レスポンスが不完全なため表示できません。"
            : "Shock coherence response was incomplete and could not be displayed."
        );
      }
    } catch (exc) {
      setErr(exc instanceof Error ? exc.message : String(exc));
    } finally {
      setBusy(false);
    }
  }

  const factorLabel = (key: string) => {
    const jaFactor = lang === "ja" ? ja?.factors[key] : undefined;
    return jaFactor ? `${jaFactor.short} (${key})` : factorDisplayName(factorMeta, key, "short");
  };

  const isInlineCompleted = isCompleteShockCompletion(result.shock_completion);
  const tailProb = data ? (data.student_t_tail_prob ?? data.chi2_tail_prob) : null;
  const tailLabel = data?.student_t_tail_prob != null ? "p(t₅)" : "p";
  const horizonLabel = data ? Number(data.horizon_weeks.toFixed(1)) : null;
  const impliedImpacts = Array.isArray(data?.top_implied_impacts) ? data.top_implied_impacts : [];
  const tensionedShocks = Array.isArray(data?.tensioned_shocks) ? data.tensioned_shocks : [];
  const impliedShockKeys = data?.implied_shocks && typeof data.implied_shocks === "object"
    ? Object.keys(data.implied_shocks)
    : [];

  return (
    <div className="coherence-panel" aria-label={t("Shock coherence & correlated completion")}>
      <div className="coherence-head">
        <div className="coherence-title-group">
          <Activity size={14} aria-hidden="true" />
          <span>{t("Covariance coherence & correlated completion")}</span>
          <span className="muted coherence-tag">{t("Free, no LLM")}</span>
        </div>
        {!data ? (
          <button
            type="button"
            className="ghost-button coherence-btn"
            onClick={() => void handleRunAudit()}
            disabled={busy}
          >
            <Sparkles size={13} aria-hidden="true" />{" "}
            {busy ? t("Computing covariance…") : t("Check shock coherence")}
          </button>
        ) : (
          <span className={`plausibility-pill is-${data.plausibility_band}`}>
            {bandLabel(data.plausibility_band, lang)} · d = {data.mahalanobis_distance.toFixed(1)} ·{" "}
            {tailLabel} ={" "}
            {tailProb != null && tailProb < 0.001
              ? "<0.1%"
              : formatPercent(tailProb ?? data.chi2_tail_prob, 1)}
          </span>
        )}
      </div>

      {err ? <p className="field-note stress-pack-error">{err}</p> : null}
      {!data && malformedInline && !err ? (
        <p className="field-note muted" role="status">
          {lang === "ja"
            ? "保存データの共分散整合性項目が不完全です。「ショック整合性を検証」で再取得できます（無料・AI不使用）。"
            : "Saved shock coherence details are incomplete; run Check shock coherence to recompute (free, no LLM)."}
        </p>
      ) : null}

      {data ? (
        <div className="coherence-body">
          <div className="coherence-metrics">
            {data.anchored_pnl != null ? (
              <div>
                <span className="coherence-metric-label">{t("Modeled LLM factor P&L")}</span>
                <strong className={data.anchored_pnl < 0 ? "down" : "up"}>
                  {signedPercent(data.anchored_pnl)}
                </strong>
              </div>
            ) : null}
            {data.completed_pnl != null ? (
              <div>
                <span className="coherence-metric-label">
                  {t(
                    isInlineCompleted
                      ? "3y-covariance completed reference"
                      : "With correlated completion"
                  )}
                </span>
                <strong className={data.completed_pnl < 0 ? "down" : "up"}>
                  {signedPercent(data.completed_pnl)}
                </strong>
              </div>
            ) : null}
            {data.completion_delta != null ? (
              <div>
                <span className="coherence-metric-label">{t("Unshocked correlation spillover")}</span>
                <strong className={data.completion_delta < 0 ? "down" : "up"}>
                  {signedPercent(data.completion_delta)}
                </strong>
              </div>
            ) : null}
            <div>
              <span className="coherence-metric-label">{t("Horizon / Ledoit–Wolf δ")}</span>
              <strong>
                {horizonLabel}
                {lang === "ja" ? "週" : "w"} · δ={data.shrinkage_delta.toFixed(2)}
              </strong>
            </div>
          </div>

          {impliedImpacts.length > 0 ? (
            <div className="coherence-implied">
              <span className="coherence-implied-label">
                {t("Largest implied moves on unshocked factors:")}
              </span>
              <div className="coherence-implied-chips">
                {impliedImpacts.slice(0, 5).map((item) => (
                  <span key={item.factor} className="stress-pack-driver-chip">
                    {factorLabel(item.factor)}{" "}
                    {formatFactorShock(item.factor, item.implied_shock, factorMeta, 1)} →{" "}
                    <strong className={item.pnl_impact < 0 ? "down" : "up"}>
                      {signedPercent(item.pnl_impact)}
                    </strong>
                  </span>
                ))}
              </div>
            </div>
          ) : null}

          {tensionedShocks.length > 0 ? (
            <div className="coherence-implied">
              <span className="coherence-implied-label">
                {t("Largest conditional tensions (proposed vs. covariance-implied):")}
              </span>
              <div className="coherence-implied-chips">
                {tensionedShocks.slice(0, 5).map((item) => (
                  <span key={item.factor} className="stress-pack-driver-chip">
                    {factorLabel(item.factor)}{" "}
                    {formatFactorShock(item.factor, item.proposed_shock, factorMeta, 1)}{" "}
                    {lang === "ja" ? "対 推計" : "vs"}{" "}
                    {formatFactorShock(item.factor, item.conditional_expected, factorMeta, 1)}{" "}
                    <strong className="coherence-tension-z">
                      ({item.conditional_z > 0 ? "+" : ""}
                      {Number.isFinite(item.conditional_z) ? item.conditional_z.toFixed(1) : "—"}σ)
                    </strong>
                  </span>
                ))}
              </div>
            </div>
          ) : null}

          <p className="hint coherence-note">
            {lang === "ja"
              ? impliedShockKeys.length === 0
                ? `全 ${data.dof ?? 0} ファクターに明示ショックが設定されています。同時発生尤度（Student-t₅）と各ファクターの条件付き乖離（z値）を過去3年のLedoit–Wolf縮小共分散（${horizonLabel}週換算・AR(1) VIXスケーリング）で参考監査しています。`
                : `明示ショック（${data.dof ?? 0} ファクター）の同時発生尤度（Student-t₅）を過去3年のLedoit–Wolf縮小共分散（${horizonLabel}週換算・AR(1) VIXスケーリング）で評価した参考値です。ヘッドラインP&LはLLMの直接ショックで計算され、3年共分散補完で上書きされません。`
              : impliedShockKeys.length === 0
                ? `All ${data.dof ?? 0} factors were explicitly shocked. Scores joint Mahalanobis plausibility (Student-t₅) and leave-one-out conditional tensions under the 3y Ledoit–Wolf shrunk covariance (${horizonLabel}w horizon, AR(1) VIX scaling).`
                : `Advisory 3y Ledoit–Wolf covariance audit (${horizonLabel}w horizon, AR(1) VIX scaling) scoring joint Student-t₅ plausibility and reference implied moves on unshocked factors. Headline P&L is priced directly from the LLM shock vector and is not overwritten by 3y covariance completion.`}
          </p>
        </div>
      ) : null}
    </div>
  );
}
