import { useMemo, useState } from "react";
import { RotateCcw, Sliders } from "lucide-react";
import { formatCurrency, formatPercent, formatSignedCurrency } from "../charts";
import { useLanguage } from "../i18n";
import type { FactorShock } from "../types";

const SCALE_PRESETS = [0.5, 0.75, 1, 1.25, 1.5, 2] as const;

type HedgeSleeveKey = "CASH" | "SHY" | "GLD" | "USMV" | "XLP" | "XLE" | "TRIM_WORST";

interface SleeveOption {
  key: HedgeSleeveKey;
  label: string;
  shock: number;
  note: string;
}

function signedPercent(value: number): string {
  return `${value > 0 ? "+" : ""}${formatPercent(value)}`;
}

/** Instant zero-LLM linear what-if & hedge explorer for any user (including
 * visitors). Scales total P&L by a shock severity multiplier and shifts a
 * configurable slice into CASH, defensive factor ETFs (using the scenario's
 * own proposed shocks), or trims the top losing holding — without touching
 * canonical results, cache state, or exports. */
export function WhatIfStrip({
  totalPnl,
  nav,
  currency,
  factorShocks,
  holdings,
  byTickerTotal
}: {
  totalPnl: number;
  nav: number | null;
  currency: string;
  factorShocks?: FactorShock[];
  holdings?: Record<string, number>;
  byTickerTotal?: Record<string, number>;
}) {
  const { lang, t } = useLanguage();
  const [open, setOpen] = useState(false);
  const [scale, setScale] = useState(1);
  const [cashPct, setCashPct] = useState(0);
  const [sleeve, setSleeve] = useState<HedgeSleeveKey>("CASH");

  const shockByFactor = useMemo(() => {
    const map: Record<string, number> = {};
    for (const s of factorShocks ?? []) map[s.factor] = s.shock;
    return map;
  }, [factorShocks]);

  const worstHolding = useMemo(() => {
    if (!holdings || !byTickerTotal) return null;
    let best: { ticker: string; weight: number; pnl: number } | null = null;
    for (const [ticker, pnl] of Object.entries(byTickerTotal)) {
      const weight = holdings[ticker] ?? 0;
      if (weight <= 0 || pnl >= 0) continue;
      if (!best || pnl < best.pnl) {
        best = { ticker, weight, pnl };
      }
    }
    return best;
  }, [holdings, byTickerTotal]);

  const sleeveOptions = useMemo<SleeveOption[]>(() => {
    const base: SleeveOption[] = [
      {
        key: "CASH",
        label: "CASH",
        shock: 0,
        note: lang === "ja" ? "ショック 0.00%" : "0.00% shock"
      }
    ];
    if (!factorShocks && !worstHolding) return base;
    const candidates: Array<{ key: HedgeSleeveKey; label: string }> = [
      { key: "SHY", label: "SHY" },
      { key: "GLD", label: "GLD" },
      { key: "USMV", label: "USMV" },
      { key: "XLP", label: "XLP" },
      { key: "XLE", label: "XLE" }
    ];
    for (const c of candidates) {
      const shock = shockByFactor[c.key] ?? 0;
      base.push({
        key: c.key,
        label: c.label,
        shock,
        note:
          c.key in shockByFactor
            ? lang === "ja"
              ? `シナリオ想定 ${signedPercent(shock)}`
              : `${signedPercent(shock)} scenario shock`
            : lang === "ja"
              ? "0%（シナリオ未指定）"
              : "0% (unshocked in scenario)"
      });
    }
    if (worstHolding) {
      base.push({
        key: "TRIM_WORST",
        label: lang === "ja" ? `${worstHolding.ticker} を圧縮` : `Trim ${worstHolding.ticker}`,
        shock: 0,
        note:
          lang === "ja"
            ? `${worstHolding.ticker} の最大 ${formatPercent(worstHolding.weight, 1)} をキャッシュへ振替`
            : `Moves up to ${formatPercent(worstHolding.weight, 1)} of ${worstHolding.ticker} to CASH`
      });
    }
    return base;
  }, [factorShocks, shockByFactor, worstHolding, lang]);

  const activeSleeve =
    sleeveOptions.find((opt) => opt.key === sleeve) ?? sleeveOptions[0];

  const shiftFrac = cashPct / 100;
  const scaledPnl = useMemo(() => {
    if (activeSleeve.key === "TRIM_WORST" && worstHolding) {
      const trimmedWeight = Math.min(shiftFrac, worstHolding.weight);
      const removedRatio = worstHolding.weight > 0 ? trimmedWeight / worstHolding.weight : 0;
      return (totalPnl - worstHolding.pnl * removedRatio) * scale;
    }
    return totalPnl * scale * (1 - shiftFrac) + activeSleeve.shock * scale * shiftFrac;
  }, [activeSleeve, worstHolding, shiftFrac, totalPnl, scale]);

  const isModified = scale !== 1 || cashPct !== 0;
  const diffPnl = scaledPnl - totalPnl;
  const stressedNav = nav != null ? nav * (1 + scaledPnl) : null;
  const tone = scaledPnl < 0 ? "down" : scaledPnl > 0 ? "up" : "";

  return (
    <section
      className={`whatif-strip${isModified ? " is-active" : ""}`}
      aria-label={t("Quick What-If")}
    >
      <div className="whatif-head">
        <button
          type="button"
          className="whatif-toggle"
          aria-expanded={open}
          onClick={() => setOpen((prev) => !prev)}
        >
          <Sliders size={14} aria-hidden="true" />
          <span>{t("Quick What-If")}</span>
          <span className="whatif-pill">
            {scale.toFixed(2).replace(/\.00$/, "")}×
            {cashPct > 0 ? ` · ${cashPct}% ${activeSleeve.label}` : ""}
          </span>
          {isModified ? (
            <strong className={`whatif-preview-val ${tone}`}>
              → {signedPercent(scaledPnl)}
              {nav != null ? ` (${formatSignedCurrency(scaledPnl * nav, currency)})` : ""}
            </strong>
          ) : null}
        </button>
        {isModified ? (
          <button
            type="button"
            className="ghost-button whatif-reset"
            onClick={() => {
              setScale(1);
              setCashPct(0);
              setSleeve("CASH");
            }}
          >
            <RotateCcw size={13} aria-hidden="true" /> {t("Reset")}
          </button>
        ) : null}
      </div>

      {open ? (
        <div className="whatif-body">
          <div className="whatif-controls">
            <div className="whatif-control">
              <div className="whatif-control-head">
                <label htmlFor="whatif-scale-slider">{t("Severity scale")}</label>
                <span className="whatif-readout">{scale.toFixed(2)}×</span>
              </div>
              <input
                id="whatif-scale-slider"
                type="range"
                min={0.25}
                max={2.5}
                step={0.05}
                value={scale}
                onChange={(event) => setScale(Number(event.target.value))}
              />
              <div className="whatif-presets">
                {SCALE_PRESETS.map((preset) => (
                  <button
                    key={preset}
                    type="button"
                    className={`whatif-preset${Math.abs(scale - preset) < 0.001 ? " is-selected" : ""}`}
                    onClick={() => setScale(preset)}
                  >
                    {preset}×
                  </button>
                ))}
              </div>
            </div>

            <div className="whatif-control">
              <div className="whatif-control-head">
                <label htmlFor="whatif-cash-slider">
                  {activeSleeve.key === "CASH" ? t("Cash cushion") : t("Hedge / rebalance shift")}
                </label>
                <span className="whatif-readout">
                  {cashPct}% {activeSleeve.label}
                </span>
              </div>
              <input
                id="whatif-cash-slider"
                type="range"
                min={0}
                max={50}
                step={5}
                value={cashPct}
                onChange={(event) => setCashPct(Number(event.target.value))}
              />
              <div className="whatif-presets">
                {[0, 10, 20, 30, 40].map((pct) => (
                  <button
                    key={pct}
                    type="button"
                    className={`whatif-preset${cashPct === pct ? " is-selected" : ""}`}
                    onClick={() => setCashPct(pct)}
                  >
                    {pct}%
                  </button>
                ))}
              </div>
            </div>
          </div>

          {sleeveOptions.length > 1 ? (
            <div className="whatif-sleeve-row" role="group" aria-label={t("Hedge sleeve")}>
              <span className="whatif-sleeve-label">{t("Shift sleeve:")}</span>
              <div className="whatif-presets">
                {sleeveOptions.map((opt) => (
                  <button
                    key={opt.key}
                    type="button"
                    className={`whatif-preset${activeSleeve.key === opt.key ? " is-selected" : ""}`}
                    onClick={() => {
                      setSleeve(opt.key);
                      if (cashPct === 0 && opt.key !== "CASH") setCashPct(10);
                    }}
                    title={opt.note}
                  >
                    {opt.label}
                    {opt.key !== "CASH" && opt.key !== "TRIM_WORST" && opt.key in shockByFactor
                      ? ` (${signedPercent(opt.shock)})`
                      : ""}
                  </button>
                ))}
              </div>
              <span className="muted whatif-sleeve-note">{activeSleeve.note}</span>
            </div>
          ) : null}

          <div className="whatif-summary">
            <div>
              <span className="whatif-metric-label">{t("What-If P&L")}</span>
              <strong className={`whatif-metric-value ${tone}`}>{signedPercent(scaledPnl)}</strong>
            </div>
            {stressedNav != null ? (
              <div>
                <span className="whatif-metric-label">{t("What-If NAV")}</span>
                <strong className="whatif-metric-value">
                  {formatCurrency(stressedNav, currency)}
                </strong>
              </div>
            ) : null}
            <div>
              <span className="whatif-metric-label">{t("Drawdown buffered")}</span>
              <strong className={`whatif-metric-value ${diffPnl >= 0 ? "up" : "down"}`}>
                {signedPercent(diffPnl)}
                {nav != null ? ` (${formatSignedCurrency(diffPnl * nav, currency)})` : ""}
              </strong>
            </div>
          </div>

          <p className="hint whatif-caption">
            {t("Instant linear what-if overlay — canonical results and exports remain unchanged.")}
          </p>
        </div>
      ) : null}
    </section>
  );
}
