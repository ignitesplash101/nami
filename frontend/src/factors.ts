import type { FactorMetadata, FactorMetadataMap, FactorReturnUnit } from "./types";

export const FALLBACK_FACTORS: FactorMetadataMap = {
  SPY: {
    key: "SPY",
    ticker: "SPY",
    group: "market",
    short_label: "US large-cap",
    display_name: "US large-cap equities",
    description: "US large-cap equity ETF; weekly % return.",
    unit: "simple_return"
  },
  ACWI: {
    key: "ACWI",
    ticker: "ACWI",
    group: "market",
    short_label: "Global equities",
    display_name: "Global equities",
    description: "Global developed and emerging market equity ETF; weekly % return.",
    unit: "simple_return"
  },
  EFA: label("EFA", "market", "DM ex-US equities", "Developed ex-US equities"),
  EWJ: label("EWJ", "market", "Japan equities", "Japan equities"),
  XLK: label("XLK", "sector", "US technology", "US technology"),
  XLF: label("XLF", "sector", "US financials", "US financials"),
  XLE: label("XLE", "sector", "US energy", "US energy"),
  XLV: label("XLV", "sector", "US health care", "US health care"),
  XLI: label("XLI", "sector", "US industrials", "US industrials"),
  XLY: label("XLY", "sector", "US discretionary", "US consumer discretionary"),
  XLP: label("XLP", "sector", "US staples", "US consumer staples"),
  XLU: label("XLU", "sector", "US utilities", "US utilities"),
  XLB: label("XLB", "sector", "US materials", "US materials"),
  XLRE: label("XLRE", "sector", "US real estate", "US real estate"),
  XLC: label("XLC", "sector", "US comm services", "US communication services"),
  MTUM: label("MTUM", "style", "Momentum", "Momentum stocks"),
  QUAL: label("QUAL", "style", "Quality", "Quality stocks"),
  VLUE: label("VLUE", "style", "Value", "Value stocks"),
  SIZE: label("SIZE", "style", "Small-cap tilt", "Small-cap tilt"),
  USMV: label("USMV", "style", "Low volatility", "Low-volatility stocks"),
  TNX: label("TNX", "macro", "US 10Y yield", "US 10Y yield", "^TNX", "yield_change"),
  DXY: label("DXY", "macro", "US dollar", "US dollar", "DX-Y.NYB", "log_return"),
  USDJPY: label("USDJPY", "macro", "USD/JPY", "USD/JPY exchange rate", "USDJPY=X", "log_return"),
  VIX: label("VIX", "macro", "Equity volatility", "Equity volatility", "^VIX", "log_return"),
  OIL: label("OIL", "macro", "Oil price", "Oil price", "CL=F", "log_return"),
  HYG: label("HYG", "macro", "High-yield credit", "High-yield credit"),
  GLD: label("GLD", "macro", "Gold", "Gold"),
  SHY: label("SHY", "macro", "Short Treasuries", "Short-duration Treasuries")
};

function label(
  key: string,
  group: FactorMetadata["group"],
  shortLabel: string,
  displayName: string,
  ticker = key,
  unit: FactorReturnUnit = "simple_return"
): FactorMetadata {
  return {
    key,
    ticker,
    group,
    short_label: shortLabel,
    display_name: displayName,
    description: displayName,
    unit
  };
}

export function factorMap(items: FactorMetadata[]): FactorMetadataMap {
  return {
    ...FALLBACK_FACTORS,
    ...Object.fromEntries(items.map((item) => [item.key, item]))
  };
}

export function factorUnit(
  factors: FactorMetadataMap | undefined,
  key: string
): FactorReturnUnit {
  const unit = factors?.[key]?.unit ?? FALLBACK_FACTORS[key]?.unit;
  if (unit === "yield_change" || unit === "log_return" || unit === "simple_return") {
    return unit;
  }
  return "simple_return";
}

/** Format a factor shock in its native unit:
 *  - `yield_change` (TNX): signed basis points (`+75 bps`, `-25 bps`, `0 bps`)
 *  - `log_return` (VIX/OIL/DXY/USDJPY): exact cumulative percentage move `exp(v) - 1`
 *    so VIX `+0.693` displays as `+100.0%` rather than raw log `+69.3%`
 *  - `simple_return` (equity/bond ETFs): signed percentage (`-10.0%`, `+12.0%`). */
export function formatFactorShock(
  key: string,
  value: number,
  factors?: FactorMetadataMap,
  digits = 1
): string {
  const unit = factorUnit(factors, key);
  if (unit === "yield_change") {
    const bps = value * 10_000;
    const clean = Math.abs(bps) < 0.05 ? 0 : bps;
    const prefix = clean > 0 ? "+" : "";
    const formatted =
      Math.abs(clean - Math.round(clean)) < 0.05 ? String(Math.round(clean)) : clean.toFixed(1);
    return `${prefix}${formatted} bps`;
  }
  const displayVal = unit === "log_return" ? Math.exp(value) - 1 : value;
  const threshold = 0.5 * 10 ** -(digits + 2);
  const clean = Math.abs(displayVal) < threshold ? 0 : displayVal;
  const prefix = clean > 0 ? "+" : "";
  return `${prefix}${(clean * 100).toFixed(digits)}%`;
}

/** Convert an engine factor shock to user-facing input units (bps for yield_change,
 *  exact percentage move `(exp(v)-1)*100` for log_return, `v*100` for simple_return). */
export function factorShockToInputValue(
  key: string,
  value: number,
  factors?: FactorMetadataMap
): number {
  const unit = factorUnit(factors, key);
  if (unit === "yield_change") return Math.round(value * 10_000);
  if (unit === "log_return") return Number(((Math.exp(value) - 1) * 100).toFixed(2));
  return Number((value * 100).toFixed(2));
}

/** Convert a user-facing input value (bps or %) back to the engine's native factor shock unit. */
export function inputValueToFactorShock(
  key: string,
  input: number,
  factors?: FactorMetadataMap
): number {
  const unit = factorUnit(factors, key);
  if (unit === "yield_change") return input / 10_000;
  if (unit === "log_return") {
    const safePct = Math.max(-95, input);
    return Math.log(1 + safePct / 100);
  }
  return input / 100;
}

export function factorDisplayName(
  factors: FactorMetadataMap | undefined,
  key: string,
  variant: "full" | "short" = "full"
): string {
  const meta = factors?.[key] ?? FALLBACK_FACTORS[key];
  if (!meta) return key;
  const labelText = variant === "short" ? meta.short_label : meta.display_name;
  return `${labelText} (${key})`;
}

export function factorDescription(factors: FactorMetadataMap | undefined, key: string): string {
  const meta = factors?.[key] ?? FALLBACK_FACTORS[key];
  if (!meta) return key;
  return `${meta.display_name} (${key}); market data ticker ${meta.ticker}. ${meta.description}`;
}
