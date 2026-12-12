import { useRef, useState } from "react";
import {
  buildWaterfallData,
  factorReasoningRows,
  formatPercent,
  hasCorrelationCrossCredit
} from "../charts";
import { formatFactorShock } from "../factors";
import { FullscreenButton } from "../FullscreenButton";
import { ChoiceGroup } from "../ChoiceGroup";
import { useLanguage } from "../i18n";
import { TableScroll } from "../TableScroll";
import { fullscreenChartHeight, useFullscreen, useViewportHeight } from "../useFullscreen";
import type { AttributionOption } from "./AttributionControl";
import { WaterfallChart } from "./WaterfallChart";
import type { AttributionMethod, FactorMetadataMap, ScenarioResult } from "../types";

/** Admin audit views (Phase 31i): the production surface shows ONE
 * methodology (explicit conditional Shapley); the alternative credit-splitting
 * rules live here for audit and comparison. Same total, different splits —
 * none of these may ever drive the headline (full-conditional especially:
 * it assigns P&L to factors the scenario never shocked). */
export function MethodologyDiagnostics({
  result,
  factorMeta
}: {
  result: ScenarioResult;
  factorMeta: FactorMetadataMap;
}) {
  const { lang, ja, t } = useLanguage();
  const [method, setMethod] = useState<AttributionMethod>("naive");
  const cardRef = useRef<HTMLDivElement>(null);
  const fullscreen = useFullscreen(cardRef, { surface: "diagnostics waterfall" });
  const viewportHeight = useViewportHeight(fullscreen.isFullscreen);

  const options: AttributionOption[] = [
    {
      method: "naive",
      label: t("Naive algebra"),
      title:
        lang === "ja"
          ? "直接的な線形寄与（露出 × ショック）。監査・デバッグ用。ファクター間の独立性を仮定。"
          : "Direct algebraic attribution. Useful for audit/debug; assumes factor independence.",
      disabled: false
    },
    {
      method: "conditional",
      label: t("Full conditional"),
      title:
        lang === "ja"
          ? "過去の同時分布に基づく相関クレジット診断。非因果であり未ショックファクターにも寄与が配分されます。"
          : "Correlation-credit diagnostic under the full historical joint distribution. Non-causal; can credit unshocked factors.",
      disabled: !result.portfolio_pnl.by_factor_conditional_shapley
    },
    {
      method: "conditional_grouped",
      label: t("Grouped (full conditional)"),
      title:
        lang === "ja"
          ? "完全条件付き分布に基づくグループ集計（相関クレジット込み）。本番ロールアップとの比較用。"
          : "Group totals under the FULL conditional distribution — includes correlation credit; kept for comparison with the production rollup.",
      disabled: !result.portfolio_pnl.by_factor_conditional_shapley_grouped
    }
  ];

  const waterfall = buildWaterfallData(result, method, factorMeta);
  const rows = factorReasoningRows(result, method, factorMeta);

  return (
    <div className="result-card diagnostics-card fullscreen-surface" ref={cardRef}>
      <div className="card-heading">
        <div>
          <p className="eyebrow">{t("Audit")}</p>
          <h3>{t("Methodology diagnostics")}</h3>
          <p className="muted card-subtitle">
            {t("Audit views — same total, different credit-splitting rules.")}
          </p>
        </div>
        <div className="card-heading-actions">
          <ChoiceGroup<AttributionMethod>
            ariaLabel="Diagnostic attribution method"
            className="segmented"
            value={method}
            onChange={setMethod}
            options={options.map((option) => ({
              key: option.method,
              label: option.label,
              disabled: option.disabled,
              title: option.title
            }))}
          />
          <FullscreenButton controller={fullscreen} surface="diagnostics waterfall" />
        </div>
      </div>
      {method === "conditional" || method === "conditional_grouped" ? (
        <p className="muted">
          {lang === "ja"
            ? "相関クレジット（非因果）。シナリオで明示的にショックを与えていないファクターにも、過去の共変動を通じて正または負のP&Lが配分される場合があります。明示ショックとして解釈しないでください。"
            : "Correlation credit, non-causal. Unshocked factors can receive positive or negative P&L through historical co-movement; do not read those bars as explicit scenario shocks."}
        </p>
      ) : (
        <p className="muted">
          {lang === "ja"
            ? "直接的な線形寄与（監査・デバッグ用）。ファクターの独立性を仮定するため、相関の高いファクター同士で大きな相殺バーが生じます。"
            : "Direct algebraic attribution. Useful for audit/debug; assumes factor independence — collinear factors show large offsetting bars."}
        </p>
      )}
      <WaterfallChart
        waterfall={waterfall}
        chartHeight={fullscreenChartHeight(fullscreen.isFullscreen, 360, viewportHeight)}
        isPhone={false}
      />
      <TableScroll>
        <table>
          <thead>
            <tr>
              <th>{t("Factor")}</th>
              <th className="num">{t("Shock")}</th>
              <th className="num">{t("P&L contrib")}</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const jaFactor = lang === "ja" ? ja?.factors[row.factor] : undefined;
              const label = jaFactor ? `${jaFactor.full} (${row.factor})` : row.factorLabel;
              return (
                <tr key={row.factor} className={row.isCorrelationCredit ? "diagnostic-row" : ""}>
                  <td>{label}</td>
                  <td className="num">
                    {formatFactorShock(row.factor, row.shockApplied, factorMeta, 2)}
                  </td>
                  <td className="num">{formatPercent(row.contribution)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </TableScroll>
      {hasCorrelationCrossCredit(method) ? (
        <p className="hint">
          {lang === "ja" ? (
            <>
              明示ショックがない行は本番テーブル上で「<em>相関クレジット（明示ショックなし）</em>」と表示されます。
            </>
          ) : (
            <>
              Rows without an explicit shock show{" "}
              <em>Correlation credit; no explicit shock</em> in the production table.
            </>
          )}
        </p>
      ) : null}
    </div>
  );
}
