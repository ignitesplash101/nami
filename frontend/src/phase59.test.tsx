import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "./i18n";
import { CompareArea } from "./panels/CompareArea";
import { HorizonsArea } from "./panels/HorizonsArea";
import { LocalLibraryPanel } from "./panels/LocalLibraryPanel";
import { HorizonTrajectoryChart } from "./results/HorizonTrajectoryChart";
import { ResultsPanel } from "./results/ResultsPanel";
import { clearLocalLibrary, saveLocalScenario } from "./localLibrary";
import type {
  FactorMetadataMap,
  HorizonPathResponse,
  ScenarioResult,
  ScenarioRunResponse
} from "./types";

const apiMocks = vi.hoisted(() => ({
  completeHorizonPath: vi.fn(),
  runHorizonPathStream: vi.fn()
}));

vi.mock("./api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./api")>();
  return {
    ...actual,
    completeHorizonPath: apiMocks.completeHorizonPath,
    runHorizonPathStream: apiMocks.runHorizonPathStream
  };
});

const FACTOR_META: FactorMetadataMap = {
  SPY: {
    key: "SPY",
    ticker: "SPY",
    group: "market",
    short_label: "US large-cap",
    display_name: "US large-cap",
    description: "US large-cap",
    unit: "simple_return"
  },
  EWJ: {
    key: "EWJ",
    ticker: "EWJ",
    group: "market",
    short_label: "Japan equities",
    display_name: "Japan equities",
    description: "Japan equities",
    unit: "simple_return"
  },
  TNX: {
    key: "TNX",
    ticker: "^TNX",
    group: "macro",
    short_label: "US 10Y yield",
    display_name: "US 10Y yield",
    description: "US 10Y yield",
    unit: "yield_change"
  },
  USDJPY: {
    key: "USDJPY",
    ticker: "JPY=X",
    group: "macro",
    short_label: "USD/JPY",
    display_name: "USD/JPY FX",
    description: "USD/JPY FX",
    unit: "log_return"
  },
  VIX: {
    key: "VIX",
    ticker: "^VIX",
    group: "macro",
    short_label: "VIX",
    display_name: "Equity vol",
    description: "Equity vol",
    unit: "log_return"
  }
};

function sampleScenarioResult(text: string, pnl: number, usdjpy: number): ScenarioResult {
  return {
    scenario_text: text,
    portfolio_name: "Japan Large-Cap",
    portfolio_key: "japan_equity",
    portfolio_holdings: { "7203.T": 0.6, "6758.T": 0.4 },
    market_date: "2026-12-10",
    analogs_selected: [{ event_id: "yen-carry-unwind-2024", why_relevant: "Carry unwind analog" }],
    narrative: "Test macro narrative.",
    selected_event_ids: ["yen-carry-unwind-2024"],
    factor_envelope: {},
    factor_shocks: [
      { factor: "USDJPY", shock: usdjpy, reasoning: "Yen surge" },
      { factor: "VIX", shock: 0.35, reasoning: "Vol jump" }
    ],
    periphery_shocks: [],
    portfolio_pnl: {
      total_pnl: pnl,
      by_factor_naive: { USDJPY: pnl * 0.7, VIX: pnl * 0.3 },
      by_factor_conditional_shapley: { USDJPY: pnl * 0.7, VIX: pnl * 0.3 },
      by_factor_conditional_shapley_explicit: { USDJPY: pnl * 0.7, VIX: pnl * 0.3 },
      by_factor_conditional_shapley_grouped: { macro: pnl },
      by_ticker_factor: { "7203.T": pnl * 0.6, "6758.T": pnl * 0.4 },
      by_ticker_periphery: {},
      by_ticker_total: { "7203.T": pnl * 0.6, "6758.T": pnl * 0.4 }
    },
    narrative_shapley: null,
    adjustment_history: [],
    requested_as_of_date: null,
    narrative_mode: "grounded",
    citations: []
  };
}

function sampleHorizonResponse(): HorizonPathResponse {
  return {
    portfolio_name: "Japan Large-Cap",
    portfolio_key: "japan_equity",
    portfolio_holdings: { "7203.T": 0.6, "6758.T": 0.4 },
    as_of: "2026-12-10",
    weight_mode: "buy_and_hold",
    is_dollar_neutral: false,
    benchmark_ticker: "EWJ",
    scenario_text: "BoJ surprise tightening",
    narrative: "Acute carry unwind at 1M followed by earnings drag at 3M and partial recovery at 1Y.",
    macro_assumptions: ["BoJ hikes +50 bps", "USD/JPY drops -8% at 1M"],
    citations: [],
    checkpoints: [
      {
        label: "1M",
        horizon_weeks: 4,
        dt_weeks: 4,
        macro_anchors: { USDJPY: -0.08, TNX: 0.004, VIX: 0.5 },
        overrides: { EWJ: -0.07 },
        periphery_shocks: {},
        completed_shocks: { USDJPY: -0.08, TNX: 0.004, VIX: 0.5, EWJ: -0.07, SPY: -0.04 },
        implied_shocks: { SPY: -0.04 },
        macro_only_completed_shocks: { USDJPY: -0.08, TNX: 0.004, VIX: 0.5, EWJ: -0.05, SPY: -0.04 },
        leg_shocks: { USDJPY: -0.08, TNX: 0.004, VIX: 0.5, EWJ: -0.07, SPY: -0.04 },
        cumulative_pnl: -0.095,
        leg_pnl: -0.095,
        linear_cumulative_pnl: -0.095,
        limited_liability_floor_delta: 0,
        macro_implied_cumulative_pnl: -0.075,
        override_delta_cumulative_pnl: -0.02,
        periphery_cumulative_pnl: 0,
        macro_implied_leg_pnl: -0.075,
        override_delta_leg_pnl: -0.02,
        periphery_leg_pnl: 0,
        benchmark_cumulative_pnl: -0.07,
        active_return: -0.025,
        drawdown_from_peak: -0.095,
        idio_band_1sigma: 0.018,
        idio_vol_method: "empirical_portfolio_residuals",
        by_factor_cumulative: { USDJPY: -0.05, EWJ: -0.03, TNX: -0.015 },
        by_factor_leg: { USDJPY: -0.05, EWJ: -0.03, TNX: -0.015 },
        by_group_cumulative: { macro: -0.065, market: -0.03 },
        by_group_leg: { macro: -0.065, market: -0.03 },
        by_ticker_cumulative_pnl: { "7203.T": -0.06, "6758.T": -0.035 },
        by_ticker_cumulative_return: { "7203.T": -0.1, "6758.T": -0.0875 },
        by_ticker_notional: { "7203.T": 0.54, "6758.T": 0.365 },
        cumulative_plausibility: {
          mahalanobis_distance: 2.3,
          dof: 4,
          chi2_tail_prob: 0.14,
          student_t_tail_prob: 0.19,
          plausibility_band: "stressed",
          variance_model: "congruence_ar1_vix",
          tensioned_shocks: []
        },
        leg_plausibility: {
          mahalanobis_distance: 2.3,
          dof: 4,
          chi2_tail_prob: 0.14,
          student_t_tail_prob: 0.19,
          plausibility_band: "stressed",
          variance_model: "congruence_ar1_vix",
          tensioned_shocks: []
        },
        rolling_envelope_breaches: [],
        narrative_note: "Acute carry liquidation."
      },
      {
        label: "1Y",
        horizon_weeks: 52,
        dt_weeks: 48,
        macro_anchors: { USDJPY: -0.06, TNX: 0.005, VIX: 0.08 },
        overrides: {},
        periphery_shocks: {},
        completed_shocks: { USDJPY: -0.06, TNX: 0.005, VIX: 0.08, EWJ: -0.04, SPY: -0.02 },
        implied_shocks: { EWJ: -0.04, SPY: -0.02 },
        macro_only_completed_shocks: { USDJPY: -0.06, TNX: 0.005, VIX: 0.08, EWJ: -0.04, SPY: -0.02 },
        leg_shocks: { USDJPY: 0.02, TNX: 0.001, VIX: -0.42, EWJ: 0.03, SPY: 0.02 },
        cumulative_pnl: -0.042,
        leg_pnl: 0.053,
        linear_cumulative_pnl: -0.042,
        limited_liability_floor_delta: 0,
        macro_implied_cumulative_pnl: -0.038,
        override_delta_cumulative_pnl: -0.004,
        periphery_cumulative_pnl: 0,
        macro_implied_leg_pnl: 0.037,
        override_delta_leg_pnl: 0.016,
        periphery_leg_pnl: 0,
        benchmark_cumulative_pnl: -0.035,
        active_return: -0.007,
        drawdown_from_peak: -0.042,
        idio_band_1sigma: 0.054,
        idio_vol_method: "empirical_portfolio_residuals",
        by_factor_cumulative: { USDJPY: -0.024, EWJ: -0.01, TNX: -0.008 },
        by_factor_leg: { USDJPY: 0.026, EWJ: 0.02, TNX: 0.007 },
        by_group_cumulative: { macro: -0.032, market: -0.01 },
        by_group_leg: { macro: 0.033, market: 0.02 },
        by_ticker_cumulative_pnl: { "7203.T": -0.026, "6758.T": -0.016 },
        by_ticker_cumulative_return: { "7203.T": -0.043, "6758.T": -0.04 },
        by_ticker_notional: { "7203.T": 0.574, "6758.T": 0.384 },
        cumulative_plausibility: {
          mahalanobis_distance: 1.4,
          dof: 3,
          chi2_tail_prob: 0.42,
          student_t_tail_prob: 0.48,
          plausibility_band: "typical",
          variance_model: "congruence_ar1_vix",
          tensioned_shocks: []
        },
        leg_plausibility: {
          mahalanobis_distance: 1.1,
          dof: 3,
          chi2_tail_prob: 0.58,
          student_t_tail_prob: 0.61,
          plausibility_band: "typical",
          variance_model: "conditional_ar1_vix",
          tensioned_shocks: []
        },
        rolling_envelope_breaches: [],
        narrative_note: "Vol mean-reversion."
      }
    ],
    holdings_trajectory: [
      {
        ticker: "7203.T",
        initial_weight: 0.6,
        cumulative_pnls: [-0.06, -0.026],
        cumulative_returns: [-0.1, -0.043],
        max_drawdown: -0.1,
        trough_horizon: "1M",
        terminal_pnl: -0.026,
        terminal_return: -0.043
      }
    ],
    summary: {
      trough_pnl: -0.095,
      trough_drawdown: -0.095,
      trough_horizon: "1M",
      terminal_pnl: -0.042,
      terminal_active_return: -0.007,
      peak_driver_factor: "USDJPY",
      peak_driver_pnl: -0.024,
      any_limited_liability_floor: false,
      n_horizons: 2
    },
    rolling_envelopes: {},
    diagnostics: [],
    shrinkage_delta: 0.14,
    source_mode: "sandbox",
    language: "en",
    cache_key: null,
    disclaimer: "Educational tool only."
  };
}

describe("Phase 59: Multi-Horizon Studio & Browser Local Library", () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    await clearLocalLibrary();
  });

  it("renders HorizonTrajectoryChart SVG with origin, checkpoints, and ±1σ fan", () => {
    const path = sampleHorizonResponse();
    const { container } = render(
      <LanguageProvider>
        <HorizonTrajectoryChart path={path} nav={100_000} currency="USD" showDollars={false} />
      </LanguageProvider>
    );
    expect(container.querySelector("svg.horizon-svg")).toBeInTheDocument();
    expect(screen.getByText("1M")).toBeInTheDocument();
    expect(screen.getByText("1Y")).toBeInTheDocument();
    expect(screen.getByText("Now")).toBeInTheDocument();
  });

  it("runs a $0 LLM Macro Sandbox preset and recalculates after editing a bps cell", async () => {
    const mockResp = sampleHorizonResponse();
    apiMocks.completeHorizonPath.mockResolvedValue(mockResp);

    render(
      <LanguageProvider>
        <HorizonsArea
          portfolioKey="japan_equity"
          portfolioName="Japan Large-Cap"
          isCustomBook={false}
          customHoldings={{}}
          isAdmin={false}
          scenarios={[]}
          factorMeta={FACTOR_META}
          nav={100_000}
          currency="USD"
          localScenarios={[]}
          runHistory={[]}
        />
      </LanguageProvider>
    );

    fireEvent.click(screen.getByRole("radio", { name: /Macro Presets/i }));
    fireEvent.click(screen.getAllByRole("button", { name: /Run trajectory/i })[0]);

    await waitFor(() => {
      expect(apiMocks.completeHorizonPath).toHaveBeenCalledTimes(1);
    });
    expect(await screen.findByText("-9.50%")).toBeInTheDocument();

    // Edit TNX 1M input (expressed in bps, e.g. 40 -> 80 bps = +0.008)
    const tnxInput = screen.getByLabelText("TNX 1M");
    fireEvent.change(tnxInput, { target: { value: "80" } });

    const recalcBtn = screen.getByRole("button", { name: /Recalculate/i });
    expect(recalcBtn).not.toBeDisabled();
    fireEvent.click(recalcBtn);

    await waitFor(() => {
      expect(apiMocks.completeHorizonPath).toHaveBeenCalledTimes(2);
    });
    const secondPayload = apiMocks.completeHorizonPath.mock.calls[1][0];
    expect(secondPayload.checkpoints[0].macro_anchors.TNX).toBeCloseTo(0.008, 6);

    // Flipping Buy & hold -> Rebalanced while a trajectory is displayed auto-recalculates ($0 LLM)
    fireEvent.click(screen.getByRole("radio", { name: /Rebalanced/i }));
    await waitFor(() => {
      expect(apiMocks.completeHorizonPath).toHaveBeenCalledTimes(3);
    });
    expect(apiMocks.completeHorizonPath.mock.calls[2][0].weight_mode).toBe("rebalanced");
  });

  function horizons(props: Partial<Parameters<typeof HorizonsArea>[0]> = {}) {
    return (
      <LanguageProvider>
        <HorizonsArea
          portfolioKey="japan_equity"
          portfolioName="Japan Large-Cap"
          isCustomBook={false}
          customHoldings={{}}
          isAdmin={false}
          scenarios={[]}
          factorMeta={FACTOR_META}
          nav={100_000}
          currency="USD"
          localScenarios={[]}
          runHistory={[]}
          {...props}
        />
      </LanguageProvider>
    );
  }

  it("accepts a negative yield move typed one character at a time", () => {
    render(horizons({ initialPath: sampleHorizonResponse() }));
    const input = screen.getByLabelText<HTMLInputElement>("TNX 1M");
    fireEvent.change(input, { target: { value: "" } });
    fireEvent.change(input, { target: { value: "-2" } });
    fireEvent.change(input, { target: { value: "-25" } });
    expect(input.value).toBe("-25");
  });

  it("lets the next run start after a portfolio change stops the current one", async () => {
    apiMocks.completeHorizonPath.mockReturnValue(new Promise(() => {}));
    const view = render(horizons());
    fireEvent.click(screen.getByRole("radio", { name: /Macro Presets/i }));
    const run = () => screen.getAllByRole("button", { name: /Run trajectory/i })[0];
    fireEvent.click(run());
    expect(screen.getByRole("button", { name: /Cancel/i })).toBeInTheDocument();

    view.rerender(horizons({ portfolioKey: "global_60_40" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: /Cancel/i })).toBeNull());
    expect(run()).toBeEnabled();
  });

  it("retries a failed recalculation with the edited numbers", async () => {
    apiMocks.completeHorizonPath
      .mockRejectedValueOnce(new Error("Service unavailable"))
      .mockResolvedValue(sampleHorizonResponse());
    render(horizons({ initialPath: sampleHorizonResponse() }));
    fireEvent.change(screen.getByLabelText("TNX 1M"), { target: { value: "80" } });
    fireEvent.click(screen.getByRole("button", { name: /Recalculate/i }));
    fireEvent.click(await screen.findByRole("button", { name: /Retry/i }));
    await waitFor(() => expect(apiMocks.completeHorizonPath).toHaveBeenCalledTimes(2));
    const retried = apiMocks.completeHorizonPath.mock.calls[1][0];
    expect(retried.checkpoints[0].macro_anchors.TNX).toBeCloseTo(0.008, 6);
  });

  it("values a saved path for another book on that book's own money", () => {
    const path = { ...sampleHorizonResponse(), portfolio_nav: 2_000_000, reporting_currency: "JPY" };
    const { container } = render(horizons({ portfolioKey: "global_60_40", initialPath: path }));
    expect(container.textContent).toContain("¥1,916,000");
    expect(container.textContent).not.toContain("$95,800");
  });

  it("CompareArea immediately compares 2 browser-saved scenarios even with empty session history", async () => {
    const s1 = await saveLocalScenario({
      name: "Saved Scenario One",
      envelope: {
        result: sampleScenarioResult("BoJ tightening", -0.09, -0.07),
        analog_events: {},
        cache_key: null,
        reproducibility: null
      }
    });
    const s2 = await saveLocalScenario({
      name: "Saved Scenario Two",
      envelope: {
        result: sampleScenarioResult("US recession", -0.14, -0.09),
        analog_events: {},
        cache_key: null,
        reproducibility: null
      }
    });
    render(
      <LanguageProvider>
        <CompareArea
          history={[]}
          localScenarios={[s1, s2]}
          factorMeta={FACTOR_META}
          nav={100_000}
          currency="USD"
          onOpenEnvelope={vi.fn()}
        />
      </LanguageProvider>
    );
    expect(screen.getByRole("button", { name: /Swap A/i })).toBeInTheDocument();
    expect(screen.getByText(/Factor attribution comparison/i)).toBeInTheDocument();
  });

  it("selects 2 browser-saved scenarios in LocalLibraryPanel and routes them into Horizons merge", async () => {
    const s1 = await saveLocalScenario({
      name: "Acute Yen Unwind",
      tags: ["boj"],
      envelope: {
        result: sampleScenarioResult("BoJ surprise hike", -0.08, -0.07),
        analog_events: {},
        cache_key: "sk_1",
        reproducibility: null
      }
    });
    const s2 = await saveLocalScenario({
      name: "US Inflation Reflation",
      tags: ["rates"],
      envelope: {
        result: sampleScenarioResult("Sticky US CPI", -0.05, 0.04),
        analog_events: {},
        cache_key: "sk_2",
        reproducibility: null
      }
    });

    const onMerge = vi.fn();
    render(
      <LanguageProvider>
        <LocalLibraryPanel
          scenarios={[s1, s2]}
          horizonPaths={[]}
          onChanged={vi.fn()}
          onOpenScenario={vi.fn()}
          onOpenHorizonPath={vi.fn()}
          onMergeIntoHorizons={onMerge}
        />
      </LanguageProvider>
    );

    expect(screen.getByText("Acute Yen Unwind")).toBeInTheDocument();
    expect(screen.getByText("US Inflation Reflation")).toBeInTheDocument();

    const boxes = screen.getAllByRole("checkbox");
    fireEvent.click(boxes[0]);
    fireEvent.click(boxes[1]);

    const mergeBtn = screen.getByRole("button", { name: /Merge into Horizons/i });
    fireEvent.click(mergeBtn);
    expect(onMerge).toHaveBeenCalledTimes(1);
    expect(onMerge.mock.calls[0][0]).toHaveLength(2);
  });

  it("renders Save to browser button in ResultsPanel for visitors (canSave=false)", async () => {
    const onSaveLocal = vi.fn().mockResolvedValue(undefined);
    const env: ScenarioRunResponse = {
      result: sampleScenarioResult("BoJ surprise hike", -0.08, -0.07),
      analog_events: {},
      cache_key: null,
      reproducibility: null
    };
    render(
      <LanguageProvider>
        <ResultsPanel
          envelope={env}
          factorMeta={FACTOR_META}
          displayMode="pct"
          setDisplayMode={vi.fn()}
          navInput="100000"
          setNavInput={vi.fn()}
          valuationSort={{ key: "delta", dir: "asc" }}
          setValuationSort={vi.fn()}
          canDecompose={false}
          isDecomposing={false}
          decomposeProgress={null}
          onDecompose={vi.fn()}
          onOpenMethodology={vi.fn()}
          canSave={false}
          onSave={vi.fn()}
          onSaveLocal={onSaveLocal}
        />
      </LanguageProvider>
    );

    const saveLocalBtn = screen.getByRole("button", { name: "Save to browser" });
    expect(saveLocalBtn).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Save scenario" })).toBeNull();
    fireEvent.click(saveLocalBtn);
    await waitFor(() => {
      expect(onSaveLocal).toHaveBeenCalledTimes(1);
    });
  });
});
