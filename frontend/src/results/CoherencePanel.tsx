import { Activity, Sparkles } from "lucide-react";
import { useMemo, useState } from "react";
import { completeShocks } from "../api";
import { formatPercent } from "../charts";
import { factorDisplayName } from "../factors";
import { useLanguage } from "../i18n";
import type {
  AnalogEvent,
  FactorMetadataMap,
  PlausibilityBand,
  ScenarioResult,
  ShockCompletionResponse
} from "../types";

function signedPercent(value: number): string {
  return `${value > 0 ? "+" : ""}${formatPercent(value)}`;
}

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
  const mid = days[Math.floor(days.length / 2)];
  return Math.max(1, Math.min(26, Math.round((mid / 7) * 10) / 10));
}

/** Lazy-loaded zero-LLM coherence audit panel on the Results Drivers tab.
 * Evaluates the scenario's explicit factor shocks against the Ledoit-Wolf
 * shrunk weekly covariance matrix: joint Mahalanobis plausibility + conditional
 * Gaussian completion of unshocked correlated factors. */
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
  const [data, setData] = useState<ShockCompletionResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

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
        ...(result.portfolio_key && result.portfolio_key !== "custom"
          ? { portfolio_key: result.portfolio_key }
          : {
              portfolio_holdings: result.portfolio_holdings,
              portfolio_name: result.portfolio_name
            })
      });
      setData(resp);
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
            {bandLabel(data.plausibility_band, lang)} · d = {data.mahalanobis_distance.toFixed(1)} ·
            p = {data.chi2_tail_prob < 0.001 ? "<0.1%" : formatPercent(data.chi2_tail_prob, 1)}
          </span>
        )}
      </div>

      {err ? <p className="field-note stress-pack-error">{err}</p> : null}

      {data ? (
        <div className="coherence-body">
          <div className="coherence-metrics">
            {data.anchored_pnl != null ? (
              <div>
                <span className="coherence-metric-label">{t("Direct shocked factors P&L")}</span>
                <strong className={data.anchored_pnl < 0 ? "down" : "up"}>
                  {signedPercent(data.anchored_pnl)}
                </strong>
              </div>
            ) : null}
            {data.completed_pnl != null ? (
              <div>
                <span className="coherence-metric-label">{t("With correlated completion")}</span>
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
                {data.horizon_weeks}w · δ={data.shrinkage_delta.toFixed(2)}
              </strong>
            </div>
          </div>

          {data.top_implied_impacts.length > 0 ? (
            <div className="coherence-implied">
              <span className="coherence-implied-label">
                {t("Largest implied moves on unshocked factors:")}
              </span>
              <div className="coherence-implied-chips">
                {data.top_implied_impacts.slice(0, 5).map((item) => (
                  <span key={item.factor} className="stress-pack-driver-chip">
                    {factorLabel(item.factor)} {signedPercent(item.implied_shock)} →{" "}
                    <strong className={item.pnl_impact < 0 ? "down" : "up"}>
                      {signedPercent(item.pnl_impact)}
                    </strong>
                  </span>
                ))}
              </div>
            </div>
          ) : null}

          {data.tensioned_shocks && data.tensioned_shocks.length > 0 ? (
            <div className="coherence-implied">
              <span className="coherence-implied-label">
                {t("Largest conditional tensions (proposed vs. covariance-implied):")}
              </span>
              <div className="coherence-implied-chips">
                {data.tensioned_shocks.slice(0, 5).map((item) => (
                  <span key={item.factor} className="stress-pack-driver-chip">
                    {factorLabel(item.factor)} {signedPercent(item.proposed_shock)}{" "}
                    {lang === "ja" ? "vs 推計" : "vs"}{" "}
                    {signedPercent(item.conditional_expected)} (
                    <strong className="coherence-tension-z">
                      {item.conditional_z > 0 ? "+" : ""}
                      {item.conditional_z.toFixed(1)}σ
                    </strong>
                    )
                  </span>
                ))}
              </div>
            </div>
          ) : null}

          <p className="hint coherence-note">
            {lang === "ja"
              ? Object.keys(data.implied_shocks).length === 0
                ? `全 ${data.dof} ファクターに明示ショックが設定されているため未指定波及は 0% です。同時発生尤度と各ファクターの条件付き乖離（z値）を過去3年のLedoit–Wolf縮小共分散（${data.horizon_weeks}週換算）で評価しています。`
                : `明示ショック（${data.dof} ファクター）の同時発生尤度を過去3年のLedoit–Wolf縮小共分散（${data.horizon_weeks}週換算）で評価し、未指定ファクターの条件付き期待変動を補完した参考指標です。`
              : Object.keys(data.implied_shocks).length === 0
                ? `All ${data.dof} factors were explicitly shocked (zero unshocked spillover). Scores joint Mahalanobis plausibility and leave-one-out conditional tensions under the 3y Ledoit–Wolf shrunk covariance (${data.horizon_weeks}w horizon).`
                : `Scores the joint Mahalanobis distance of the ${data.dof} explicit shocks under the 3y Ledoit–Wolf shrunk covariance (scaled to ${data.horizon_weeks}w) and projects conditional moves onto unshocked factors.`}
          </p>
        </div>
      ) : null}
    </div>
  );
}
