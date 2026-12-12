import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import OptimizePortfolioBody from "./OptimizePortfolioBody";
import type { PortfolioOptimizeResponse } from "../types";

const MOCK_RESPONSE: PortfolioOptimizeResponse = {
  portfolio_name: "Personal Core",
  as_of: "2026-12-12",
  goal: "stress_hardened",
  book_mode: "long_only",
  benchmark_ticker: "SPY",
  portfolio_nav: 250000,
  feasible: true,
  solver_status: "optimal",
  solver_iterations: 42,
  warnings: [],
  constraint_diagnostics: [],
  current: {
    holdings: { AAPL: 0.6, MSFT: 0.4 },
    annualized_vol: 0.245,
    factor_vol: 0.21,
    specific_vol: 0.126,
    factor_risk_share: 0.735,
    expected_return_annual: 0.12,
    sharpe_ratio: 0.49,
    tracking_error: 0.085,
    diversification_ratio: 1.09,
    effective_n_weights: 1.92,
    effective_n_risk: 1.84,
    gross_exposure: 1.0,
    net_exposure: 1.0,
    worst_stress_pnl: -0.22,
    worst_stress_name: "AI Capex Unwind",
    cvar_stress_pnl: -0.19,
    factor_exposures: { SPY: 1.22, XLK: 0.55 },
    factor_risk_by_group: { market: 0.52, sector: 0.21, style: 0.01, macro: 0.0, specific: 0.26 },
    risk_contribution_by_ticker: { AAPL: 0.62, MSFT: 0.38 }
  },
  optimized: {
    holdings: { AAPL: 0.35, MSFT: 0.25, GLD: 0.25, CASH: 0.15 },
    annualized_vol: 0.142,
    factor_vol: 0.12,
    specific_vol: 0.075,
    factor_risk_share: 0.71,
    expected_return_annual: 0.09,
    sharpe_ratio: 0.63,
    tracking_error: 0.105,
    diversification_ratio: 1.48,
    effective_n_weights: 3.64,
    effective_n_risk: 2.95,
    gross_exposure: 1.0,
    net_exposure: 1.0,
    worst_stress_pnl: -0.105,
    worst_stress_name: "AI Capex Unwind",
    cvar_stress_pnl: -0.09,
    factor_exposures: { SPY: 0.72, XLK: 0.31, GLD: 0.24 },
    factor_risk_by_group: { market: 0.45, sector: 0.15, style: 0.01, macro: 0.1, specific: 0.29 },
    risk_contribution_by_ticker: { AAPL: 0.45, MSFT: 0.32, GLD: 0.23 }
  },
  trades: [
    {
      ticker: "AAPL",
      current_weight: 0.6,
      optimized_weight: 0.35,
      delta_weight: -0.25,
      current_risk_share: 0.62,
      optimized_risk_share: 0.45,
      marginal_risk: 0.18,
      implied_return_annual: 0.12,
      notional_delta_usd: -62500,
      action: "sell",
      is_candidate: false
    },
    {
      ticker: "GLD",
      current_weight: 0.0,
      optimized_weight: 0.25,
      delta_weight: 0.25,
      current_risk_share: 0.0,
      optimized_risk_share: 0.23,
      marginal_risk: 0.13,
      implied_return_annual: 0.06,
      notional_delta_usd: 62500,
      action: "add_hedge",
      is_candidate: true
    }
  ],
  turnover_one_way: 0.4,
  estimated_cost_bps: 4.0,
  estimated_cost_usd: 100.0,
  stress_comparison: [
    {
      key: "ai_capex_unwind",
      name: "AI Capex Unwind",
      current_pnl: -0.22,
      optimized_pnl: -0.105,
      delta_pnl: 0.115,
      is_custom: false
    }
  ],
  frontier: [
    {
      label: "Current",
      turnover: 0.0,
      annualized_vol: 0.245,
      expected_return_annual: 0.12,
      worst_stress_pnl: -0.22,
      tracking_error: 0.085,
      holdings: { AAPL: 0.6, MSFT: 0.4 }
    },
    {
      label: "20% TO",
      turnover: 0.2,
      annualized_vol: 0.185,
      expected_return_annual: 0.105,
      worst_stress_pnl: -0.155,
      tracking_error: 0.095,
      holdings: { AAPL: 0.48, MSFT: 0.32, GLD: 0.12, CASH: 0.08 }
    },
    {
      label: "Optimal",
      turnover: 0.4,
      annualized_vol: 0.142,
      expected_return_annual: 0.09,
      worst_stress_pnl: -0.105,
      tracking_error: 0.105,
      holdings: { AAPL: 0.35, MSFT: 0.25, GLD: 0.25, CASH: 0.15 }
    }
  ],
  disclaimer: "Hypothetical stress tool; not investment advice."
};

afterEach(() => {
  vi.restoreAllMocks();
});

describe("OptimizePortfolioBody", () => {
  it("optimizes a portfolio, live-syncs frontier selections, keeps USD NAV honest under JPY display, and saves as new portfolio", async () => {
    const requestBodies: Array<{ url: string; body: Record<string, unknown> }> = [];
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = String(input);
      if (init?.body && typeof init.body === "string") {
        requestBodies.push({ url, body: JSON.parse(init.body) as Record<string, unknown> });
      }
      if (url.includes("/api/portfolios/optimize-stream")) {
        return new Response(JSON.stringify(MOCK_RESPONSE), {
          status: 200,
          headers: { "Content-Type": "application/json" }
        });
      }
      if (url === "/api/portfolios") {
        return new Response(
          JSON.stringify({
            id: "pf-opt-1",
            name: "Personal Core (stress hardened)",
            description: "Optimized",
            created_at: "2026-12-12T00:00:00Z",
            updated_at: "2026-12-12T00:00:00Z",
            holdings_mode: "weights",
            holdings: MOCK_RESPONSE.optimized.holdings,
            position_quantities: null,
            benchmark: "SPY",
            default_nav: 250000,
            reporting_currency: "USD",
            tags: ["optimized"],
            is_default: false
          }),
          { status: 201, headers: { "Content-Type": "application/json" } }
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    const onApply = vi.fn();
    const onChanged = vi.fn();

    render(
      <OptimizePortfolioBody
        bookName="Personal Core"
        benchmark="SPY"
        savedPortfolioId="pf-1"
        portfolioKey={null}
        isCustomBook={false}
        unavailableReason={null}
        factorMeta={{}}
        navUsd={250000}
        fxScale={150}
        currency="JPY"
        onApplyOptimizedHoldings={onApply}
        onPortfoliosChanged={onChanged}
      />
    );

    expect(screen.getByRole("radio", { name: /Stress-hardened/i })).toHaveAttribute(
      "aria-checked",
      "true"
    );
    expect(screen.getByRole("radio", { name: /Risk parity/i })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Optimize portfolio/i }));

    await waitFor(() => {
      expect(screen.getByText(/Optimal solution found for Personal Core/i)).toBeInTheDocument();
    });
    expect(
      screen.getByRole("group", { name: /Risk versus turnover frontier curve/i })
    ).toBeInTheDocument();
    expect(screen.getByText("Add hedge")).toBeInTheDocument();
    expect(screen.getByText("AI Capex Unwind")).toBeInTheDocument();
    expect(screen.getByText(/Key factor exposure shifts/i)).toBeInTheDocument();

    // Verify USD NAV was sent unscaled even though display currency is JPY (fxScale=150).
    const optReq = requestBodies.find((r) => r.url.includes("/api/portfolios/optimize-stream"));
    expect(optReq?.body.portfolio_nav).toBe(250000);

    fireEvent.click(screen.getByRole("button", { name: /Current: turnover/i }));
    expect(screen.queryByText("AI Capex Unwind")).not.toBeInTheDocument();
    expect(screen.queryByText(/Key factor exposure shifts/i)).not.toBeInTheDocument();

    // Clicking an intermediate frontier point live-syncs the preview badge, KPIs, and Custom editor payload.
    fireEvent.click(screen.getByRole("button", { name: /20% TO:/i }));
    expect(screen.getByText(/Previewing: 20% TO/i)).toBeInTheDocument();
    expect(screen.queryByText("AI Capex Unwind")).not.toBeInTheDocument();
    expect(screen.queryByText(/Key factor exposure shifts/i)).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Load into Custom editor/i }));
    expect(onApply).toHaveBeenCalledWith(
      MOCK_RESPONSE.frontier[1].holdings,
      "Personal Core (20% TO)",
      "SPY"
    );

    // Reset back to Optimal and save as portfolio (still sending unscaled USD default_nav).
    fireEvent.click(screen.getByRole("button", { name: "Optimal" }));
    expect(screen.queryByText(/Previewing:/i)).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Save as portfolio/i }));
    await waitFor(() => {
      expect(screen.getByText(/Saved "Personal Core \(stress hardened\)"/i)).toBeInTheDocument();
    });
    const saveReq = requestBodies.find((r) => r.url === "/api/portfolios");
    expect(saveReq?.body.default_nav).toBe(250000);
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    fireEvent.click(screen.getByRole("radio", { name: /Risk parity/i }));
    expect(screen.queryByRole("button", { name: /Save as portfolio/i })).toBeNull();
    expect(screen.getByText(/Inputs changed/)).toBeInTheDocument();
  });
});
