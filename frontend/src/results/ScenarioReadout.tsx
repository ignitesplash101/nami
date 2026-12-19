import { memo, useMemo } from "react";
import {
  buildReadout,
  formatCurrency,
  formatPercent,
  signedPercent,
  formatSignedCurrency
} from "../charts";
import { GLOSSARY } from "../copy/glossary";
import { InfoTip } from "../copy/InfoTip";
import { useLanguage } from "../i18n";
import type { AttributionMethod, FactorMetadataMap, ScenarioResult } from "../types";

export const ScenarioReadout = memo(function ScenarioReadout({
  result,
  attributionMethod,
  factorMeta,
  showDollars,
  nav,
  currency
}: {
  result: ScenarioResult;
  attributionMethod: AttributionMethod;
  factorMeta: FactorMetadataMap;
  showDollars: boolean;
  nav: number | null;
  currency: string;
}) {
  const { lang, ja, t } = useLanguage();
  const readout = useMemo(
    () => buildReadout(result, attributionMethod, factorMeta),
    [result, attributionMethod, factorMeta]
  );
  const dollars = showDollars && nav != null;
  const pnlText = dollars
    ? formatSignedCurrency((nav ?? 0) * readout.totalPnl, currency)
    : signedPercent(readout.totalPnl);
  const pnlAltText = dollars
    ? `${signedPercent(readout.totalPnl)} ${t("of the portfolio")}`
    : nav != null
      ? t("{value} on {nav}", {
          value: formatSignedCurrency(nav * readout.totalPnl, currency),
          nav: formatCurrency(nav, currency)
        })
      : null;
  const fmtEffect = (value: number) =>
    dollars ? formatSignedCurrency((nav ?? 0) * value, currency) : signedPercent(value);
  const toneClass =
    readout.direction === "gain" ? "up" : readout.direction === "loss" ? "down" : "flat";
  const singleNameGlossary = (lang === "ja" && ja?.glossary.singleNameNoise) || GLOSSARY.singleNameNoise;
  const eventsGlossary = (lang === "ja" && ja?.glossary.historicalEvents) || GLOSSARY.historicalEvents;

  const localizedPortfolio =
    lang === "ja"
      ? ja?.portfolios[result.portfolio_key]?.name ?? result.portfolio_name
      : result.portfolio_name;
  const topFactorKeyMatch = readout.topFactor.match(/\(([A-Z0-9._-]+)\)$/);
  const topFactorKey = topFactorKeyMatch?.[1] ?? readout.topFactor;
  const localizedTopFactor =
    lang === "ja" && ja?.factors[topFactorKey]
      ? `${ja.factors[topFactorKey].full} (${topFactorKey})`
      : readout.topFactor;

  const headline =
    lang === "ja"
      ? `${localizedPortfolio} は ${signedPercent(readout.totalPnl)} の試算（主因: ${localizedTopFactor} ${signedPercent(readout.topContribution)}）。`
      : readout.headline;

  return (
    <section
      className={`scenario-readout ${toneClass}`}
      aria-label={lang === "ja" ? "影響サマリー" : "Impact summary"}
    >
      <p className="readout-eyebrow">
        {t("Impact summary")}
        {result.narrative_mode === "deterministic_preset" ? (
          <span className="meta-pill" data-testid="result-execution-mode-pill" style={{ marginLeft: 8 }}>
            {lang === "ja" ? "$0 · 固定ショック試算（AI不使用）" : "$0 · Fixed-shock replay (no AI)"}
          </span>
        ) : null}
      </p>
      <p className="readout-headline">{headline}</p>
      <div className="readout-body">
        <div className="readout-hero">
          <span className="readout-metric-label">{t("Portfolio P&L")}</span>
          <span className={`readout-hero-value ${toneClass}`}>{pnlText}</span>
          {pnlAltText ? <span className="readout-hero-alt">{pnlAltText}</span> : null}
          {readout.idioBand != null ? (
            <span className="readout-idio-band">
              ±{" "}
              {dollars
                ? formatCurrency((nav ?? 0) * readout.idioBand, currency)
                : formatPercent(readout.idioBand)}{" "}
              {t("single-name noise")}
              <InfoTip label={lang === "ja" ? "個別銘柄ノイズについて" : "About single-name noise"}>
                {singleNameGlossary.plain} {singleNameGlossary.detail}
              </InfoTip>
            </span>
          ) : null}
        </div>
        <div className="readout-metrics">
          <div>
            <span className="readout-metric-label">{t("Top driver")}</span>
            <span className="readout-metric-value">{localizedTopFactor}</span>
            <span className="readout-metric-sub">
              {fmtEffect(readout.topContribution)} {t("of the P&L")}
            </span>
          </div>
          {readout.activeReturn != null && readout.benchmarkTicker ? (
            <div>
              <span className="readout-metric-label">
                {t("Active vs {ticker}", { ticker: readout.benchmarkTicker })}
                {Math.abs(readout.peripheryTotal) >= 0.005 ? (
                  <InfoTip
                    label={
                      lang === "ja"
                        ? `対 ${readout.benchmarkTicker} 超過リターンについて`
                        : `About active return vs ${readout.benchmarkTicker}`
                    }
                  >
                    {lang === "ja"
                      ? `個別銘柄ショック（${signedPercent(readout.peripheryTotal)}）はポートフォリオのみに適用され、${readout.benchmarkTicker} には適用されません。ファクターのみの対 ${readout.benchmarkTicker} アクティブ: ${signedPercent(readout.activeReturn - readout.peripheryTotal)}。`
                      : `Single-name periphery shocks (${signedPercent(readout.peripheryTotal)}) apply to this portfolio only, not to ${readout.benchmarkTicker}. Factor-only active vs ${readout.benchmarkTicker}: ${signedPercent(readout.activeReturn - readout.peripheryTotal)}.`}
                  </InfoTip>
                ) : null}
              </span>
              <span className="readout-metric-value">{fmtEffect(readout.activeReturn)}</span>
              <span className="readout-metric-sub">
                {dollars
                  ? Math.abs(readout.peripheryTotal) >= 0.005
                    ? lang === "ja"
                      ? `${signedPercent(readout.activeReturn)}（ファクターのみ ${signedPercent(readout.activeReturn - readout.peripheryTotal)}）`
                      : `${signedPercent(readout.activeReturn)} (factor-only ${signedPercent(readout.activeReturn - readout.peripheryTotal)})`
                    : signedPercent(readout.activeReturn)
                  : Math.abs(readout.peripheryTotal) >= 0.005
                    ? lang === "ja"
                      ? `ファクターのみ ${signedPercent(readout.activeReturn - readout.peripheryTotal)}`
                      : `factor-only ${signedPercent(readout.activeReturn - readout.peripheryTotal)}`
                    : t("relative to the benchmark")}
              </span>
            </div>
          ) : null}
          <div>
            <span className="readout-metric-label">{t("Evidence")}</span>
            <span className="readout-metric-value">
              {t("{analogs} historical events · {citations} sources", {
                analogs: readout.analogCount,
                citations: readout.citationCount
              })}
              <InfoTip label={lang === "ja" ? "根拠について" : "About the evidence"}>
                {eventsGlossary.plain}
              </InfoTip>
            </span>
          </div>
        </div>
      </div>
    </section>
  );
});
