import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MonteCarloStudio } from "./MonteCarloStudio";
import type { MonteCarloResult } from "../monteCarloApi";

const runMcMock = vi.fn();

vi.mock("../monteCarloApi", async () => {
  const actual = await vi.importActual<typeof import("../monteCarloApi")>("../monteCarloApi");
  return {
    ...actual,
    runMonteCarloSimulation: (...args: unknown[]) => runMcMock(...args)
  };
});

function sampleMonteCarloResult(): MonteCarloResult {
  return {
    sampler_version: "nami-mc-v2",
    model: "student_t_factor",
    portfolio_name: "Global Quality",
    reporting_currency: "USD",
    initial_nav: 100_000,
    as_of_date: "2026-12-18",
    horizon_weeks: 52,
    step_weeks: 1,
    num_paths: 5000,
    seed: 42,
    antithetic_used: true,
    rebalance_frequency: "buy_and_hold",
    avg_annualized_turnover: 0,
    avg_total_rebalance_cost_pct: 0,
    stress_regime_occupancy: null,
    initial_conditional_shock_pnl: null,
    distribution: {
      mean_return: 0.082,
      std_dev_return: 0.165,
      skewness: -0.35,
      excess_kurtosis: 1.8,
      p01_return: -0.34,
      p05_return: -0.19,
      p10_return: -0.12,
      p25_return: -0.02,
      p50_return: 0.075,
      p75_return: 0.18,
      p90_return: 0.29,
      p95_return: 0.36,
      p99_return: 0.51,
      cagr_p10: -0.12,
      cagr_p50: 0.075,
      cagr_p90: 0.29,
      terminal_wealth_p05: 81_000,
      terminal_wealth_p10: 88_000,
      terminal_wealth_p50: 107_500,
      terminal_wealth_p90: 129_000,
      terminal_wealth_mean: 108_200,
      var_95_pct: 0.19,
      var_99_pct: 0.34,
      es_95_pct: 0.26,
      es_99_pct: 0.41,
      var_95_reporting: 19_000,
      var_99_reporting: 34_000,
      es_95_reporting: 26_000,
      es_99_reporting: 41_000,
      var_99_mc_se: 0.009,
      es_99_mc_se: 0.012,
      prob_positive_return: 0.684,
      prob_beat_inflation: 0.62,
      prob_beat_benchmark: 0.51,
      prob_depletion: 0,
      median_depletion_week: null
    },
    drawdowns: {
      max_drawdown_median: 0.125,
      max_drawdown_p90: 0.24,
      max_drawdown_p95: 0.295,
      max_drawdown_p99: 0.42,
      prob_drawdown_ge_10pct: 0.62,
      prob_drawdown_ge_20pct: 0.21,
      prob_drawdown_ge_30pct: 0.045,
      prob_drawdown_ge_50pct: 0.002,
      median_max_underwater_weeks: 11
    },
    goal_probabilities: [
      {
        kind: "return",
        target: 0.15,
        label: "+15.0% return",
        prob_reach_at_horizon: 0.312,
        prob_hit_anytime: 0.488,
        median_first_hit_week: 32
      }
    ],
    tail_drivers: [
      {
        ticker: "NVDA",
        initial_weight: 0.4,
        avg_return_in_worst_5pct: -0.42,
        avg_contrib_in_worst_5pct: -0.168,
        share_of_worst_5pct_loss: 0.64,
        avg_contrib_in_worst_1pct: -0.245
      },
      {
        ticker: "MSFT",
        initial_weight: 0.6,
        avg_return_in_worst_5pct: -0.15,
        avg_contrib_in_worst_5pct: -0.09,
        share_of_worst_5pct_loss: 0.36,
        avg_contrib_in_worst_1pct: -0.14
      }
    ],
    systematic_variance_share: 0.78,
    fan_chart: [
      {
        week: 0,
        p05_return: 0,
        p10_return: 0,
        p25_return: 0,
        p50_return: 0,
        p75_return: 0,
        p90_return: 0,
        p95_return: 0,
        p10_wealth: 100_000,
        p50_wealth: 100_000,
        p90_wealth: 100_000
      },
      {
        week: 26,
        p05_return: -0.13,
        p10_return: -0.08,
        p25_return: -0.01,
        p50_return: 0.036,
        p75_return: 0.09,
        p90_return: 0.15,
        p95_return: 0.19,
        p10_wealth: 92_000,
        p50_wealth: 103_600,
        p90_wealth: 115_000
      },
      {
        week: 52,
        p05_return: -0.19,
        p10_return: -0.12,
        p25_return: -0.02,
        p50_return: 0.075,
        p75_return: 0.18,
        p90_return: 0.29,
        p95_return: 0.36,
        p10_wealth: 88_000,
        p50_wealth: 107_500,
        p90_wealth: 129_000
      }
    ],
    histogram: [
      { lower_return: -0.35, upper_return: -0.15, count: 450, probability: 0.09 },
      { lower_return: -0.15, upper_return: 0.0, count: 1100, probability: 0.22 },
      { lower_return: 0.0, upper_return: 0.15, count: 2050, probability: 0.41 },
      { lower_return: 0.15, upper_return: 0.35, count: 1400, probability: 0.28 }
    ],
    comparison: {
      compare_label: "+20% Cash Hedge",
      compare_distribution: {
        mean_return: 0.066,
        std_dev_return: 0.132,
        skewness: -0.31,
        excess_kurtosis: 1.7,
        p01_return: -0.27,
        p05_return: -0.15,
        p10_return: -0.095,
        p25_return: -0.016,
        p50_return: 0.06,
        p75_return: 0.145,
        p90_return: 0.23,
        p95_return: 0.29,
        p99_return: 0.41,
        cagr_p10: -0.095,
        cagr_p50: 0.06,
        cagr_p90: 0.23,
        terminal_wealth_p05: 85_000,
        terminal_wealth_p10: 90_500,
        terminal_wealth_p50: 106_000,
        terminal_wealth_p90: 123_000,
        terminal_wealth_mean: 106_600,
        var_95_pct: 0.15,
        var_99_pct: 0.27,
        es_95_pct: 0.21,
        es_99_pct: 0.33,
        var_95_reporting: 15_000,
        var_99_reporting: 27_000,
        es_95_reporting: 21_000,
        es_99_reporting: 33_000,
        var_99_mc_se: 0.007,
        es_99_mc_se: 0.009,
        prob_positive_return: 0.684,
        prob_beat_inflation: 0.59,
        prob_beat_benchmark: 0.45,
        prob_depletion: 0,
        median_depletion_week: null
      },
      compare_drawdowns: {
        max_drawdown_median: 0.1,
        max_drawdown_p90: 0.19,
        max_drawdown_p95: 0.235,
        max_drawdown_p99: 0.34,
        prob_drawdown_ge_10pct: 0.5,
        prob_drawdown_ge_20pct: 0.12,
        prob_drawdown_ge_30pct: 0.018,
        prob_drawdown_ge_50pct: 0,
        median_max_underwater_weeks: 10
      },
      delta_p50_return: -0.015,
      delta_cagr_p50: -0.015,
      delta_var_95_pct: -0.04,
      delta_es_99_pct: -0.08,
      delta_max_drawdown_p95: -0.06,
      prob_compare_outperforms: 0.316,
      paired_es_99_se: 0.003
    },
    compute_ms: 42,
    warnings: [],
    disclaimer: "Hypothetical stress tool; not a forecast."
  };
}

describe("MonteCarloStudio", () => {
  beforeEach(() => {
    runMcMock.mockReset();
  });
  afterEach(() => {
    cleanup();
  });

  it("runs a $0 Monte Carlo simulation, renders fan chart, histogram, CRN comparison, and tail drivers", async () => {
    runMcMock.mockResolvedValueOnce(sampleMonteCarloResult());

    render(
      <MonteCarloStudio
        samplePortfolioKey="msci_world"
        baseHoldings={{ NVDA: 0.4, MSFT: 0.6 }}
        activeBookLabel="Global Quality"
        currency="USD"
        initialNav={100_000}
        isAdmin
      />
    );

    fireEvent.click(screen.getByRole("button", { name: /1Y vs \+20% Cash Hedge \(CRN\)/i }));

    await waitFor(() => {
      expect(screen.getByText(/Paired CRN Comparison/i)).toBeInTheDocument();
    });

    expect(runMcMock).toHaveBeenCalledTimes(1);
    const req = runMcMock.mock.calls[0][0];
    expect(req.model).toBe("student_t_factor");
    expect(req.horizon_weeks).toBe(52);
    expect(req.compare_portfolio_holdings.CASH).toBeCloseTo(0.2, 6);
    expect(screen.getByRole("group", { name: "Monte Carlo fan chart" })).toBeInTheDocument();
    expect(screen.getByRole("img", { name: "Terminal return distribution histogram" })).toBeInTheDocument();
    expect(screen.getByText("NVDA")).toBeInTheDocument();
    expect(screen.getByText(/ES99 reduced by 8\.00pp/i)).toBeInTheDocument();
  });

  it("caps visitor path choices to 10,000 and forwards curated sample book key only", async () => {
    runMcMock.mockResolvedValueOnce(sampleMonteCarloResult());

    render(
      <MonteCarloStudio
        samplePortfolioKey="us_tech_growth"
        activeBookLabel="US Tech Growth"
        currency="USD"
        isAdmin={false}
      />
    );

    const pathSelect = screen.getByLabelText("Number of simulated paths") as HTMLSelectElement;
    const values = Array.from(pathSelect.options).map((o) => Number(o.value));
    expect(Math.max(...values)).toBe(10000);

    fireEvent.click(screen.getByRole("button", { name: /Run Monte Carlo \(\$0\)/i }));
    await waitFor(() => expect(runMcMock).toHaveBeenCalledTimes(1));
    const req = runMcMock.mock.calls[0][0];
    expect(req.portfolio_key).toBe("us_tech_growth");
    expect(req.portfolio_holdings).toBeUndefined();
  });
});
