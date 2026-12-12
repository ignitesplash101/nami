import { Suspense, lazy } from "react";
import { formatPercent, formatSignedCurrency } from "../charts";
import { CollapsibleCard } from "../CollapsibleCard";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import type { FactorMetadataMap, ScenarioResult } from "../types";

const MethodologyDiagnostics = lazy(() =>
  import("./MethodologyDiagnostics").then((m) => ({ default: m.MethodologyDiagnostics }))
);

export function ResultsAdvancedTab({
  result,
  factorMeta,
  hasNav,
  nav,
  currency,
  ccySymbol,
  peripheryTotal,
  canDecompose,
  isDecomposing,
  decomposeProgress,
  onDecompose,
  onCancelDecompose
}: {
  result: ScenarioResult;
  factorMeta: FactorMetadataMap;
  hasNav: boolean;
  nav: number | null;
  currency: string;
  ccySymbol: string;
  peripheryTotal: number;
  canDecompose: boolean;
  isDecomposing: boolean;
  decomposeProgress: { done: number; total: number } | null;
  onDecompose: () => void;
  onCancelDecompose?: () => void;
}) {
  const { lang, t } = useLanguage();
  return (
    <>
      <Suspense fallback={null}>
        <MethodologyDiagnostics result={result} factorMeta={factorMeta} />
      </Suspense>
      <CollapsibleCard
        eyebrow={lang === "ja" ? "実験的機能" : "Experimental"}
        title={t("Which themes matter most")}
        summary={
          result.narrative_shapley
            ? lang === "ja"
              ? `${result.narrative_shapley.contributions.length} テーマに分解済み`
              : `${result.narrative_shapley.contributions.length} themes decomposed`
            : lang === "ja"
              ? "管理者向け分解 — 類似イベント固定・約3〜15回パイプライン実行"
              : "admin decomposition — pinned analogs, ~3–15 pipeline runs"
        }
        defaultOpen={Boolean(result.narrative_shapley) || isDecomposing}
        fullscreenable
        surface="theme sensitivity"
        action={
          <div className="button-row">
            <button
              className="ghost-button"
              onClick={onDecompose}
              disabled={!canDecompose || isDecomposing}
            >
              {isDecomposing
                ? decomposeProgress
                  ? lang === "ja"
                    ? `テーマ検証中… ${decomposeProgress.done}/${decomposeProgress.total}`
                    : `Testing themes… ${decomposeProgress.done}/${decomposeProgress.total}`
                  : lang === "ja"
                    ? "テーマ検証中…"
                    : "Testing themes…"
                : t("Run theme sensitivity")}
            </button>
            {isDecomposing && onCancelDecompose ? (
              <button className="ghost-button" onClick={onCancelDecompose}>
                {t("Cancel")}
              </button>
            ) : null}
          </div>
        }
      >
        {result.narrative_shapley ? (
          <>
            <TableScroll>
              <table>
                <thead>
                  <tr>
                    <th>#</th>
                    <th>{t("Sub-narrative")}</th>
                    <th className="num">{t("Shapley P&L")}</th>
                    {hasNav ? <th className="num">{ccySymbol}</th> : null}
                    <th className="num">{t("Relative")}</th>
                  </tr>
                </thead>
                <tbody>
                  {result.narrative_shapley.contributions.map((contribution) => (
                    <tr key={contribution.narrative_index}>
                      <td>{contribution.narrative_index + 1}</td>
                      <td>{contribution.narrative_text}</td>
                      <td className="num">{formatPercent(contribution.shapley_value)}</td>
                      {hasNav ? (
                        <td className="num">
                          {formatSignedCurrency(
                            contribution.shapley_value * (nav ?? 0),
                            currency
                          )}
                        </td>
                      ) : null}
                      <td className="num">{formatPercent(contribution.relative_contribution)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </TableScroll>
            {result.narrative_shapley.headline_gap != null &&
            Math.abs(result.narrative_shapley.headline_gap) >= 0.001 ? (
              <p className="hint">
                {lang === "ja"
                  ? `固定類似イベント下での全体連合P&L（${formatPercent(result.narrative_shapley.total_pnl)}）と元のヘッドラインP&L（${formatPercent(result.portfolio_pnl.total_pnl)}）の差: ${result.narrative_shapley.headline_gap > 0 ? "+" : ""}${formatPercent(result.narrative_shapley.headline_gap)}（再検索なしLLM再評価の揺らぎ）。`
                  : `Pinned-analog grand coalition P&L (${formatPercent(result.narrative_shapley.total_pnl)}) differs from the headline P&L (${formatPercent(result.portfolio_pnl.total_pnl)}) by ${result.narrative_shapley.headline_gap > 0 ? "+" : ""}${formatPercent(result.narrative_shapley.headline_gap)} (analog-only re-scoring drift).`}
              </p>
            ) : null}
          </>
        ) : (
          <p className="muted">
            {lang === "ja" ? (
              <>
                約3〜15回のパイプライン実行（約30〜90秒）。元の類似イベント文脈を固定したまま（再検索なし）各テーマの限界ショックを測る<em>テーマ感応度</em>の参考指標であり、因果分解ではありません。現在の個別ショック合計:{" "}
                {formatPercent(peripheryTotal)}。
              </>
            ) : (
              <>
                ~3–15 pipeline runs (~30–90s). The marginal shock each theme adds
                <em> within the original analog context</em> (analogs pinned, no
                re-grounding) — a theme-sensitivity view, illustrative, not causal. Current
                periphery total: {formatPercent(peripheryTotal)}.
              </>
            )}
          </p>
        )}
      </CollapsibleCard>
    </>
  );
}
