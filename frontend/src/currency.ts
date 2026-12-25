import type {
  DisplayCurrency,
  DisplayFxRatesResponse,
  DisplayUnits,
  SupportedLanguage,
  ValuedPosition
} from "./types";

export const PRIMARY_DISPLAY_CURRENCIES: readonly DisplayCurrency[] = [
  "USD",
  "JPY",
  "EUR",
  "GBP",
  "SGD",
  "HKD"
] as const;

export const DISPLAY_CURRENCIES: readonly DisplayCurrency[] = [
  "USD",
  "JPY",
  "EUR",
  "GBP",
  "SGD",
  "HKD",
  "CAD",
  "AUD",
  "CHF"
] as const;

const STORAGE_KEY = "nami-currency";

export const CURRENCY_META: Record<
  DisplayCurrency,
  {
    symbol: string;
    nameEn: string;
    nameJa: string;
    /** Market quote convention: "direct" prints USD/XXX (e.g. USD/JPY 160.73),
     * "inverse" prints XXX/USD (e.g. EUR/USD 1.080). */
    pairKind: "direct" | "inverse";
  }
> = {
  USD: { symbol: "$", nameEn: "US Dollar", nameJa: "米ドル", pairKind: "direct" },
  JPY: { symbol: "¥", nameEn: "Japanese Yen", nameJa: "日本円", pairKind: "direct" },
  EUR: { symbol: "€", nameEn: "Euro", nameJa: "ユーロ", pairKind: "inverse" },
  GBP: { symbol: "£", nameEn: "British Pound", nameJa: "英ポンド", pairKind: "inverse" },
  SGD: { symbol: "S$", nameEn: "Singapore Dollar", nameJa: "シンガポールドル", pairKind: "direct" },
  HKD: { symbol: "HK$", nameEn: "Hong Kong Dollar", nameJa: "香港ドル", pairKind: "direct" },
  CAD: { symbol: "C$", nameEn: "Canadian Dollar", nameJa: "カナダドル", pairKind: "direct" },
  AUD: { symbol: "A$", nameEn: "Australian Dollar", nameJa: "豪ドル", pairKind: "inverse" },
  CHF: { symbol: "CHF", nameEn: "Swiss Franc", nameJa: "スイスフラン", pairKind: "direct" }
};

export function isDisplayCurrency(value: unknown): value is DisplayCurrency {
  return typeof value === "string" && (DISPLAY_CURRENCIES as readonly string[]).includes(value);
}

/** The manual price as it was typed; `current_price_local` holds it in the major currency. */
export function typedManualPrice(
  pos: Pick<ValuedPosition, "current_price_local" | "manual_price_unit">
): string {
  if (pos.current_price_local == null) return "";
  if (pos.manual_price_unit !== "GBp") return String(pos.current_price_local);
  return String(Number((pos.current_price_local * 100).toPrecision(12)));
}

export function currencySymbol(currency: string): string {
  return isDisplayCurrency(currency) ? CURRENCY_META[currency].symbol : currency;
}

export function readPersistedCurrency(): DisplayCurrency {
  if (typeof window === "undefined") return "USD";
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    return isDisplayCurrency(raw) ? raw : "USD";
  } catch {
    return "USD";
  }
}

export function persistCurrency(currency: DisplayCurrency): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(STORAGE_KEY, currency);
  } catch {
    // Storage blocked (private mode / quota) — continue in-memory.
  }
}

export function displayModeForCurrency(
  currency: DisplayCurrency
): Exclude<DisplayUnits, "pct"> {
  switch (currency) {
    case "JPY":
      return "jpy";
    case "EUR":
      return "eur";
    case "GBP":
      return "gbp";
    case "SGD":
      return "sgd";
    case "HKD":
      return "hkd";
    case "CAD":
      return "cad";
    case "AUD":
      return "aud";
    case "CHF":
      return "chf";
    default:
      return "usd";
  }
}

export function currencyFromDisplayMode(mode: DisplayUnits): DisplayCurrency | null {
  switch (mode) {
    case "usd":
      return "USD";
    case "jpy":
      return "JPY";
    case "eur":
      return "EUR";
    case "gbp":
      return "GBP";
    case "sgd":
      return "SGD";
    case "hkd":
      return "HKD";
    case "cad":
      return "CAD";
    case "aud":
      return "AUD";
    case "chf":
      return "CHF";
    default:
      return null;
  }
}

/** Return the T-1 multiplier (target currency units per 1 USD) and as-of date,
 * or null (fail-closed) when a non-USD rate is missing or non-positive. */
export function resolveFxRate(
  currency: DisplayCurrency,
  fxRates: DisplayFxRatesResponse | null
): { scale: number; asOf: string | null } | null {
  if (currency === "USD") return { scale: 1, asOf: null };
  const raw = fxRates?.rates?.[currency];
  if (raw == null || !Number.isFinite(raw) || raw <= 0) return null;
  return { scale: raw, asOf: fxRates?.as_of?.[currency] ?? null };
}

/** Standard market quote string: "USD/JPY 160.73", "EUR/USD 1.080", "GBP/USD 1.270". */
export function formatMarketFxQuote(
  currency: DisplayCurrency,
  scale: number
): string {
  const meta = CURRENCY_META[currency];
  if (meta.pairKind === "inverse") {
    return `${currency}/USD ${(1 / scale).toFixed(3)}`;
  }
  return `USD/${currency} ${scale.toFixed(
    currency === "SGD" || currency === "HKD" || currency === "CAD" || currency === "CHF" ? 4 : 2
  )}`;
}

/** Full provenance badge text for toolbars, tearsheets, and copied briefs. */
export function formatFxProvenance(
  currency: DisplayCurrency,
  fxRates: DisplayFxRatesResponse | null,
  lang: SupportedLanguage
): string | null {
  if (currency === "USD") return null;
  const resolved = resolveFxRate(currency, fxRates);
  if (!resolved) return null;
  const quote = formatMarketFxQuote(currency, resolved.scale);
  if (lang === "ja") {
    return `T-1 為替 ${quote}${resolved.asOf ? ` (${resolved.asOf} 終値)` : ""}`;
  }
  return `T-1 ${quote}${resolved.asOf ? ` (${resolved.asOf})` : ""}`;
}
