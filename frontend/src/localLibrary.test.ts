import { beforeEach, describe, expect, it } from "vitest";
import {
  buildLocalExportBundle,
  clearLocalLibrary,
  deleteLocalHorizonPath,
  deleteLocalScenario,
  importLocalScenariosJson,
  listLocalHorizonPaths,
  listLocalScenarios,
  loadPersistedRunHistory,
  parseImportedScenariosJson,
  persistRunHistory,
  saveLocalHorizonPath,
  saveLocalScenario
} from "./localLibrary";
import type { ScenarioRunResponse } from "./types";

function makeCheckpoint(label: string, weeks: number) {
  const fit = { mahalanobis_distance: 1, dof: 3 };
  return {
    label,
    horizon_weeks: weeks,
    cumulative_pnl: -0.1,
    leg_pnl: -0.1,
    drawdown_from_peak: -0.1,
    idio_band_1sigma: 0.01,
    macro_implied_cumulative_pnl: -0.1,
    override_delta_cumulative_pnl: 0,
    periphery_cumulative_pnl: 0,
    macro_implied_leg_pnl: -0.1,
    override_delta_leg_pnl: 0,
    periphery_leg_pnl: 0,
    cumulative_plausibility: fit,
    leg_plausibility: fit
  };
}

function makeSampleEnvelope(overrides?: {
  text?: string;
  portfolioName?: string;
  pnl?: number;
}): ScenarioRunResponse {
  const text = overrides?.text ?? "BoJ surprise rate hike triggers yen carry unwind.";
  const portfolioName = overrides?.portfolioName ?? "Japan Core Equity";
  const pnl = overrides?.pnl ?? -0.094;
  return {
    result: {
      scenario_text: text,
      portfolio_key: "japan_equity",
      portfolio_name: portfolioName,
      portfolio_holdings: { "7203.T": 0.5, "6758.T": 0.5 },
      market_date: "2026-12-10",
      analogs_selected: [],
      factor_envelope: {},
      factor_shocks: [{ factor: "USDJPY", shock: -0.08, reasoning: "Yen strengthens sharply." }],
      periphery_shocks: [],
      narrative: "Hypothetical BoJ shock narrative.",
      citations: [],
      portfolio_pnl: {
        total_pnl: pnl,
        by_factor_naive: { USDJPY: pnl },
        by_factor_conditional_shapley: null,
        by_factor_conditional_shapley_explicit: { USDJPY: pnl },
        by_factor_conditional_shapley_grouped: null,
        by_ticker_factor: { "7203.T": pnl * 0.5, "6758.T": pnl * 0.5 },
        by_ticker_periphery: { "7203.T": 0, "6758.T": 0 },
        by_ticker_total: { "7203.T": pnl * 0.5, "6758.T": pnl * 0.5 }
      },
      narrative_shapley: null,
      adjustment_history: [],
      requested_as_of_date: null,
      narrative_mode: "grounded",
      selected_event_ids: ["yen-carry-unwind-2024"]
    },
    analog_events: {},
    cache_key: "live-cache-key-that-must-strip",
    reproducibility: null
  };
}

describe("localLibrary (browser storage)", () => {
  beforeEach(async () => {
    window.localStorage.clear();
    await clearLocalLibrary();
  });

  it("saves, lists, strips cache_key, and deletes local scenarios", async () => {
    const saved = await saveLocalScenario({
      name: "BoJ Hike Stress",
      tags: ["japan", "macro"],
      notes: "Q4 IC prep",
      envelope: makeSampleEnvelope()
    });
    expect(saved.id).toMatch(/^loc_/);
    expect(saved.envelope.cache_key).toBeNull();
    expect(saved.totalPnl).toBeCloseTo(-0.094, 6);

    const rows = await listLocalScenarios();
    expect(rows).toHaveLength(1);
    expect(rows[0].name).toBe("BoJ Hike Stress");
    expect(rows[0].tags).toEqual(["japan", "macro"]);

    await deleteLocalScenario(saved.id);
    expect(await listLocalScenarios()).toHaveLength(0);
  });

  it("persists and reloads session run history", async () => {
    const env = makeSampleEnvelope({ pnl: -0.055 });
    await persistRunHistory([
      {
        id: "run-1",
        label: "BoJ shock",
        capturedAt: "2026-12-11T10:00:00Z",
        envelope: env,
        canonical: env.result
      }
    ]);

    const loaded = await loadPersistedRunHistory();
    expect(loaded).toHaveLength(1);
    expect(loaded[0].id).toBe("run-1");
    expect(loaded[0].envelope.cache_key).toBeNull();
    expect(loaded[0].envelope.result.portfolio_pnl.total_pnl).toBeCloseTo(-0.055, 6);
  });

  it("round-trips export bundle and cloud SavedScenarioRecord imports", async () => {
    const rec = await saveLocalScenario({
      name: "Exportable Stress",
      tags: ["macro"],
      envelope: makeSampleEnvelope({ pnl: -0.11 })
    });
    const hp = await saveLocalHorizonPath({
      name: "BoJ 1M-1Y Path",
      tags: ["horizon"],
      portfolioName: "Japan Core Equity",
      portfolioKey: "japan_equity",
      asOfDate: "2026-12-10",
      troughPnl: -0.14,
      terminalPnl: -0.08,
      horizonLabels: ["1M", "3M", "1Y"],
      payload: {
        checkpoints: [makeCheckpoint("1M", 4), makeCheckpoint("3M", 13), makeCheckpoint("1Y", 52)],
        summary: {
          trough_pnl: -0.14,
          trough_drawdown: -0.14,
          trough_horizon: "3M",
          terminal_pnl: -0.08
        },
        citations: [
          { title: "Bad", url: "javascript:alert(1)" },
          { title: "Good", url: "https://example.com/boj" }
        ]
      }
    });
    expect(hp.id).toMatch(/^hp_/);
    expect((hp.payload as { citations: Array<{ url: string }> }).citations).toEqual([
      { title: "Good", url: "https://example.com/boj" }
    ]);

    const bundleJson = JSON.stringify(buildLocalExportBundle([rec], [hp]));
    await clearLocalLibrary();
    expect(await listLocalScenarios()).toHaveLength(0);
    expect(await listLocalHorizonPaths()).toHaveLength(0);

    const counts = await importLocalScenariosJson(bundleJson);
    expect(counts.importedScenarios).toBe(1);
    expect(counts.importedHorizonPaths).toBe(1);
    const [restored] = await listLocalScenarios();
    expect([restored.id, restored.savedAt]).toEqual([rec.id, rec.savedAt]);
    // Importing the same backup again adds nothing.
    expect(await importLocalScenariosJson(bundleJson)).toEqual({
      importedScenarios: 0,
      importedHorizonPaths: 0,
      skippedDuplicates: 2,
      skippedNoRoom: 0
    });
    expect((await listLocalScenarios())[0].name).toBe("Exportable Stress");
    expect((await listLocalHorizonPaths())[0].name).toBe("BoJ 1M-1Y Path");

    // Cloud SavedScenarioRecord format compatibility
    const cloudRecordJson = JSON.stringify({
      id: "cloud-1",
      name: "Cloud Archived Scenario",
      tags: ["cloud"],
      notes: "exported",
      created_at: "2026-12-10T00:00:00Z",
      result: makeSampleEnvelope({ pnl: -0.07 }).result,
      analog_events_snapshot: {},
      reproducibility: null
    });
    const parsedCloud = parseImportedScenariosJson(cloudRecordJson);
    expect(parsedCloud.scenarios).toHaveLength(1);
    expect(parsedCloud.scenarios[0].name).toBe("Cloud Archived Scenario");

    const paths = await listLocalHorizonPaths();
    await deleteLocalHorizonPath(paths[0].id);
    expect(await listLocalHorizonPaths()).toHaveLength(0);
  });

  it("rejects malformed or empty JSON imports", () => {
    expect(() => parseImportedScenariosJson("{not json")).toThrow(/Invalid JSON/i);
    expect(() => parseImportedScenariosJson(JSON.stringify({ hello: "world" }))).toThrow(
      /No valid nami scenario/i
    );
  });

  it("fills lists older saves lack, and rejects values that would break a screen", () => {
    const load = (change: (result: Record<string, unknown>) => void) => {
      const envelope = makeSampleEnvelope();
      change(envelope.result as unknown as Record<string, unknown>);
      return parseImportedScenariosJson(JSON.stringify(envelope)).scenarios[0].envelope.result;
    };
    const older = load((r) => {
      delete r.adjustment_history;
      delete (r.portfolio_pnl as Record<string, unknown>).by_ticker_total;
    });
    expect(older.adjustment_history).toEqual([]);
    expect(older.portfolio_pnl.by_ticker_total).toEqual({});
    for (const [key, bad] of [
      ["analogs_selected", "none"],
      ["factor_shocks", [{ factor: "SPY" }]],
      ["portfolio_holdings", { SPY: "half" }],
      ["narrative", 5]
    ] as const) {
      expect(() => load((r) => void (r[key] = bad)), key).toThrow(/No valid nami scenario/i);
    }
  });

  it("never pushes out saved work to make room for an import", async () => {
    await clearLocalLibrary();
    for (let i = 0; i < 99; i += 1) {
      await saveLocalScenario({ name: `Mine ${i}`, envelope: makeSampleEnvelope() });
    }
    const backup = [1, 2, 3].map((day) => ({
      id: `loc_old_${day}`,
      name: `Old ${day}`,
      savedAt: `2026-01-0${day}T00:00:00Z`,
      envelope: makeSampleEnvelope()
    }));
    const counts = await importLocalScenariosJson(JSON.stringify(backup));
    expect([counts.importedScenarios, counts.skippedNoRoom]).toEqual([1, 2]);
    const names = (await listLocalScenarios()).map((s) => s.name);
    expect(names).toHaveLength(100);
    expect(names).toContain("Mine 0");
    expect(names).toContain("Old 3");
    await clearLocalLibrary();
  });

  it("strips unsafe javascript: citation URLs and prototype pollution keys on import", () => {
    const env = makeSampleEnvelope({ pnl: -0.06 });
    env.result.citations = [
      { title: "Malicious", url: "javascript:alert(1)", snippet: null },
      { title: "Valid", url: "https://example.com/report", snippet: null }
    ];
    const maliciousJson = `{"__proto__":{"polluted":true},"format":"nami-local-library","schemaVersion":1,"exportedAt":"2026-12-12T00:00:00Z","scenarios":[{"name":"Safe Check","envelope":${JSON.stringify(env)}}],"horizonPaths":[]}`;
    const parsed = parseImportedScenariosJson(maliciousJson);
    expect(parsed.scenarios).toHaveLength(1);
    expect(parsed.scenarios[0].envelope.result.citations).toEqual([
      { title: "Valid", url: "https://example.com/report", snippet: null }
    ]);
    expect(({} as Record<string, unknown>).polluted).toBeUndefined();
  });

  it("rejects malformed horizon path payloads missing checkpoints or summary", () => {
    const malformed = JSON.stringify({
      format: "nami-local-library",
      schemaVersion: 1,
      exportedAt: "2026-12-12T00:00:00Z",
      scenarios: [],
      horizonPaths: [{ name: "Broken", payload: { demo: true } }]
    });
    expect(() => parseImportedScenariosJson(malformed)).toThrow(/No valid nami scenario/i);
  });
});
