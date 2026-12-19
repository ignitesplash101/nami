import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
  cleanup();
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

  it("blocks save and CSV export on proven infeasible runs, shows min required turnover, and disables infeasible frontier points", async () => {
    const infeasibleResp = {
      ...MOCK_RESPONSE,
      portfolio_name: "Concentrated Test",
      portfolio_id: "pf-2",
      feasible: false,
      solver_status: "proven_infeasible",
      feasibility_status: "proven_infeasible",
      trade_ready: false,
      is_relaxed_illustration: true,
      min_required_turnover: 0.12,
      conflicting_constraints: [
        "max_weight <= 25.00% requires at least 12.00% one-way turnover, exceeding max_turnover 10.00%."
      ],
      requested_constraints: {
        max_weight: 0.25,
        max_turnover: 0.10,
        min_position_weight: 0.0,
        transaction_cost_bps: 10,
        net_exposure_target: 1.0,
        default_max_weight_applied: false,
        default_min_weight_applied: true,
        turnover_definition: "0.5 * sum(|w - w0|)"
      },
      effective_constraints: {
        max_weight: 0.25,
        max_turnover: 0.10,
        min_position_weight: 0.0,
        transaction_cost_bps: 10,
        net_exposure_target: 1.0,
        default_max_weight_applied: false,
        default_min_weight_applied: true,
        turnover_definition: "0.5 * sum(|w - w0|)"
      },
      frontier: [
        {
          ...MOCK_RESPONSE.frontier[0],
          feasible: false,
          eligible: false,
          infeasibility_reason: "Starting portfolio exceeds 25% cap"
        },
        {
          ...MOCK_RESPONSE.frontier[1],
          label: "10% TO",
          turnover: 0.12,
          feasible: false,
          eligible: false,
          infeasibility_reason: "Exceeds 10% turnover cap"
        }
      ]
    };

    vi.spyOn(globalThis, "fetch").mockImplementation(async () =>
      new Response(JSON.stringify(infeasibleResp), {
        status: 200,
        headers: { "Content-Type": "application/json" }
      })
    );

    render(
      <OptimizePortfolioBody
        bookName="Concentrated Test"
        benchmark="SPY"
        savedPortfolioId="pf-2"
        portfolioKey={null}
        isCustomBook={false}
        unavailableReason={null}
        factorMeta={{}}
      />
    );

    // 10% turnover preset is directly available
    expect(screen.getByRole("button", { name: "10%" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "10%" }));
    fireEvent.click(screen.getByRole("button", { name: /Optimize portfolio/i }));

    await waitFor(() => {
      expect(screen.getByText(/\[BLOCKED · PROVEN INFEASIBLE\]/i)).toBeInTheDocument();
    });
    expect(
      screen.getByText(/The 25\.0% single-name limit requires at least 12\.00% one-way turnover \(gap: \+2\.00 pp above the 10\.00% cap\)/i)
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Save as portfolio/i })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Hypothetical rebalance CSV/i })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Diagnostic report \(JSON\)/i })).toBeEnabled();
    const blockedNode = screen.getByRole("button", { name: /10% TO \(infeasible/i });
    expect(blockedNode).toHaveAttribute("aria-disabled", "true");

    // Clicking the manual adjustment button updates turnover cap WITHOUT auto-running
    const fixBtn = screen.getByRole("button", { name: /Set turnover cap to 12\.00%/i });
    fireEvent.click(fixBtn);
    expect(screen.getByText(/Inputs changed\. Optimize again/i)).toBeInTheDocument();
  });

  it("clears stale success results and trade controls after a failed rerun, and distinguishes valid continuous vs blocked rounded plans", async () => {
    let callCount = 0;
    const roundedBlockedResp: PortfolioOptimizeResponse = {
      ...MOCK_RESPONSE,
      portfolio_name: "Rounding Check",
      portfolio_id: "pf-3",
      feasible: true,
      solver_status: "optimal",
      feasibility_status: "rounded_plan_infeasible",
      trade_ready: false,
      is_relaxed_illustration: false,
      turnover_one_way: 0.10,
      requested_constraints: {
        max_weight: 0.50,
        max_turnover: 0.10,
        min_position_weight: 0.0,
        transaction_cost_bps: 0,
        net_exposure_target: 1.0,
        default_max_weight_applied: false,
        default_min_weight_applied: false,
        turnover_definition: "0.5 * sum(|w - w0|)"
      },
      executable_plan: {
        reporting_currency: "USD",
        rounding_mode: "integer",
        current_nav_reporting: 1000,
        target_nav_after_costs_reporting: 1000,
        total_buy_reporting: 80,
        total_sell_reporting: 120,
        estimated_trading_cost_reporting: 0,
        residual_cash_reporting: 40,
        post_rounding_vol: 0.15,
        post_rounding_worst_stress: -0.11,
        trade_count: 2,
        rows: [],
        household_notes: [],
        rounded_feasible: false,
        rounded_turnover_one_way: 0.12,
        rounding_diagnostics: [
          {
            constraint: "max_turnover",
            status: "violated",
            target: "<= 10.00%",
            achieved: "12.0000%",
            message: "Rounded share plan one-way turnover 12.0000% exceeds requested turnover cap 10.00%."
          }
        ],
        account_funding_checks: [],
        proxy_mappings: []
      }
    };

    vi.spyOn(globalThis, "fetch").mockImplementation(async () => {
      callCount += 1;
      if (callCount === 1) {
        return new Response(
          JSON.stringify({ ...MOCK_RESPONSE, portfolio_name: "Rounding Check", portfolio_id: "pf-3" }),
          {
            status: 200,
            headers: { "Content-Type": "application/json" }
          }
        );
      }
      if (callCount === 2) {
        return new Response(JSON.stringify({ detail: "Invalid turnover cap parameter." }), {
          status: 422,
          headers: { "Content-Type": "application/json" }
        });
      }
      return new Response(JSON.stringify(roundedBlockedResp), {
        status: 200,
        headers: { "Content-Type": "application/json" }
      });
    });

    const onApply = vi.fn();
    render(
      <OptimizePortfolioBody
        bookName="Rounding Check"
        benchmark="SPY"
        savedPortfolioId="pf-3"
        portfolioKey={null}
        isCustomBook={false}
        unavailableReason={null}
        factorMeta={{}}
        onApplyOptimizedHoldings={onApply}
      />
    );

    // 1. Successful run shows hypothetical constraints-met controls (never TRADE-READY)
    fireEvent.click(screen.getByRole("button", { name: /Optimize portfolio/i }));
    await waitFor(() => {
      expect(screen.getByText(/CONSTRAINTS MET · HYPOTHETICAL/i)).toBeInTheDocument();
    });
    expect(screen.queryByText(/TRADE-READY/i)).toBeNull();
    expect(screen.getByRole("button", { name: /Save as portfolio/i })).toBeEnabled();

    // 2. Failed rerun clears ALL stale success KPIs & trade/save controls
    fireEvent.click(screen.getByRole("button", { name: /Optimize portfolio/i }));
    await waitFor(() => {
      expect(screen.getByRole("alert")).toBeInTheDocument();
    });
    expect(screen.queryByText(/CONSTRAINTS MET · HYPOTHETICAL/i)).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Save as portfolio/i })).not.toBeInTheDocument();

    // 3. Valid continuous + blocked integer plan distinguishes continuous vs rounded status
    fireEvent.click(screen.getByRole("button", { name: /Optimize portfolio/i }));
    await waitFor(() => {
      expect(screen.getByText(/ROUNDED PLAN INFEASIBLE/i)).toBeInTheDocument();
    });
    expect(screen.getByText(/Continuous: VALIDATED/i)).toBeInTheDocument();
    expect(screen.getByText(/Rounded plan: BLOCKED/i)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Save as portfolio/i })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Hypothetical rebalance CSV/i })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Load continuous target \(analysis only\)/i })).toBeEnabled();
    expect(screen.getByRole("button", { name: /Switch to fractional shares/i })).toBeEnabled();
  });

  it("blocks mismatched Personal Core / 2026-07-13 response for Synthetic Household Core / JPY and distinguishes same-name books by ID", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(JSON.stringify({ ...MOCK_RESPONSE, portfolio_name: "Personal Core", as_of: "2026-07-13" }), {
        status: 200,
        headers: { "Content-Type": "application/json" }
      })
    );
    const { rerender } = render(
      <OptimizePortfolioBody
        bookName="Synthetic Household Core"
        benchmark="SPY"
        savedPortfolioId="pf-synth-81"
        portfolioKey={null}
        liveMtmValuation={{
          scope_label: "Synthetic Household Core",
          as_of_date: "2026-12-11",
          reporting_currency: "JPY",
          nav: 24_850_000,
          gross_assets: 24_850_000,
          liabilities: 0,
          daily_pnl_reporting: 125_000,
          daily_return_pct: 0.005,
          positions: [],
          coverage: {
            priced_weight_pct: 1,
            modeled_weight_pct: 0.82,
            unpriced_count: 0,
            unmodeled_count: 1,
            stale_count: 0
          },
          liquidity: { immediate_cash_pct: 0.18, liquid_t2_pct: 0.82, illiquid_pct: 0 },
          run_manifest: {
            requested_as_of_date: "2026-12-11",
            effective_pricing_date: "2026-12-11",
            effective_fx_date: "2026-12-11",
            effective_factor_date: "2026-12-07",
            reporting_currency: "JPY",
            scope_label: "Synthetic Household Core",
            scope_kind: "portfolio",
            valuation_mode: "mtm",
            proxy_policy: "include_proxies",
            data_complete: true,
            model_version: "0.3.0"
          }
        } as never}
        isCustomBook={false}
        unavailableReason={null}
        factorMeta={{}}
        currency="JPY"
      />
    );
    fireEvent.click(screen.getByRole("button", { name: /Optimize portfolio/i }));
    await waitFor(() => {
      expect(screen.getByTestId("opt-scope-mismatch")).toBeInTheDocument();
    });
    expect(screen.getByTestId("opt-scope-mismatch").textContent).toContain("Synthetic Household Core");
    expect(screen.getByTestId("opt-scope-mismatch").textContent).toContain("Personal Core");
    expect(screen.queryByRole("button", { name: /Save as portfolio/i })).toBeNull();

    vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(
        JSON.stringify({
          ...MOCK_RESPONSE,
          portfolio_name: "Personal Core",
          portfolio_id: "pf-core-a",
          reporting_currency: "USD"
        }),
        { status: 200, headers: { "Content-Type": "application/json" } }
      )
    );
    rerender(
      <OptimizePortfolioBody
        bookName="Personal Core"
        benchmark="SPY"
        savedPortfolioId="pf-core-b"
        portfolioKey={null}
        isCustomBook={false}
        unavailableReason={null}
        factorMeta={{}}
        currency="USD"
      />
    );
    fireEvent.click(screen.getByRole("button", { name: /Optimize portfolio/i }));
    await waitFor(() => {
      expect(screen.getByTestId("opt-scope-mismatch")).toBeInTheDocument();
    });
    expect(screen.getByTestId("opt-scope-mismatch").textContent).toMatch(/portfolio_id mismatch/i);
  });

  it("opens saved optimization runs from another book strictly as read-only historical views", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(
        JSON.stringify([
          {
            id: "opt-other-1",
            name: "Other Account Proposal",
            created_at: "2026-12-10T00:00:00Z",
            portfolio_id: "pf-other",
            group_id: null,
            tags: ["stress_hardened"],
            response: { ...MOCK_RESPONSE, portfolio_name: "Other Account", portfolio_id: "pf-other" }
          }
        ]),
        { status: 200, headers: { "Content-Type": "application/json" } }
      )
    );
    render(
      <OptimizePortfolioBody
        bookName="Synthetic Household Core"
        benchmark="SPY"
        savedPortfolioId="pf-synth-81"
        portfolioKey={null}
        isCustomBook={false}
        unavailableReason={null}
        factorMeta={{}}
        currency="JPY"
      />
    );
    fireEvent.click(screen.getByRole("button", { name: /Load saved runs/i }));
    const runBtn = await screen.findByRole("button", { name: /Other Account Proposal.*read-only/i });
    fireEvent.click(runBtn);
    await waitFor(() => {
      expect(screen.getByTestId("opt-readonly-historical-banner")).toBeInTheDocument();
    });
    expect(screen.getByRole("button", { name: /Save as portfolio/i })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Hypothetical rebalance CSV/i })).toBeDisabled();
  });
});
