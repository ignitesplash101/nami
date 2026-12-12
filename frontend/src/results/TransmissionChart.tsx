import { useId, useState } from "react";
import { ChevronDown } from "lucide-react";
import { formatPercent, formatSignedCurrency } from "../charts";
import { GLOSSARY } from "../copy/glossary";
import { InfoTip } from "../copy/InfoTip";
import { formatFactorShock } from "../factors";
import { useLanguage } from "../i18n";
import type { TransmissionModel, TransmissionRow } from "../impact";
import type { FactorMetadataMap } from "../types";

function signedPercent(value: number, digits = 2): string {
  return `${value > 0 ? "+" : ""}${formatPercent(value, digits)}`;
}

const SEVERITY_COPY: Record<TransmissionRow["severity"], string | null> = {
  beyond: "Beyond every matched event",
  within: null,
  none: null
};

export function TransmissionChart({
  model,
  showDollars,
  nav,
  currency,
  degraded,
  initialRows,
  factorMeta
}: {
  model: TransmissionModel;
  showDollars: boolean;
  nav: number | null;
  currency: string;
  degraded: boolean;
  initialRows: number;
  factorMeta?: FactorMetadataMap;
}) {
  const { lang, ja, t } = useLanguage();
  const [expanded, setExpanded] = useState<string | null>(null);
  const [showAll, setShowAll] = useState(false);
  const idBase = useId();
  const dollars = showDollars && nav != null;
  const fmtEffect = (value: number) =>
    dollars ? formatSignedCurrency(value * (nav ?? 0), currency) : signedPercent(value);
  const visibleRows = showAll ? model.rows : model.rows.slice(0, initialRows);
  const hiddenCount = model.rows.length - visibleRows.length;
  const moveGlossary = (lang === "ja" && ja?.glossary.scenarioMove) || GLOSSARY.scenarioMove;
  const effectGlossary = (lang === "ja" && ja?.glossary.pnlEffect) || GLOSSARY.pnlEffect;

  if (!model.rows.length) {
    return (
      <p className="muted tx-empty">
        {t("No driver moved this portfolio — the scenario applied no material shocks.")}
      </p>
    );
  }

  return (
    <div className="tx-chart" role="group" aria-label="How the scenario reaches this portfolio">
      <div className="tx-head" aria-hidden="true">
        <span className="tx-head-name">{t("Driver")}</span>
        <span className="tx-head-shock">{t("Scenario move")}</span>
        <span className="tx-head-impact">{t("Effect on your P&L")}</span>
      </div>
      <ol className="tx-rows">
        {visibleRows.map((row) => {
          const open = expanded === row.id;
          const detailId = `${idBase}-${row.id}`;
          const stemLeft = Math.min(row.strip.zeroPct, row.strip.shockPct);
          const stemWidth = Math.abs(row.strip.shockPct - row.strip.zeroPct);
          const fmtMove = (value: number) =>
            row.kind === "factor"
              ? formatFactorShock(row.key, value, factorMeta, 1)
              : signedPercent(value, 1);
          const analogSpan = row.analogs.length
            ? `; in ${row.analogs.length} matched events it moved ${row.analogs
                .map((analog) => fmtMove(analog.value))
                .join(", ")}`
            : "";
          const severityKey = SEVERITY_COPY[row.severity];
          const severity = severityKey ? t(severityKey) : null;
          const localizedLabel =
            lang === "ja" && row.kind === "factor" && ja?.factors[row.key]
              ? `${ja.factors[row.key].short} (${row.key})`
              : row.label;
          const localizedGroup =
            lang === "ja" ? ja?.groups[row.groupLabel] ?? row.groupLabel : row.groupLabel;
          return (
            <li key={row.id} className={`tx-row ${row.kind}${open ? " is-open" : ""}`}>
              <button
                type="button"
                className="tx-row-button"
                aria-expanded={open}
                aria-controls={detailId}
                aria-label={`${localizedLabel}: scenario move ${fmtMove(row.shock)}${analogSpan}; effect on P&L ${fmtEffect(row.contribution)}. ${open ? "Hide" : "Show"} reasoning.`}
                onClick={() => setExpanded(open ? null : row.id)}
              >
                <span className="tx-name">
                  <span className="tx-label">{localizedLabel}</span>
                  <span className="tx-group">
                    {localizedGroup}
                    {severity ? <span className="tx-severity">{severity}</span> : null}
                  </span>
                </span>
                <span className="tx-shock">
                  <span className="tx-strip">
                    <span className="tx-strip-axis" />
                    {row.range ? (
                      <span
                        className="tx-strip-range"
                        style={{
                          left: `${row.range.lowPct}%`,
                          width: `${Math.max(row.range.highPct - row.range.lowPct, 0.5)}%`
                        }}
                      />
                    ) : null}
                    <span className="tx-strip-zero" style={{ left: `${row.strip.zeroPct}%` }} />
                    <span
                      className="tx-strip-stem"
                      style={{ left: `${stemLeft}%`, width: `${stemWidth}%` }}
                    />
                    {row.analogs.map((analog) => {
                      const evName =
                        lang === "ja" ? ja?.events[analog.eventId] ?? analog.name : analog.name;
                      return (
                        <span
                          key={analog.eventId}
                          className="tx-strip-analog"
                          style={{ left: `${analog.pct}%` }}
                          title={`${evName}: ${fmtMove(analog.value)}`}
                        />
                      );
                    })}
                    <span className="tx-strip-shock" style={{ left: `${row.strip.shockPct}%` }} />
                  </span>
                  <span className="tx-value tx-shock-value">{fmtMove(row.shock)}</span>
                </span>
                <span className="tx-impact">
                  <span className="tx-bar-track">
                    <span className="tx-bar-zero" style={{ left: `${model.impactZeroPct}%` }} />
                    <span
                      className={`tx-bar ${row.contribution < 0 ? "down" : "up"}`}
                      style={{
                        left: `${row.impact.leftPct}%`,
                        width: `${Math.max(row.impact.widthPct, 0.4)}%`
                      }}
                    />
                  </span>
                  <span className="tx-value tx-impact-value">{fmtEffect(row.contribution)}</span>
                </span>
                <ChevronDown className="tx-chevron" size={16} aria-hidden="true" />
              </button>
              <div id={detailId} className="tx-detail" hidden={!open}>
                {row.reasoning ? <p>{row.reasoning}</p> : null}
                {row.analogs.length ? (
                  <ul className="tx-analog-list" aria-label={`${row.label} in matched events`}>
                    {row.analogs.map((analog) => (
                      <li key={analog.eventId}>
                        <span>
                          {lang === "ja" ? ja?.events[analog.eventId] ?? analog.name : analog.name}
                        </span>
                        <strong>{fmtMove(analog.value)}</strong>
                      </li>
                    ))}
                  </ul>
                ) : row.kind === "single-name" ? (
                  <p className="muted">
                    {lang === "ja"
                      ? "市場ドライバーに上乗せされる個別銘柄固有の変動です（過去イベントによる帯域はありません）。"
                      : "A company-specific move on top of the market drivers; no historical event measures it."}
                  </p>
                ) : (
                  <p className="muted">
                    {lang === "ja"
                      ? "このドライバーをカバーする類似イベントがありません。"
                      : "No matched event covers this driver."}
                  </p>
                )}
                {row.range ? (
                  <p className="muted">
                    {lang === "ja"
                      ? `典型的な類似イベント範囲 (p10–p90): ${fmtMove(row.range.low)} 〜 ${fmtMove(row.range.high)}${
                          row.range.min !== undefined && row.range.max !== undefined
                            ? `（全観測幅 ${fmtMove(row.range.min)} 〜 ${fmtMove(row.range.max)}）`
                            : ""
                        }`
                      : `Typical matched-event range (p10–p90): ${fmtMove(row.range.low)} to ${fmtMove(row.range.high)}${
                          row.range.min !== undefined && row.range.max !== undefined
                            ? ` (hard bounds ${fmtMove(row.range.min)} to ${fmtMove(row.range.max)})`
                            : ""
                        }.`}
                  </p>
                ) : null}
              </div>
            </li>
          );
        })}
      </ol>
      {hiddenCount > 0 || showAll ? (
        <button
          type="button"
          className="ghost-button tx-more"
          aria-expanded={showAll}
          onClick={() => setShowAll((value) => !value)}
        >
          {showAll
            ? t("Show the largest drivers only")
            : t("Show all {n} drivers", { n: model.rows.length })}
        </button>
      ) : null}
      <dl className="tx-totals">
        <div>
          <dt>{t("Market drivers")}</dt>
          <dd>{fmtEffect(model.factorTotal)}</dd>
        </div>
        <div>
          <dt>{t("Company-specific")}</dt>
          <dd>{fmtEffect(model.singleNameTotal)}</dd>
        </div>
        {model.residual !== 0 ? (
          <div>
            <dt>{t("Unreconciled")}</dt>
            <dd>{fmtEffect(model.residual)}</dd>
          </div>
        ) : null}
        <div className="tx-total">
          <dt>{t("Modeled total")}</dt>
          <dd>{fmtEffect(model.total)}</dd>
        </div>
      </dl>
      <div className="tx-legend">
        <span className="tx-key">
          <span className="tx-key-shock" aria-hidden="true" /> {t("Scenario move")}
          <InfoTip label={t("About the scenario move")}>
            {moveGlossary.plain} {moveGlossary.detail}
          </InfoTip>
        </span>
        {model.analogCount ? (
          <span className="tx-key">
            <span className="tx-key-analog" aria-hidden="true" /> {t("One matched historical event")}
          </span>
        ) : null}
        <span className="tx-key">
          <span className="tx-key-range" aria-hidden="true" /> {t("Typical range (p10–p90)")}
        </span>
        <span className="tx-key-note">
          <span>{t("Each move is scaled to its own history; effects share one scale.")}</span>
          <InfoTip label={t("About the effect on your P&L")}>
            {effectGlossary.plain} {degraded ? effectGlossary.naiveDetail : effectGlossary.detail}
          </InfoTip>
        </span>
      </div>
    </div>
  );
}
