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
export type ScenarioDraftMode = "auto" | "sample" | "custom";
export type HoldingUnits = "weights" | "shares";

export const AUTO_SCENARIO_PROMPT_EN =
  "Identify and model the single most likely, highest-impact near-term macro or market risk event facing global markets today based on live market news, VIX, sovereign yields, credit spreads, and FX. Explain why it is the leading current risk and calibrate coherent cross-asset factor shocks.";

export const AUTO_SCENARIO_PROMPT_JA =
  "最新の市場ニュース、VIX、金利、クレジットスプレッド、為替を踏まえ、足元のグローバル市場で最も起こりやすく影響が大きい短期マクロ・市場リスクをAIが自動特定し、その根拠と首尾一貫したクロスアセットのファクターショックをモデル化してください。";

export const AUTO_HORIZON_PROMPT_EN =
  "Identify and model the single most likely multi-horizon cross-asset macro trajectory from today's live market regime (yield curves, central-bank policy paths, VIX, FX, and earnings/growth momentum) across each requested horizon checkpoint, calibrating cumulative shocks coherently over time.";

export const AUTO_HORIZON_PROMPT_JA =
  "足元の金利カーブ、中央銀行の金融政策見通し、VIX、為替、景気・業績モメンタムおよび最新ニュースを踏まえ、今後最も蓋然性の高いマルチホライズンのクロスアセット市場推移をAIが自動構築し、各時点の累積ショックを整合的にモデル化してください。";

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
