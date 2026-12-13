/** Admin-only formatting and SVG layout helpers (lazy-chunk only). */
import type { AdminReportingCurrency } from "./types";

export const ADMIN_CURRENCIES: readonly AdminReportingCurrency[] = [
  "USD",
  "JPY",
  "SGD",
  "HKD",
  "EUR",
  "GBP",
  "CAD",
  "AUD",
  "CHF"
] as const;

const SYMBOLS: Record<string, string> = {
  USD: "$",
  JPY: "¥",
  SGD: "S$",
  HKD: "HK$",
  EUR: "€",
  GBP: "£",
  CAD: "C$",
  AUD: "A$",
  CHF: "CHF "
};

export function fmtMoney(val: number | null | undefined, currency = "USD", compact = false): string {
  if (val == null || !Number.isFinite(val)) return "—";
  const sym = SYMBOLS[currency] ?? `${currency} `;
  const sign = val < 0 ? "-" : "";
  const abs = Math.abs(val);
  if (compact) {
    if (abs >= 1e9) return `${sign}${sym}${(abs / 1e9).toFixed(2)}B`;
    if (abs >= 1e6) return `${sign}${sym}${(abs / 1e6).toFixed(2)}M`;
    if (abs >= 1e3) return `${sign}${sym}${(abs / 1e3).toFixed(1)}k`;
  }
  const digits = currency === "JPY" ? 0 : 2;
  return `${sign}${sym}${abs.toLocaleString("en-US", {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits
  })}`;
}

export function fmtSignedMoney(val: number | null | undefined, currency = "USD", compact = false): string {
  if (val == null || !Number.isFinite(val)) return "—";
  const prefix = val > 0 ? "+" : "";
  return `${prefix}${fmtMoney(val, currency, compact)}`;
}

export function fmtPct(val: number | null | undefined, digits = 1, signed = false): string {
  if (val == null || !Number.isFinite(val)) return "—";
  const prefix = signed && val > 0 ? "+" : "";
  return `${prefix}${(val * 100).toFixed(digits)}%`;
}

/** Precision-safe coverage/proxy share formatter: never rounds a non-zero small share (e.g. 0.4% or 0.04%) to "0%". */
export function fmtCoveragePct(val: number | null | undefined): string {
  if (val == null || !Number.isFinite(val)) return "—";
  const pct = val * 100;
  if (pct <= 1e-9) return "0%";
  if (pct < 0.1) return "<0.1%";
  return `${pct.toFixed(1)}%`;
}

export function fmtShares(val: number | null | undefined, signed = false): string {
  if (val == null || !Number.isFinite(val)) return "—";
  const abs = Math.abs(val);
  if (abs < 1e-6) return "0";
  const digits = Math.abs(val - Math.round(val)) < 1e-4 ? 0 : abs < 1 ? 4 : 2;
  const prefix = signed && val > 0 ? "+" : val < 0 ? "-" : "";
  return `${prefix}${abs.toLocaleString("en-US", {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits
  })}`;
}

export interface TreemapInput {
  id: string;
  label: string;
  sublabel?: string;
  value: number;
  metric: number;
  group?: string;
}

export interface TreemapRect extends TreemapInput {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** Deterministic binary-split treemap layout (zero extra deps, well-proportioned tiles). */
export function layoutTreemap(
  items: TreemapInput[],
  width: number,
  height: number
): TreemapRect[] {
  const valid = items
    .filter((it) => Number.isFinite(it.value) && it.value > 0)
    .sort((a, b) => b.value - a.value);
  const out: TreemapRect[] = [];
  function split(list: TreemapInput[], x: number, y: number, w: number, h: number) {
    if (list.length === 0 || w <= 0 || h <= 0) return;
    if (list.length === 1) {
      out.push({ ...list[0], x, y, w, h });
      return;
    }
    const total = list.reduce((acc, it) => acc + it.value, 0);
    let half = 0;
    let cut = 1;
    for (let i = 0; i < list.length - 1; i += 1) {
      half += list[i].value;
      cut = i + 1;
      if (half >= total * 0.48) break;
    }
    const ratio = total > 0 ? half / total : 0.5;
    if (w >= h) {
      const w1 = w * ratio;
      split(list.slice(0, cut), x, y, w1, h);
      split(list.slice(cut), x + w1, y, w - w1, h);
    } else {
      const h1 = h * ratio;
      split(list.slice(0, cut), x, y, w, h1);
      split(list.slice(cut), x, y + h1, w, h - h1);
    }
  }
  split(valid, 0, 0, width, height);
  return out;
}

const IMPORT_META_TAGS = new Set([
  "partial",
  "actual-units",
  "actual_units",
  "imported",
  "migrated",
  "auto-migrated"
]);

/** Identifies import/migration provenance tags (dates, 'partial', 'actual-units') so tables highlight real investment tags first. */
export function isSystemImportTag(tag: string): boolean {
  const clean = tag.trim().toLowerCase();
  if (!clean) return true;
  if (IMPORT_META_TAGS.has(clean)) return true;
  return /^\d{4}-\d{2}-\d{2}$/.test(clean);
}

export function filterDisplayTags(tags: string[], includeSystem = false): string[] {
  return includeSystem ? tags : tags.filter((t) => !isSystemImportTag(t));
}
