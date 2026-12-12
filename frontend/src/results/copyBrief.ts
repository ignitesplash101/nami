import {
  factorReasoningRows,
  formatCurrency,
  formatPercent,
  formatSignedCurrency,
  selectMainAttribution
} from "../charts";
import { formatFactorShock } from "../factors";
import type { JaBundle } from "../i18n";
import type { FactorMetadataMap, ScenarioRunResponse, SupportedLanguage } from "../types";

function signedPct(value: number): string {
  return `${value > 0 ? "+" : ""}${formatPercent(value)}`;
}

/** Build a copyable Markdown executive risk brief from the committed canonical
 * result. Always includes the educational/research disclaimer and full
 * reproducibility stamp. Dynamically imported on click so it adds 0 B to the
 * initial JavaScript bundle. */
export function buildExecutiveBrief({
  envelope,
  factorMeta,
  nav,
  currency: currencyOverride,
  fxNote,
  lang = "en",
  ja = null
}: {
  envelope: ScenarioRunResponse;
  factorMeta: FactorMetadataMap;
  nav: number | null;
  currency?: string;
  fxNote?: string | null;
  lang?: SupportedLanguage;
  ja?: JaBundle | null;
}): string {
  const { result, reproducibility } = envelope;
  const currency = currencyOverride ?? result.reporting_currency ?? "USD";
  const main = selectMainAttribution(result);
  const factors = factorReasoningRows(result, main.method, factorMeta)
    .filter((row) => !row.isCorrelationCredit)
    .sort((a, b) => Math.abs(b.contribution) - Math.abs(a.contribution))
    .slice(0, 5);
  const worstHoldings = Object.entries(result.portfolio_pnl.by_ticker_total)
    .sort((a, b) => a[1] - b[1])
    .slice(0, 5);

  const totalPnl = result.portfolio_pnl.total_pnl;
  const peripheryTotal = Object.values(result.portfolio_pnl.by_ticker_periphery ?? {}).reduce(
    (sum, value) => sum + value,
    0
  );
  const dollarPnl = nav != null ? formatSignedCurrency(totalPnl * nav, currency) : null;
  const stressedNav = nav != null ? formatCurrency(nav * (1 + totalPnl), currency) : null;

  const isJa = lang === "ja";
  const lines: string[] = [];

  if (isJa) {
    lines.push(`# nami シナリオ分析ブリーフ — ${result.portfolio_name}`);
    lines.push("");
    lines.push(
      "> ⚠️ 教育・研究用ツールによる仮想ストレス試算であり、予測・投資助言・規制ストレステストではありません。"
    );
    lines.push("");
    lines.push(`- **シナリオ**: ${result.scenario_text}`);
    lines.push(`- **実効基準日**: ${result.market_date}`);
    lines.push(
      `- **モデル化ポートフォリオP&L**: **${signedPct(totalPnl)}**${
        dollarPnl && stressedNav
          ? `（${dollarPnl} / ストレス後NAV ${stressedNav}${fxNote ? ` · ${fxNote}` : ""}）`
          : ""
      }`
    );
    if (result.active_return != null && result.benchmark_ticker) {
      const factorOnlyNote =
        Math.abs(peripheryTotal) >= 0.005
          ? `（ファクターのみ ${signedPct(result.active_return - peripheryTotal)} · ベンチマーク未適用の個別銘柄ショック ${signedPct(peripheryTotal)} を含む）`
          : "";
      lines.push(
        `- **ベンチマーク対比アクティブ (${result.benchmark_ticker})**: ${signedPct(result.active_return)}${factorOnlyNote}`
      );
    }
    if (result.pnl_uncertainty) {
      lines.push(
        `- **±1σ 固有リスク分散フロア**: ±${formatPercent(result.pnl_uncertainty.band_1sigma)}（信頼区間ではなく分散の下限）`
      );
    }
    if (result.analog_replay) {
      lines.push(
        `- **過去類似イベント・リプレイ範囲**: ${signedPct(result.analog_replay.min_pnl)} 〜 ${signedPct(result.analog_replay.max_pnl)}（中央値 ${signedPct(result.analog_replay.median_pnl)}）`
      );
    }
    lines.push("");
    lines.push("## 主要ドライバー（上位5項目）");
    lines.push("| ファクター | ショック幅 | P&L寄与 |");
    lines.push("|---|---:|---:|");
    for (const row of factors) {
      const fLabel = ja?.factors[row.factor]
        ? `${ja.factors[row.factor].full} (${row.factor})`
        : row.factorLabel;
      lines.push(
        `| ${fLabel} | ${formatFactorShock(row.factor, row.shockApplied, factorMeta, 2)} | ${signedPct(row.contribution)} |`
      );
    }
    lines.push("");
    lines.push("## 影響の大きい保有銘柄（上位5銘柄）");
    lines.push("| 銘柄 | ウェイト | P&L寄与 |");
    lines.push("|---|---:|---:|");
    for (const [ticker, pnl] of worstHoldings) {
      lines.push(
        `| ${ticker} | ${formatPercent(result.portfolio_holdings[ticker] ?? 0, 1)} | ${signedPct(pnl)} |`
      );
    }
    if (result.narrative) {
      lines.push("");
      lines.push("## 根拠付きナラティブ");
      lines.push(result.narrative);
    }
    if (reproducibility) {
      lines.push("");
      lines.push(
        `_再現性情報: model=${reproducibility.model_id} · prompt=${reproducibility.prompt_version} · as-of=${reproducibility.effective_as_of_date} · events=${reproducibility.events_version}_`
      );
    }
  } else {
    lines.push(`# nami Scenario Brief — ${result.portfolio_name}`);
    lines.push("");
    lines.push(
      "> Educational/research tool only — hypothetical modeled stress outcome, not investment advice, a forecast, or regulatory stress testing."
    );
    lines.push("");
    lines.push(`- **Scenario**: ${result.scenario_text}`);
    lines.push(`- **Effective as-of date**: ${result.market_date}`);
    lines.push(
      `- **Modeled Portfolio P&L**: **${signedPct(totalPnl)}**${
        dollarPnl && stressedNav
          ? ` (${dollarPnl} → ${stressedNav} stressed NAV${fxNote ? ` · ${fxNote}` : ""})`
          : ""
      }`
    );
    if (result.active_return != null && result.benchmark_ticker) {
      const factorOnlyNote =
        Math.abs(peripheryTotal) >= 0.005
          ? ` (factor-only ${signedPct(result.active_return - peripheryTotal)}; includes ${signedPct(peripheryTotal)} portfolio-only single-name shocks not applied to ${result.benchmark_ticker})`
          : "";
      lines.push(
        `- **Active return vs ${result.benchmark_ticker}**: ${signedPct(result.active_return)}${factorOnlyNote}`
      );
    }
    if (result.pnl_uncertainty) {
      lines.push(
        `- **±1σ Idio dispersion floor**: ±${formatPercent(result.pnl_uncertainty.band_1sigma)} (dispersion floor, not a confidence interval)`
      );
    }
    if (result.analog_replay) {
      lines.push(
        `- **Analog replay range**: ${signedPct(result.analog_replay.min_pnl)} to ${signedPct(result.analog_replay.max_pnl)} (median ${signedPct(result.analog_replay.median_pnl)})`
      );
    }
    lines.push("");
    lines.push("## Top Drivers");
    lines.push("| Factor | Shock | P&L Contrib |");
    lines.push("|---|---:|---:|");
    for (const row of factors) {
      const fLabel = ja?.factors[row.factor]
        ? `${ja.factors[row.factor].full} (${row.factor})`
        : row.factorLabel;
      lines.push(
        `| ${fLabel} | ${formatFactorShock(row.factor, row.shockApplied, factorMeta, 2)} | ${signedPct(row.contribution)} |`
      );
    }
    lines.push("");
    lines.push("## Largest Holding Impacts");
    lines.push("| Ticker | Weight | P&L Contrib |");
    lines.push("|---|---:|---:|");
    for (const [ticker, pnl] of worstHoldings) {
      lines.push(
        `| ${ticker} | ${formatPercent(result.portfolio_holdings[ticker] ?? 0, 1)} | ${signedPct(pnl)} |`
      );
    }
    if (result.narrative) {
      lines.push("");
      lines.push("## Grounded Narrative");
      lines.push(result.narrative);
    }
    if (reproducibility) {
      lines.push("");
      lines.push(
        `_Reproducibility: model=${reproducibility.model_id} · prompt=${reproducibility.prompt_version} · as-of=${reproducibility.effective_as_of_date} · events=${reproducibility.events_version}_`
      );
    }
  }

  return lines.join("\n");
}
