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
  available: boolean;
  source: "cash" | "explicit" | "implied" | "trim" | "unavailable";
}

function signedPercent(value: number): string {
  return `${value > 0 ? "+" : ""}${formatPercent(value)}`;
}

/** Instant zero-LLM linear what-if & hedge explorer for any user (including
 * visitors). Scales total P&L by a shock severity multiplier and shifts a
 * configurable slice into CASH, defensive factor ETFs (using the scenario's
 * explicit shock or covariance-implied completion, never phantom 0%), or trims
 * the top losing holding (capped at its actual weight) — without touching
 * canonical results, cache state, or exports. */
export function WhatIfStrip({
  totalPnl,
  nav,
  currency,
  factorShocks,
  completedShocks,
  holdings,
  byTickerTotal
}: {
  totalPnl: number;
  nav: number | null;
  currency: string;
  factorShocks?: FactorShock[];
  completedShocks?: Record<string, number> | null;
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

  const { hasShorts, isDollarNeutral } = useMemo(() => {
    if (!holdings) return { hasShorts: false, isDollarNeutral: false };
    const weights = Object.values(holdings);
    const shortExists = weights.some((w) => w < -1e-9);
    const net = weights.reduce((acc, w) => acc + w, 0);
    return { hasShorts: shortExists, isDollarNeutral: shortExists && Math.abs(net) < 0.05 };
  }, [holdings]);

  const worstHolding = useMemo(() => {
    if (!holdings || !byTickerTotal) return null;
    let best: { ticker: string; weight: number; pnl: number } | null = null;
    for (const [ticker, pnl] of Object.entries(byTickerTotal)) {
      const weight = holdings[ticker] ?? 0;
      if (Math.abs(weight) <= 1e-9 || pnl >= 0) continue;
      if (!best || pnl < best.pnl) {
        best = { ticker, weight, pnl };
      }
    }
    return best;
  }, [holdings, byTickerTotal]);

  const trimMaxPct = useMemo(() => {
    if (!worstHolding) return 50;
    return Math.max(1, Math.min(50, Math.round(Math.abs(worstHolding.weight) * 100)));
  }, [worstHolding]);

  const sleeveOptions = useMemo<SleeveOption[]>(() => {
    const base: SleeveOption[] = [
      {
        key: "CASH",
        label: "CASH",
        shock: 0,
        available: true,
        source: "cash",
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
      if (c.key in shockByFactor) {
        const shock = shockByFactor[c.key];
        base.push({
          key: c.key,
          label: c.label,
          shock,
          available: true,
          source: "explicit",
          note:
            lang === "ja"
              ? `シナリオ想定 ${signedPercent(shock)}`
              : `${signedPercent(shock)} scenario shock`
        });
      } else if (
        completedShocks &&
        c.key in completedShocks &&
        Number.isFinite(completedShocks[c.key])
      ) {
        const shock = completedShocks[c.key];
        base.push({
          key: c.key,
          label: c.label,
          shock,
          available: true,
          source: "implied",
          note:
            lang === "ja"
              ? `共分散推計 ${signedPercent(shock)}（未指定ファクター補完）`
              : `${signedPercent(shock)} covariance-implied (unshocked in scenario)`
        });
      } else {
        base.push({
          key: c.key,
          label: c.label,
          shock: 0,
          available: false,
          source: "unavailable",
          note:
            lang === "ja"
              ? "シナリオ未指定・補完データなし（利用不可）"
              : "Unavailable — not shocked and no covariance completion on this payload"
        });
      }
    }
    if (worstHolding) {
      const isShort = worstHolding.weight < 0;
      const absW = Math.abs(worstHolding.weight);
      base.push({
        key: "TRIM_WORST",
        label: isShort
          ? lang === "ja"
            ? `${worstHolding.ticker} を買戻し`
            : `Cover ${worstHolding.ticker}`
          : lang === "ja"
            ? `${worstHolding.ticker} を圧縮`
            : `Trim ${worstHolding.ticker}`,
        shock: 0,
        available: true,
        source: "trim",
        note: isShort
          ? lang === "ja"
            ? `${worstHolding.ticker} のショート最大 ${formatPercent(absW, 1)} を買戻し`
            : `Covers up to ${formatPercent(absW, 1)} short notional in ${worstHolding.ticker}`
          : lang === "ja"
            ? `${worstHolding.ticker} の最大 ${formatPercent(absW, 1)} をキャッシュへ振替`
            : `Moves up to ${formatPercent(absW, 1)} of ${worstHolding.ticker} to CASH`
      });
    }
    return base;
  }, [factorShocks, shockByFactor, completedShocks, worstHolding, lang]);

  const activeSleeve =
    sleeveOptions.find((opt) => opt.key === sleeve && opt.available) ?? sleeveOptions[0];

  const sliderMax = activeSleeve.key === "TRIM_WORST" ? trimMaxPct : 50;
  const sliderStep = activeSleeve.key === "TRIM_WORST" && sliderMax < 5 ? 1 : 5;
  const effectiveCashPct = Math.min(cashPct, sliderMax);
  const shiftPresets = useMemo(() => {
    if (activeSleeve.key !== "TRIM_WORST") return [0, 10, 20, 30, 40];
    const base = [0, 10, 20, 30, 40].filter((p) => p <= sliderMax);
    if (!base.includes(sliderMax)) base.push(sliderMax);
    return base;
  }, [activeSleeve.key, sliderMax]);

  const shiftFrac = effectiveCashPct / 100;
  const scaledPnl = useMemo(() => {
    let raw: number;
    if (activeSleeve.key === "TRIM_WORST" && worstHolding) {
      const absW = Math.abs(worstHolding.weight);
      const trimmedWeight = Math.min(shiftFrac, absW);
      const removedRatio = absW > 0 ? trimmedWeight / absW : 0;
      raw = (totalPnl - worstHolding.pnl * removedRatio) * scale;
    } else if (isDollarNeutral && activeSleeve.key === "CASH") {
      // On dollar-neutral L/S books, raising cash de-grosses the book proportionally.
      raw = totalPnl * scale * (1 - shiftFrac);
    } else {
      raw = totalPnl * scale * (1 - shiftFrac) + activeSleeve.shock * scale * shiftFrac;
    }
    // Long-only equity portfolios cannot lose more than 100% of NAV (limited liability).
    return !hasShorts ? Math.max(-1.0, raw) : raw;
  }, [activeSleeve, worstHolding, shiftFrac, totalPnl, scale, hasShorts, isDollarNeutral]);

  const isModified = scale !== 1 || effectiveCashPct !== 0;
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
            {effectiveCashPct > 0 ? ` · ${effectiveCashPct}% ${activeSleeve.label}` : ""}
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
                  {effectiveCashPct}% {activeSleeve.label}
                </span>
              </div>
              <input
                id="whatif-cash-slider"
                type="range"
                min={0}
                max={sliderMax}
                step={sliderStep}
                value={effectiveCashPct}
                onChange={(event) => setCashPct(Number(event.target.value))}
              />
              <div className="whatif-presets">
                {shiftPresets.map((pct) => (
                  <button
                    key={pct}
                    type="button"
                    className={`whatif-preset${effectiveCashPct === pct ? " is-selected" : ""}`}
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
                    disabled={!opt.available}
                    onClick={() => {
                      setSleeve(opt.key);
                      const maxForOpt = opt.key === "TRIM_WORST" ? trimMaxPct : 50;
                      const seed = cashPct === 0 && opt.key !== "CASH" ? 10 : cashPct;
                      setCashPct(Math.min(seed, maxForOpt));
                    }}
                    title={opt.note}
                  >
                    {opt.label}
                    {opt.source === "explicit"
                      ? ` (${signedPercent(opt.shock)})`
                      : opt.source === "implied"
                        ? ` (~${signedPercent(opt.shock)})`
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
