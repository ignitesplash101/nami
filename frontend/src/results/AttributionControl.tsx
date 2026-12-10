import { formatPercent } from "../charts";
import { formatEvidence } from "../format";
import { factorDisplayName } from "../factors";
import { useLanguage } from "../i18n";
import type { JaBundle } from "../i18n";
import type {
  AttributionMethod,
  FactorMetadataMap,
  RiskDiagnostic as RiskDiagnosticRecord
} from "../types";

export interface AttributionOption {
  method: AttributionMethod;
  label: string;
  title: string;
  disabled: boolean;
}

function localizedFactorName(
  factor: string,
  factorMeta: FactorMetadataMap,
  lang: "en" | "ja",
  ja: JaBundle | null
): string {
  if (lang === "ja" && ja?.factors[factor]) {
    return `${ja.factors[factor].full} (${factor})`;
  }
  return factorDisplayName(factorMeta, factor);
}

function signedPct1(value: unknown): string {
  const num = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(num)) return "—";
  return `${num > 0 ? "+" : ""}${formatPercent(num, 1)}`;
}

/** Render a RiskDiagnostic message in idiomatic Japanese using its structured
 * `kind`, `factors`, and `evidence` fields (falls back to the backend message
 * if any unrecognized kind or missing field is encountered). */
export function formatDiagnosticMessageJa(
  diagnostic: RiskDiagnosticRecord,
  factorMeta: FactorMetadataMap,
  ja: JaBundle | null
): string {
  const ev = diagnostic.evidence;
  const fName = (key: string) => localizedFactorName(key, factorMeta, "ja", ja);
  const fList = diagnostic.factors.map(fName).join("、");

  switch (diagnostic.kind) {
    case "envelope_direction_conflict": {
      const target = diagnostic.factors[0] ? fName(diagnostic.factors[0]) : "対象ファクター";
      return `${target} のショック方向が選定された類似イベントの平均方向と逆になっています。ナラティブがこの乖離を説明しているか確認してください。`;
    }
    case "band_coverage": {
      const material = typeof ev.material === "number" ? Math.round(ev.material) : diagnostic.factors.length;
      const unbanded = typeof ev.unbanded === "number" ? Math.round(ev.unbanded) : diagnostic.factors.length;
      return `主要なファクターショック ${material} 件中 ${unbanded} 件が、強制的な根拠バンド（類似観測件数 3 件以上）の外にあります（${fList}）。これらの変動幅は過去類似イベントによる制約ではなくLLMの判断に基づいています。`;
    }
    case "correlation_conflict": {
      const left = diagnostic.factors[0] ? fName(diagnostic.factors[0]) : "";
      const right = diagnostic.factors[1] ? fName(diagnostic.factors[1]) : "";
      const corr = typeof ev.correlation === "number" ? ev.correlation : 0;
      if (corr < 0) {
        return `${left} と ${right}：過去に負の相関が強いファクター同士に同符号の明示ショックが設定されています。シナリオのナラティブがこの動きを裏付けているか確認してください。`;
      }
      return `${left} と ${right}：過去に正の相関が高いファクター同士に逆符号の明示ショックが設定されています。シナリオのナラティブがこのローテーションを裏付けているか確認してください。`;
    }
    case "conditional_cross_credit": {
      const target = diagnostic.factors[0] ? fName(diagnostic.factors[0]) : "対象ファクター";
      return `${target} はシナリオで明示的なショックが設定されていないにもかかわらず、完全条件付き分布による相関クレジットを受け取っています。因果的なドライバーと解釈しないでください。`;
    }
    case "scenario_vs_replay": {
      const total = signedPct1(ev.scenario_total_pnl);
      const lo = signedPct1(ev.replay_min_pnl);
      const hi = signedPct1(ev.replay_max_pnl);
      if (ev.direction === "milder") {
        return `シナリオ合計P&L（${total}）は、選定された全類似イベントをこのポートフォリオで再現した範囲（${lo} 〜 ${hi}）より緩やかです。提案ショックが根拠データより控えめなため、類似イベント選定やショック幅の妥当性を確認してください。`;
      }
      return `シナリオ合計P&L（${total}）は、選定された全類似イベントをこのポートフォリオで再現した範囲（${lo} 〜 ${hi}）より厳しい水準です。類似実績を超える深刻度がナラティブで裏付けられているか確認してください。`;
    }
    case "low_regression_r2": {
      const ticker = String(ev.ticker ?? "");
      const r2 = typeof ev.r2 === "number" ? ev.r2.toFixed(2) : "—";
      const nObs = typeof ev.n_obs === "number" ? Math.round(ev.n_obs) : "—";
      return `${ticker} の週次リターン分散に対するファクターモデルの説明力が低い状態です（R² = ${r2}、観測週数 n = ${nObs}）。ファクター由来のP&Lはこの銘柄のシナリオ・リスクを過小評価している可能性があります。`;
    }
    case "low_regression_dof": {
      const ticker = String(ev.ticker ?? "");
      const obsPerParam = typeof ev.obs_per_param === "number" ? ev.obs_per_param.toFixed(1) : "—";
      const nObs = typeof ev.n_obs === "number" ? Math.round(ev.n_obs) : "—";
      const pEff = typeof ev.p_eff === "number" ? ev.p_eff.toFixed(1) : "—";
      return `${ticker} は有効パラメータあたりの観測数が ${obsPerParam} 件と不足しています（n = ${nObs}、有効パラメータ数 p_eff = ${pEff}）。ベータ推定の不確実性が高いため、ファクター由来のP&Lおよび寄与度は参考値として扱ってください。`;
    }
    case "position_loss_exceeds_100pct": {
      const ticker = String(ev.ticker ?? "");
      const ret = signedPct1(ev.modeled_return);
      return `${ticker} のモデル化リターンが ${ret} となっています。線形ファクターモデルは −100% で下限クランプを行わないため、ポジション全損相当として扱ってください。`;
    }
    case "periphery_magnitude": {
      const ticker = String(ev.ticker ?? "");
      const shock = signedPct1(ev.shock);
      return `${ticker} に対する個別（ペリフェリー）ショックは ${shock} と大幅な単独エピソード変動です。この規模の個別ストレスがナラティブで裏付けられているか確認してください。`;
    }
    case "periphery_dominance": {
      const ticker = String(ev.ticker ?? "");
      return `${ticker} のモデル化P&Lはファクターモデルではなく個別銘柄（ペリフェリー）ショックが主因となっています。ファクター寄与度ビューではこの銘柄の結果を説明できません。`;
    }
    default:
      return diagnostic.message;
  }
}

function formatEvidenceEntry(
  key: string,
  value: number | string,
  lang: "en" | "ja",
  ja: JaBundle | null
): string {
  const label = lang === "ja" ? ja?.evidenceKeys[key] ?? key : key;
  if (typeof value === "number") {
    return `${label}: ${formatEvidence(value)}`;
  }
  if (lang === "ja" && key === "direction") {
    const dirJa = value === "milder" ? "緩やか" : value === "harsher" ? "厳しい" : value;
    return `${label}: ${dirJa}`;
  }
  return `${label}: ${value}`;
}

export function RiskDiagnostics({
  diagnostics,
  factorMeta
}: {
  diagnostics: RiskDiagnosticRecord[];
  factorMeta: FactorMetadataMap;
}) {
  const { lang, ja, t } = useLanguage();
  if (!diagnostics.length) return null;
  // Warnings open by default; informational notes (typically correlation-credit
  // audits of a method the main chart does not show) wait behind one summary
  // line instead of pushing the chart below the fold.
  const warnings = diagnostics.filter((diagnostic) => diagnostic.severity === "warning").length;
  const notes = diagnostics.length - warnings;
  const summary =
    lang === "ja"
      ? [warnings ? `警告 ${warnings}件` : null, notes ? `注記 ${notes}件` : null]
          .filter(Boolean)
          .join("・")
      : [
          warnings ? `${warnings} warning${warnings === 1 ? "" : "s"}` : null,
          notes ? `${notes} informational note${notes === 1 ? "" : "s"}` : null
        ]
          .filter(Boolean)
          .join(" and ");
  const factorSep = lang === "ja" ? "、" : ", ";

  return (
    <details
      className={`risk-diagnostics${warnings ? " has-warning" : ""}`}
      role="note"
      aria-label="Risk diagnostics"
      open={warnings > 0}
    >
      <summary>
        <span className="risk-diagnostics-title">{t("Model diagnostics")}</span>
        <span className="risk-diagnostics-count">{summary}</span>
      </summary>
      <ul>
        {diagnostics.map((diagnostic, index) => (
          <li key={`${diagnostic.kind}-${index}`} className={diagnostic.severity}>
            <strong>
              {diagnostic.factors.length
                ? diagnostic.factors
                    .map((factor) => localizedFactorName(factor, factorMeta, lang, ja))
                    .join(factorSep)
                : t("Scenario")}
            </strong>
            <span>
              {lang === "ja"
                ? formatDiagnosticMessageJa(diagnostic, factorMeta, ja)
                : diagnostic.message}
            </span>
            {Object.keys(diagnostic.evidence).length ? (
              <code>
                {Object.entries(diagnostic.evidence)
                  .map(([key, value]) => formatEvidenceEntry(key, value, lang, ja))
                  .join(" | ")}
              </code>
            ) : null}
          </li>
        ))}
      </ul>
    </details>
  );
}
