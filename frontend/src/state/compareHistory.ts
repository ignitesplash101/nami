import type { SessionRunEntry } from "../panels/CompareArea";
import type { LocalSavedScenario } from "../localLibrary";
import type { ScenarioResult } from "../types";

function identity(result: ScenarioResult) {
  return JSON.stringify([
    result.portfolio_key, result.portfolio_name, result.market_date, result.scenario_text.trim(),
    Object.entries(result.portfolio_holdings).sort(), result.portfolio_pnl.total_pnl,
    result.factor_shocks.map(({factor, shock}) => [factor, shock]).sort()
  ]);
}

export function comparisonEntries(history: SessionRunEntry[], saved: LocalSavedScenario[]) {
  const all = [...history, ...saved.map((entry) => ({
    id: "local:" + entry.id,
    label: entry.name,
    capturedAt: entry.savedAt,
    envelope: entry.envelope,
    canonical: entry.canonical
  }))];
  const seen = new Set<string>();
  return all.filter(entry => {
    const key = identity(entry.envelope.result);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}
