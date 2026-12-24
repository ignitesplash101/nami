import { memo, useMemo, useRef } from "react";
import type { ReactNode } from "react";
import {
  buildAnalogReplayRows,
  buildEvidenceGauge,
  formatCurrency,
  formatPercent,
  formatSignedCurrency
} from "./charts";
import { FullscreenButton } from "./FullscreenButton";
import { useLanguage } from "./i18n";
import type { AnalogEvent, ScenarioResult } from "./types";
import { useFullscreen } from "./useFullscreen";

/** One "Evidence & bounds" surface: every uncertainty layer on a shared axis,
 * one merged honesty caption (each English phrase verbatim, faithfully localized
 * in Japanese), per-analog rows behind a disclosure. */
export const EvidenceBlock = memo(function EvidenceBlock({
  result,
  analogEvents,
  showDollars,
  nav,
  currency
}: {
  result: ScenarioResult;
  analogEvents: Record<string, AnalogEvent>;
  showDollars: boolean;
  nav: number | null;
  currency: string;
}) {
  const { lang, ja, t } = useLanguage();
  const ref = useRef<HTMLElement>(null);
  const fs = useFullscreen(ref, { surface: "evidence and bounds" });
  const gauge = useMemo(() => buildEvidenceGauge(result), [result]);
  const replayRows = useMemo(
    () => buildAnalogReplayRows(result, analogEvents),
    [result, analogEvents]
  );
  if (!gauge) return null;
  const fmt = (value: number) =>
    showDollars && nav != null
      ? formatSignedCurrency(nav * value, currency)
      : formatPercent(value);
  const fmtAbs = (value: number) =>
    showDollars && nav != null
      ? formatCurrency(nav * Math.abs(value), currency)
      : formatPercent(Math.abs(value));
  const tone = (value: number) => (value < 0 ? "down" : value > 0 ? "up" : "");
  const fmtTick = (value: number) =>
    showDollars && nav != null
      ? compactCurrency(nav * value, currency)
      : `${value > 0 ? "+" : ""}${Number((value * 100).toFixed(1))}%`;
  const ladder = result.severity_ladder;
  // Results saved before the ladder scaled the whole scenario carry no multipliers.
  const ladderScales =
    ladder?.mild_scale != null && ladder.severe_scale != null
      ? { mild: ladder.mild_scale.toFixed(2), severe: ladder.severe_scale.toFixed(2) }
      : null;
  const band = result.pnl_uncertainty;
  const rangeSep = lang === "ja" ? " 〜 " : " to ";
  const medianWord = lang === "ja" ? "中央値" : "median";

  return (
    <section
      className="evidence-block fullscreen-surface"
      ref={ref}
      aria-label={lang === "ja" ? "根拠とレンジ比較" : "Evidence and bounds"}
    >
      <div className="evidence-head">
        <p className="readout-eyebrow">{t("Evidence & bounds")}</p>
        <FullscreenButton controller={fs} surface="evidence and bounds" />
      </div>

      <ul className="evidence-rows">
        <li>
          <span className="evidence-row-label">
            <span className="evidence-swatch base" aria-hidden="true" /> {t("Scenario (base)")}
          </span>
          <EvidenceTrack zeroPct={gauge.zero.pct} basePct={gauge.base.pct}>
            <span className="evidence-point" style={{ left: `${gauge.base.pct}%` }} />
          </EvidenceTrack>
          <span className={`evidence-row-value ${tone(gauge.base.value)}`}>
            {fmt(gauge.base.value)}
          </span>
        </li>
        {band && gauge.idio ? (
          <li>
            <span className="evidence-row-label">
              <span className="evidence-swatch idio" aria-hidden="true" /> {t("±1σ idio dispersion")}
            </span>
            <EvidenceTrack zeroPct={gauge.zero.pct} basePct={gauge.base.pct}>
              <span
                className="evidence-whisker"
                style={{
                  left: `${gauge.idio.lowPct}%`,
                  width: `${Math.max(gauge.idio.highPct - gauge.idio.lowPct, 0.5)}%`
                }}
              />
            </EvidenceTrack>
            <span className="evidence-row-value">± {fmtAbs(band.band_1sigma)}</span>
          </li>
        ) : null}
        {ladder && gauge.ladder ? (
          <li className="is-range">
            <span className="evidence-row-label">
              <span className="evidence-swatch ladder" aria-hidden="true" />{" "}
              {ladderScales ? t("Milder to harsher") : t("Envelope bounds")}
              <span className="evidence-row-note">
                {ladderScales
                  ? t("{mild}× to {severe}×", ladderScales)
                  : `${t("{n} banded", { n: ladder.n_banded })}${
                      ladder.n_held > 0 ? ` · ${t("{n} held", { n: ladder.n_held })}` : ""
                    }`}
              </span>
            </span>
            <EvidenceTrack zeroPct={gauge.zero.pct} basePct={gauge.base.pct}>
              <span
                className="evidence-band"
                style={{
                  left: `${gauge.ladder.lowPct}%`,
                  width: `${Math.max(gauge.ladder.highPct - gauge.ladder.lowPct, 0.5)}%`
                }}
              />
            </EvidenceTrack>
            <span className="evidence-row-value">
              <span className={tone(ladder.worst_pnl)}>{fmt(ladder.worst_pnl)}</span>
              {rangeSep}
              <span className={tone(ladder.best_pnl)}>{fmt(ladder.best_pnl)}</span>
            </span>
          </li>
        ) : null}
        {gauge.replay && replayRows ? (
          <li className="is-range">
            <span className="evidence-row-label">
              <span className="evidence-swatch replay" aria-hidden="true" /> {t("Analog replay")}
              <span className="evidence-row-note">{t("{n} analogs", { n: replayRows.length })}</span>
            </span>
            <EvidenceTrack zeroPct={gauge.zero.pct} basePct={gauge.base.pct}>
              <span
                className="evidence-span"
                style={{
                  left: `${gauge.replay.minPct}%`,
                  width: `${Math.max(gauge.replay.maxPct - gauge.replay.minPct, 0.5)}%`
                }}
              />
              {replayRows.length > 2 ? (
                <span className="evidence-median" style={{ left: `${gauge.replay.medianPct}%` }} />
              ) : null}
              {gauge.replay.events.map((event) => {
                const rawName =
                  replayRows.find((row) => row.eventId === event.eventId)?.name ?? event.eventId;
                const evName = lang === "ja" ? ja?.events[event.eventId] ?? rawName : rawName;
                return (
                  <span
                    key={event.eventId}
                    className="evidence-event"
                    style={{ left: `${event.pct}%` }}
                    title={`${evName}: ${fmt(event.value)}`}
                  />
                );
              })}
            </EvidenceTrack>
            <span className="evidence-row-value">
              <span className={tone(gauge.replay.min)}>{fmt(gauge.replay.min)}</span>
              {replayRows.length > 2 ? (
                <> / {medianWord} {fmt(gauge.replay.median)}</>
              ) : null}
              {rangeSep}
              <span className={tone(gauge.replay.max)}>{fmt(gauge.replay.max)}</span>
            </span>
          </li>
        ) : null}
        {gauge.ticks.length ? (
          <li className="evidence-axis" aria-hidden="true">
            <span />
            <span className="evidence-axis-ticks">
              {gauge.ticks.map((tick) => (
                <span
                  key={tick.value}
                  className={tick.value === 0 ? "is-zero" : undefined}
                  style={{ left: `${tick.pct}%` }}
                >
                  {fmtTick(tick.value)}
                </span>
              ))}
            </span>
            <span />
          </li>
        ) : null}
      </ul>

      {replayRows && replayRows.length ? (
        <details className="evidence-analogs">
          <summary>{t("Per-analog replay detail ({n})", { n: replayRows.length })}</summary>
          <ul className="replay-events">
            {replayRows.map((row) => (
              <li key={row.eventId}>
                <span className="replay-event-name">
                  {lang === "ja" ? ja?.events[row.eventId] ?? row.name : row.name}
                </span>
                <span className={`replay-event-pnl ${tone(row.pnl)}`}>{fmt(row.pnl)}</span>
                <span className="replay-coverage">
                  {t("{covered}/{total} factors", { covered: row.covered, total: row.total })}
                </span>
              </li>
            ))}
          </ul>
        </details>
      ) : null}

      <p className="replay-caption">
        {band
          ? t("The ±1σ idiosyncratic band is a dispersion floor — not a confidence interval. ")
          : ""}
        {ladder
          ? ladderScales
            ? t(
                "Milder to harsher scales every shock by the same factor — how the result scales, not how likely it is. "
              )
            : t(
                "Envelope bounds push each banded shock to its adverse (or favorable) analog-envelope edge — an evidence-base bound, not a joint scenario. "
              )
          : ""}
        {gauge.replay
          ? t(
              "Analog rows push each selected event's realized factor moves through this book's current betas — historical replay, not a forecast."
            )
          : ""}
      </p>
    </section>
  );
});

function EvidenceTrack({
  zeroPct,
  basePct,
  children
}: {
  zeroPct: number;
  basePct: number;
  children: ReactNode;
}) {
  return (
    <span className="evidence-track" aria-hidden="true">
      <span className="evidence-track-axis" />
      <span className="evidence-zero" style={{ left: `${zeroPct}%` }} />
      {children}
      <span className="evidence-base-guide" style={{ left: `${basePct}%` }} />
    </span>
  );
}

const compactCurrencyCache = new Map<string, Intl.NumberFormat>();

function compactCurrency(value: number, currency: string): string {
  let formatter = compactCurrencyCache.get(currency);
  if (!formatter) {
    try {
      formatter = new Intl.NumberFormat("en-US", {
        style: "currency",
        currency,
        notation: "compact",
        maximumFractionDigits: 1,
        signDisplay: "exceptZero"
      });
      compactCurrencyCache.set(currency, formatter);
    } catch {
      return `${currency} ${Math.round(value).toLocaleString("en-US")}`;
    }
  }
  return formatter.format(value);
}
