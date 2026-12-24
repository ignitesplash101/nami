const currencyFormatterCache = new Map<string, Intl.NumberFormat>();

export function formatPercent(value: number, digits = 2): string {
  return `${(value * 100).toFixed(digits)}%`;
}

/** Signed percentage with near-zero snapping so `-0.00%` never renders. */
export function signedPercent(value: number, digits = 2): string {
  const threshold = 0.5 * 10 ** -(digits + 2);
  const clean = Math.abs(value) < threshold ? 0 : value;
  return `${clean > 0 ? "+" : ""}${formatPercent(clean, digits)}`;
}

export function formatCurrency(value: number, currency = "USD", digits = 0): string {
  const key = `${currency}|${digits}`;
  let formatter = currencyFormatterCache.get(key);
  if (!formatter) {
    try {
      formatter = new Intl.NumberFormat("en-US", {
        style: "currency",
        currency,
        maximumFractionDigits: digits,
        minimumFractionDigits: digits
      });
      currencyFormatterCache.set(key, formatter);
    } catch {
      return `${currency} ${value.toLocaleString("en-US", { maximumFractionDigits: digits })}`;
    }
  }
  return formatter.format(value);
}

/** Signed dollar P&L: "+$12,340" / "-$5,400". */
export function formatSignedCurrency(value: number, currency = "USD", digits = 0): string {
  const prefix = value > 0 ? "+" : "";
  return `${prefix}${formatCurrency(value, currency, digits)}`;
}

/**
 * Parse a free-text US-dollar portfolio value into a positive number, or null.
 * An amount marked with another currency is refused: reading ¥1,000,000 as
 * $1,000,000 would overstate it more than a hundredfold.
 * Accepts "$1,000,000", "1,000,000", "1m", "250k", "2.5b". Rejects junk,
 * non-finite, and non-positive (so JSON never carries a silent NaN/null NAV).
 */
export function parseNav(input: string): number | null {
  if (!input) return null;
  const cleaned = input.trim().toLowerCase().replace(/[$,\s]/g, "");
  const match = cleaned.match(/^([0-9]*\.?[0-9]+)([kmb])?$/);
  if (!match) return null;
  const mult = match[2] === "k" ? 1e3 : match[2] === "m" ? 1e6 : match[2] === "b" ? 1e9 : 1;
  const value = parseFloat(match[1]) * mult;
  return Number.isFinite(value) && value > 0 ? value : null;
}

/**
 * Canonical ticker form, mirroring the server's normalize_ticker: trim, then
 * uppercase. A Yahoo suffix after the LAST dot is uppercased too (e.g. "7203.t"
 * -> "7203.T", "brk-b" -> "BRK-B"). Applied live on input so the editor shows
 * exactly what the server will store — no submit-time surprise.
 */
export function normalizeTicker(raw: string): string {
  const s = raw.trim();
  const i = s.lastIndexOf(".");
  return i === -1
    ? s.toUpperCase()
    : `${s.slice(0, i).toUpperCase()}.${s.slice(i + 1).toUpperCase()}`;
}
