import { useState } from "react";
import { RotateCcw, Sliders } from "lucide-react";
import { formatCurrency, formatPercent, formatSignedCurrency } from "../charts";
import { useLanguage } from "../i18n";

const SCALE_PRESETS = [0.5, 0.75, 1, 1.25, 1.5, 2] as const;

function signedPercent(value: number): string {
  return `${value > 0 ? "+" : ""}${formatPercent(value)}`;
}

/** Instant zero-LLM linear what-if overlay for any user (including visitors).
 * Scales total P&L by a shock severity multiplier and optional zero-beta CASH
 * cushion without touching canonical results, cache state, or exports. */
export function WhatIfStrip({
  totalPnl,
  nav,
  currency
}: {
  totalPnl: number;
  nav: number | null;
  currency: string;
}) {
  const { t } = useLanguage();
  const [open, setOpen] = useState(false);
  const [scale, setScale] = useState(1);
  const [cashPct, setCashPct] = useState(0);

  const isModified = scale !== 1 || cashPct !== 0;
  const scaledPnl = totalPnl * scale * (1 - cashPct / 100);
  const diffPnl = scaledPnl - totalPnl;
  const stressedNav = nav != null ? nav * (1 + scaledPnl) : null;
  const tone = scaledPnl < 0 ? "down" : scaledPnl > 0 ? "up" : "";

  return (
    <section className={`whatif-strip${isModified ? " is-active" : ""}`} aria-label={t("Quick What-If")}>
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
            {cashPct > 0 ? ` · ${cashPct}% CASH` : ""}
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
                <label htmlFor="whatif-cash-slider">{t("Cash cushion")}</label>
                <span className="whatif-readout">{cashPct}% CASH</span>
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
