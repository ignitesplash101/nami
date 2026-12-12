import { normalizeTicker } from "./charts";

/** Custom-book form model shared by App (state + run payloads) and the
 * portfolio panel (editor UI). Weight strings stay raw user input — parsing
 * happens at the payload boundary via holdingsFromRows. */

export interface HoldingRow {
  id: string;
  ticker: string;
  weight: string;
}

export type PortfolioMode = "sample" | "saved" | "custom";
export type ScenarioDraftMode = "sample" | "custom";
export type HoldingUnits = "weights" | "shares";

export const defaultCustomRows: HoldingRow[] = [
  { id: "row-aapl", ticker: "AAPL", weight: "0.5" },
  { id: "row-msft", ticker: "MSFT", weight: "0.5" }
];

export function holdingsFromRows(rows: HoldingRow[]): Record<string, number> {
  const holdings: Record<string, number> = {};
  for (const row of rows) {
    const ticker = normalizeTicker(row.ticker);
    if (!ticker) continue;
    holdings[ticker] = (holdings[ticker] ?? 0) + Number(row.weight);
  }
  return holdings;
}

export function parseCsv(text: string): HoldingRow[] {
  const lines = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  const firstLower = lines[0]?.toLowerCase() ?? "";
  const isHeader =
    firstLower.includes("ticker") ||
    firstLower.includes("symbol") ||
    firstLower.includes("weight") ||
    firstLower.includes("shares") ||
    firstLower.includes("quantity");
  const dataLines = isHeader ? lines.slice(1) : lines;
  return dataLines.map((line, index) => {
    const parts = line.includes(",")
      ? line.split(",")
      : line.includes("\t")
        ? line.split("\t")
        : line.includes(";")
          ? line.split(";")
          : line.split(/\s+/);
    const ticker = (parts[0] ?? "").trim().replace(/^["']|["']$/g, "");
    const rawNum = (parts[1] ?? "").trim().replace(/^["']|["']$/g, "").replace(/%$/, "");
    return {
      id: `csv-${index}-${ticker}`,
      ticker: normalizeTicker(ticker),
      weight: rawNum
    };
  });
}
