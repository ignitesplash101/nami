import type { PortfolioValuationResponse } from "./types";

export type PricingCoverageState = "unavailable" | "genuine_zero" | "partial" | "stale" | "full";
export type ModelingCoverageState = "unavailable" | "genuine_zero" | "partial" | "full";

export interface CoverageStatusSummary {
  hasConflict: boolean;
  conflictLabel: string | null;
  pricingState: PricingCoverageState;
  pricingWeight: number | null;
  pricingLabel: string;
  pricingTone: "ok" | "warn" | "down" | "muted";
  modelingState: ModelingCoverageState;
  modelingWeight: number | null;
  modelingLabel: string;
  modelingTone: "ok" | "warn" | "muted";
}

function pctText(w: number): string {
  return `${Math.round(Math.max(0, Math.min(1, w)) * 100)}%`;
}

/** Independently classifies pricing coverage, risk-modeling coverage, and aggregation
 * conflicts so missing, stale, genuine 0%, partial, and full states are never conflated. */
export function describeCoverageStates(
  valuation: PortfolioValuationResponse | null | undefined,
  lang: "en" | "ja"
): CoverageStatusSummary {
  const isJa = lang === "ja";
  const hasConflict = Boolean(
    valuation?.valuation_unresolved ||
      (valuation?.aggregation_conflicts && valuation.aggregation_conflicts.length > 0)
  );
  const conflictCount = valuation?.aggregation_conflicts?.length ?? 0;
  const conflictLabel = hasConflict
    ? isJa
      ? conflictCount > 0
        ? `集計重複 (${conflictCount}件)`
        : "集計重複あり"
      : conflictCount > 0
        ? `Aggregation conflict (${conflictCount})`
        : "Aggregation conflict"
    : null;

  const cov = valuation?.coverage;
  const hasPricingNums =
    cov != null &&
    typeof cov.directly_priced_weight === "number" &&
    Number.isFinite(cov.directly_priced_weight);

  let pricingState: PricingCoverageState = "unavailable";
  let pricingWeight: number | null = null;
  let pricingLabel = isJa ? "時価 未取得" : "Pricing unavailable";
  let pricingTone: "ok" | "warn" | "down" | "muted" = "muted";

  if (hasPricingNums && cov) {
    const pricedW =
      cov.directly_priced_weight +
      (Number.isFinite(cov.manually_valued_weight) ? cov.manually_valued_weight : 0) +
      (Number.isFinite(cov.cash_par_weight) ? cov.cash_par_weight : 0);
    const missingCnt = cov.missing_price_count ?? 0;
    const unknownCnt = cov.unknown_value_count ?? 0;
    const staleCnt = cov.stale_price_count ?? 0;
    pricingWeight = pricedW;

    if (pricedW <= 1e-6 && (missingCnt > 0 || unknownCnt > 0 || (valuation?.positions?.length ?? 0) > 0)) {
      pricingState = "genuine_zero";
      pricingLabel = isJa ? "時価 0%（未取得）" : "Priced 0% (missing)";
      pricingTone = "down";
    } else if (missingCnt > 0 || unknownCnt > 0 || pricedW < 0.995) {
      pricingState = "partial";
      pricingLabel = isJa
        ? `時価 ${pctText(pricedW)}（一部欠落）`
        : `Priced ${pctText(pricedW)} (partial)`;
      pricingTone = "warn";
    } else if (staleCnt > 0) {
      pricingState = "stale";
      pricingLabel = isJa
        ? `時価 ${pctText(pricedW)}（${staleCnt}件古い）`
        : `Priced ${pctText(pricedW)} (${staleCnt} stale)`;
      pricingTone = "warn";
    } else {
      pricingState = "full";
      pricingLabel = isJa ? `時価 ${pctText(pricedW)}` : `Priced ${pctText(pricedW)}`;
      pricingTone = "ok";
    }
  }

  const hasModelingNums =
    cov != null &&
    typeof cov.direct_modeled_weight === "number" &&
    Number.isFinite(cov.direct_modeled_weight);

  let modelingState: ModelingCoverageState = "unavailable";
  let modelingWeight: number | null = null;
  let modelingLabel = isJa ? "モデル 未算出" : "Model unavailable";
  let modelingTone: "ok" | "warn" | "muted" = "muted";

  if (hasModelingNums && cov) {
    const directW = cov.direct_modeled_weight;
    const proxyW = Number.isFinite(cov.proxy_modeled_weight) ? cov.proxy_modeled_weight : 0;
    const unmodW = Number.isFinite(cov.unmodeled_weight) ? cov.unmodeled_weight : Math.max(0, 1 - directW - proxyW);
    const modeledW = directW + proxyW;
    modelingWeight = modeledW;

    if (modeledW <= 1e-6) {
      modelingState = "genuine_zero";
      modelingLabel = isJa ? "モデル 0%（非モデル資産）" : "Modeled 0% (cash/unmodeled)";
      modelingTone = "muted";
    } else if (unmodW > 0.005 || modeledW < 0.995) {
      modelingState = "partial";
      modelingLabel =
        proxyW > 0.005
          ? isJa
            ? `モデル ${pctText(modeledW)}（代理 ${pctText(proxyW)}）`
            : `Modeled ${pctText(modeledW)} (${pctText(proxyW)} proxy)`
          : isJa
            ? `モデル ${pctText(modeledW)}`
            : `Modeled ${pctText(modeledW)}`;
      modelingTone = "warn";
    } else {
      modelingState = "full";
      modelingLabel =
        proxyW > 0.005
          ? isJa
            ? `モデル ${pctText(modeledW)}（代理 ${pctText(proxyW)}）`
            : `Modeled ${pctText(modeledW)} (${pctText(proxyW)} proxy)`
          : isJa
            ? `モデル ${pctText(modeledW)}`
            : `Modeled ${pctText(modeledW)}`;
      modelingTone = "ok";
    }
  }

  return {
    hasConflict,
    conflictLabel,
    pricingState,
    pricingWeight,
    pricingLabel,
    pricingTone,
    modelingState,
    modelingWeight,
    modelingLabel,
    modelingTone
  };
}
