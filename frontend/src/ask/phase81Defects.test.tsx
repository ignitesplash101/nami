/** Phase 81 Regression Tests for Section 4 Visual Misrepresentation,
 * Independent Coverage Semantics, Widget Structured Limit Chips & Malformed Data Isolation. */
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { describeCoverageStates } from "../coverageStatus";
import { LanguageProvider } from "../i18n";
import {
  AdminSavedPortfolioView,
  buildHoldingsSummary
} from "../panels/AdminPortfolioControls";
import { CoherencePanel } from "../results/CoherencePanel";
import { AskNamiDock, selectorMatchesResult } from "./AskNamiDock";
import type {
  PortfolioValuationResponse,
  SavedPortfolioRecord,
  ScenarioResult
} from "../types";

afterEach(() => {
  cleanup();
});

function makeMixedModePortfolio(): SavedPortfolioRecord {
  return {
    id: "pf-mixed-81",
    name: "Synthetic Household Book",
    description: "Mixed shares + JPY cash",
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-16T00:00:00Z",
    created_by: "synthetic-admin",
    owner_label: "Synthetic",
    holdings_mode: "shares",
    holdings: {},
    position_quantities: null,
    positions: [
      {
        position_id: "p_nvda",
        instrument_id: "inst_nvda",
        ticker: "NVDA",
        instrument_name: "NVIDIA Corp",
        asset_class: "us_equity",
        input_mode: "shares",
        valuation_method: "direct_market",
        quantity: 400,
        unit_multiplier: 1,
        currency: "USD",
        account: "Account A",
        tags: [],
        notes: "",
        is_liability: false
      },
      {
        position_id: "p_pltr",
        instrument_id: "inst_pltr",
        ticker: "PLTR",
        instrument_name: "Palantir Technologies",
        asset_class: "us_equity",
        input_mode: "shares",
        valuation_method: "direct_market",
        quantity: 520,
        unit_multiplier: 1,
        currency: "USD",
        account: "Account A",
        tags: [],
        notes: "",
        is_liability: false
      },
      {
        position_id: "p_msft",
        instrument_id: "inst_msft",
        ticker: "MSFT",
        instrument_name: "Microsoft Corp",
        asset_class: "us_equity",
        input_mode: "shares",
        valuation_method: "direct_market",
        quantity: 75,
        unit_multiplier: 1,
        currency: "USD",
        account: "Account B",
        tags: [],
        notes: "",
        is_liability: false
      },
      {
        position_id: "p_jpy_cash",
        instrument_id: "inst_cash_jpy",
        ticker: "CASH-JPY",
        instrument_name: "JPY Bank Cash",
        asset_class: "cash",
        input_mode: "monetary_balance",
        valuation_method: "cash_par",
        quantity: 4_473_000,
        unit_multiplier: 1,
        currency: "JPY",
        manual_market_value: 4_473_000,
        account: "Japan Bank",
        tags: ["cash"],
        notes: "",
        is_liability: false
      }
    ],
    benchmark: "SPY",
    default_nav: null,
    reporting_currency: "JPY",
    tags: [],
    is_default: true
  };
}

function makeDatedValuation(ccy: "JPY" | "USD" = "JPY"): PortfolioValuationResponse {
  const s = ccy === "JPY" ? 1 : 1 / 154.25;
  return {
    scope_label: "Synthetic Household Book",
    scope_kind: "portfolio",
    reporting_currency: ccy,
    as_of_date: "2026-12-11",
    valuation_timestamp: "2026-12-11T21:00:00Z",
    nav: 24_850_000 * s,
    gross_assets: 24_850_000 * s,
    net_financial_assets: 24_850_000 * s,
    total_liabilities: 0,
    gross_exposure: 24_850_000 * s,
    net_exposure: 24_850_000 * s,
    cash_balance: 4_473_000 * s,
    invested_balance: 20_377_000 * s,
    realized_pnl: 0,
    income_total: 0,
    fx_rates_to_reporting: { USD: 154.25 * s, JPY: s },
    fx_dates_by_currency: { USD: "2026-12-11", JPY: "2026-12-11" },
    member_portfolio_ids: ["pf-mixed-81"],
    coverage: {
      directly_priced_count: 3,
      directly_priced_weight: 0.82,
      manually_valued_count: 0,
      manually_valued_weight: 0,
      cash_par_count: 1,
      cash_par_weight: 0.18,
      stale_price_count: 0,
      missing_price_count: 0,
      direct_modeled_weight: 0.82,
      proxy_modeled_weight: 0,
      unmodeled_weight: 0.18
    },
    liquidity: {
      immediate_cash: 4_473_000 * s,
      cash_equivalents: 0,
      liquid_investments: 20_377_000 * s,
      restricted_investments: 0,
      retirement_assets: 0,
      total_liabilities: 0,
      net_immediately_available: 4_473_000 * s
    },
    by_asset_class: [],
    by_currency: [],
    by_sector: [],
    by_country: [],
    by_account: [],
    by_owner: [],
    by_tax_wrapper: [],
    by_tag_overlapping: [],
    warnings: [],
    positions: [
      {
        position_id: "p_nvda",
        portfolio_id: "pf-mixed-81",
        portfolio_name: "Synthetic Household Book",
        instrument_id: "inst_nvda",
        instrument_name: "NVIDIA Corp",
        ticker: "NVDA",
        asset_class: "us_equity",
        input_mode: "shares",
        quantity: 400,
        unit_multiplier: 1,
        original_currency: "USD",
        current_price_local: 145.07,
        price_source: "market_close",
        reporting_market_value: 8_951_000 * s,
        weight_nav: 0.3602,
        realized_pnl_reporting: 0,
        income_reporting: 0,
        account: "Account A",
        liquidity_tier: "liquid",
        tags: [],
        is_liability: false,
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled",
        notes: "",
        updated_at: "2026-12-11T21:00:00Z"
      },
      {
        position_id: "p_pltr",
        portfolio_id: "pf-mixed-81",
        portfolio_name: "Synthetic Household Book",
        instrument_id: "inst_pltr",
        instrument_name: "Palantir Technologies",
        ticker: "PLTR",
        asset_class: "us_equity",
        input_mode: "shares",
        quantity: 520,
        unit_multiplier: 1,
        original_currency: "USD",
        current_price_local: 77.64,
        price_source: "market_close",
        reporting_market_value: 6_230_000 * s,
        weight_nav: 0.2507,
        realized_pnl_reporting: 0,
        income_reporting: 0,
        account: "Account A",
        liquidity_tier: "liquid",
        tags: [],
        is_liability: false,
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled",
        notes: "",
        updated_at: "2026-12-11T21:00:00Z"
      },
      {
        position_id: "p_msft",
        portfolio_id: "pf-mixed-81",
        portfolio_name: "Synthetic Household Book",
        instrument_id: "inst_msft",
        instrument_name: "Microsoft Corp",
        ticker: "MSFT",
        asset_class: "us_equity",
        input_mode: "shares",
        quantity: 75,
        unit_multiplier: 1,
        original_currency: "USD",
        current_price_local: 449.14,
        price_source: "market_close",
        reporting_market_value: 5_196_000 * s,
        weight_nav: 0.2091,
        realized_pnl_reporting: 0,
        income_reporting: 0,
        account: "Account B",
        liquidity_tier: "liquid",
        tags: [],
        is_liability: false,
        pricing_status: "priced",
        risk_coverage_status: "direct_modeled",
        notes: "",
        updated_at: "2026-12-11T21:00:00Z"
      },
      {
        position_id: "p_jpy_cash",
        portfolio_id: "pf-mixed-81",
        portfolio_name: "Synthetic Household Book",
        instrument_id: "inst_cash_jpy",
        instrument_name: "JPY Bank Cash",
        ticker: "CASH-JPY",
        asset_class: "cash",
        input_mode: "monetary_balance",
        quantity: 4_473_000,
        unit_multiplier: 1,
        original_currency: "JPY",
        current_price_local: 1,
        price_source: "cash_par",
        reporting_market_value: 4_473_000 * s,
        weight_nav: 0.18,
        realized_pnl_reporting: 0,
        income_reporting: 0,
        account: "Japan Bank",
        liquidity_tier: "immediate",
        tags: [],
        is_liability: false,
        pricing_status: "cash_par",
        risk_coverage_status: "unmodeled",
        notes: "",
        updated_at: "2026-12-11T21:00:00Z"
      }
    ],
    risk_weights: { NVDA: 0.3602, PLTR: 0.2507, MSFT: 0.2091, "CASH-JPY": 0.18 }
  };
}

describe("Phase 81 Section 4: Visual misrepresentation, coverage & defensive contract regressions", () => {
  it("suppresses ungrounded bars when dated reporting valuation is absent on mixed-unit books", () => {
    const pf = makeMixedModePortfolio();
    const { container } = render(
      <LanguageProvider>
        <AdminSavedPortfolioView
          savedPortfolios={[pf]}
          savedPortfolioId={pf.id}
          onSelectSavedPortfolio={vi.fn()}
          onEditSavedPortfolio={vi.fn()}
          onCreateNewPortfolio={vi.fn()}
        />
      </LanguageProvider>
    );

    const barFills = Array.from(container.querySelectorAll<HTMLElement>(".mini-holding-bar > span"));
    expect(barFills.length).toBe(0);
    expect(screen.getByText(/JPY 4,473,000/)).toBeTruthy();
    expect(screen.getByText(/400 sh/)).toBeTruthy();
  });

  it("ranks & scales bars truthfully by dated reporting value (NVDA 36% > PLTR 25% > MSFT 21% > CASH-JPY 18%) across currency switches, shorts, tiny weights & partial pricing", () => {
    const pf = makeMixedModePortfolio();
    const jpyModel = buildHoldingsSummary(pf, makeDatedValuation("JPY"), "en");
    const usdModel = buildHoldingsSummary(pf, makeDatedValuation("USD"), "en");

    expect(jpyModel.barsGrounded).toBe(true);
    expect(jpyModel.denominatorLabel).toContain("JPY");
    expect(jpyModel.rows.map((r) => r.label)).toEqual(["NVDA", "PLTR", "MSFT", "CASH-JPY"]);
    expect(jpyModel.rows[0].barPct).toBeCloseTo(100, 1);
    expect(jpyModel.rows[1].barPct!).toBeCloseTo((6_230_000 / 8_951_000) * 100, 1);
    expect(jpyModel.rows[3].barPct!).toBeCloseTo((4_473_000 / 8_951_000) * 100, 1);

    // Currency change preserves identical relative scale and updates denominator label
    expect(usdModel.denominatorLabel).toContain("USD");
    expect(usdModel.rows[0].barPct).toBeCloseTo(jpyModel.rows[0].barPct!, 2);
    expect(usdModel.rows[3].barPct).toBeCloseTo(jpyModel.rows[3].barPct!, 2);

    // Partial pricing + short + zero weight
    const partialVal = makeDatedValuation("JPY");
    partialVal.positions.push(
      {
        ...partialVal.positions[0],
        position_id: "p_missing",
        instrument_id: "inst_missing",
        ticker: "UNPRICED",
        reporting_market_value: null,
        weight_nav: null,
        pricing_status: "missing"
      },
      {
        ...partialVal.positions[0],
        position_id: "p_short",
        instrument_id: "inst_short",
        ticker: "SH-HEDGE",
        reporting_market_value: -1_000_000,
        weight_nav: -0.04,
        is_liability: true
      },
      {
        ...partialVal.positions[0],
        position_id: "p_zero",
        instrument_id: "inst_zero",
        ticker: "ZERO-POS",
        reporting_market_value: 0,
        weight_nav: 0
      }
    );
    const edgeModel = buildHoldingsSummary(pf, partialVal, "en");
    const unpricedRow = edgeModel.rows.find((r) => r.label === "UNPRICED")!;
    const shortRow = edgeModel.rows.find((r) => r.label === "SH-HEDGE")!;
    const zeroRow = edgeModel.rows.find((r) => r.label === "ZERO-POS")!;
    expect(unpricedRow.barPct).toBeNull();
    expect(unpricedRow.unpriced).toBe(true);
    expect(shortRow.negative).toBe(true);
    expect(shortRow.display).toContain("−");
    expect(zeroRow.barPct).toBe(0);
  });

  it("keeps unique securities distinct from total positions when the same ticker spans two accounts", () => {
    const pf = makeMixedModePortfolio();
    pf.positions = [
      ...pf.positions!,
      {
        position_id: "p_pltr_b",
        instrument_id: "inst_pltr",
        ticker: "PLTR",
        instrument_name: "Palantir Technologies",
        asset_class: "us_equity",
        input_mode: "shares",
        valuation_method: "direct_market",
        quantity: 100,
        unit_multiplier: 1,
        currency: "USD",
        account: "Account B",
        tags: [],
        notes: "",
        is_liability: false
      }
    ];
    render(
      <LanguageProvider>
        <AdminSavedPortfolioView
          savedPortfolios={[pf]}
          savedPortfolioId={pf.id}
          onSelectSavedPortfolio={vi.fn()}
          onEditSavedPortfolio={vi.fn()}
          onCreateNewPortfolio={vi.fn()}
        />
      </LanguageProvider>
    );

    const summary = screen.getByText(/5 positions/i);
    expect(summary.textContent).toMatch(/4 unique/i);
  });

  it("classifies pricing and modeling coverage independently across unavailable, partial, stale, genuine zero, full and conflict", () => {
    const unavail = describeCoverageStates(null, "en");
    expect(unavail.pricingState).toBe("unavailable");
    expect(unavail.modelingState).toBe("unavailable");

    const baseVal = makeDatedValuation("JPY");
    const partialModel = describeCoverageStates(baseVal, "en");
    expect(partialModel.pricingState).toBe("full");
    expect(partialModel.modelingState).toBe("partial");
    expect(partialModel.hasConflict).toBe(false);

    const staleVal = makeDatedValuation("JPY");
    staleVal.coverage.stale_price_count = 2;
    expect(describeCoverageStates(staleVal, "en").pricingState).toBe("stale");

    const zeroModelVal = makeDatedValuation("JPY");
    zeroModelVal.coverage.direct_modeled_weight = 0;
    zeroModelVal.coverage.proxy_modeled_weight = 0;
    zeroModelVal.coverage.unmodeled_weight = 1;
    const zCov = describeCoverageStates(zeroModelVal, "en");
    expect(zCov.modelingState).toBe("genuine_zero");
    expect(zCov.modelingLabel).toContain("0%");

    const conflictVal = makeDatedValuation("JPY");
    conflictVal.valuation_unresolved = true;
    expect(describeCoverageStates(conflictVal, "en").hasConflict).toBe(true);
  });

  it("widget renders structured comparator, amount & currency without fragile symbol substring regex", () => {
    const html = readFileSync("../backend/crates/nami-server/assets/mcp-analysis-widget.html", "utf8");
    expect(html).not.toMatch(/\/\(>=|<=\|≥\|≤\|以上\|以内\)\/\.test/);
    expect(html).not.toContain("/(>=|<=|≥|≤|以上|以内)/.test");
    expect(html).toContain("formatRuleBoundText");
  });

  it("widget shows the answer to its buttons and says when a result has no chart", async () => {
    const html = readFileSync("../backend/crates/nami-server/assets/mcp-analysis-widget.html", "utf8");
    const frame = document.createElement("iframe");
    document.body.append(frame);
    const win = frame.contentWindow as Window & typeof globalThis;
    const doc = win.document;
    doc.body.innerHTML = html.slice(html.indexOf('<div class="card"'), html.indexOf("<script"));
    const source = html.slice(html.indexOf("<script"), html.lastIndexOf("</script>"));
    new Function("window", "document", source.slice(source.indexOf(">") + 1))(win, doc);
    const deliver = (params: unknown) =>
      win.dispatchEvent(
        new MessageEvent("message", {
          source: win.parent,
          data: { jsonrpc: "2.0", method: "ui/notifications/tool-result", params }
        })
      );
    const box = doc.getElementById("answer-box")!;

    deliver({
      structuredContent: { answer_markdown: "**NVDA** fell <img src=x onerror=alert(1)>\n- largest loss" }
    });
    expect(box.classList.contains("hidden")).toBe(false);
    expect(box.querySelector("strong")?.textContent).toBe("NVDA");
    expect(box.querySelector("img")).toBeNull();
    expect(box.textContent).toContain("• largest loss");
    expect(doc.getElementById("chart-subtitle")!.textContent).toBe("This result has no chart.");

    deliver({ structuredContent: { cost_quote: {} }, content: [{ type: "text", text: "Up to $0.02" }] });
    expect(box.textContent).toBe("Up to $0.02");
    deliver({ structuredContent: { run_id: "r1" }, content: [{ type: "text", text: "raw data" }] });
    expect(box.classList.contains("hidden")).toBe(true);
    frame.remove();
  });

  it("CoherencePanel isolates incomplete shock_completion payloads without crashing", () => {
    const malformedResult = {
      scenario_text: "Test shock",
      market_date: "2026-12-11",
      portfolio_key: "us_tech_growth",
      portfolio_name: "US tech growth",
      portfolio_holdings: { AAPL: 0.6, MSFT: 0.4 },
      analogs_selected: [],
      factor_shocks: [{ factor: "SPY", shock: -0.1, reasoning: "Test" }],
      periphery_shocks: [],
      narrative: "Test",
      citations: [],
      factor_envelope: {},
      portfolio_pnl: {
        total_pnl: -0.08,
        by_factor_naive: { SPY: -0.08 },
        by_factor_conditional_shapley: { SPY: -0.08 },
        by_ticker_factor: { AAPL: -0.05, MSFT: -0.03 },
        by_ticker_periphery: {},
        by_ticker_total: { AAPL: -0.05, MSFT: -0.03 }
      },
      narrative_shapley: null,
      adjustment_history: [],
      shock_completion: {
        plausibility_band: "typical"
      }
    } as unknown as ScenarioResult;

    expect(() =>
      render(
        <LanguageProvider>
          <CoherencePanel result={malformedResult} analogEvents={{}} factorMeta={{}} />
        </LanguageProvider>
      )
    ).not.toThrow();
    expect(screen.getByRole("button", { name: /Check shock coherence/i })).toBeTruthy();
  });
});

describe("Explaining a result from another book", () => {
  const result = (key: string, nav: number | null) =>
    ({
      scenario_text: `Stress on ${key}`,
      portfolio_key: key,
      portfolio_name: `Book ${key}`,
      portfolio_holdings: { AAPL: 0.7, TLT: 0.3 },
      portfolio_nav: nav,
      reporting_currency: "USD",
      market_date: "2026-12-11",
      factor_shocks: [{ factor: "SPY", shock: -0.1, reasoning: "" }]
    }) as unknown as ScenarioResult;

  it("matches a selector only to the book that produced the result", () => {
    expect(selectorMatchesResult({ portfolio_id: "p1" }, result("saved:p1", null))).toBe(true);
    expect(selectorMatchesResult({ portfolio_id: "p2" }, result("saved:p1", null))).toBe(false);
    expect(selectorMatchesResult({ group_id: "p1" }, result("saved:p1", null))).toBe(false);
    expect(selectorMatchesResult(null, result("custom", null))).toBe(false);
  });

  it("prices each side on its own holdings and value, not the selected book's", async () => {
    const bodies: Array<Record<string, unknown>> = [];
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (_input, init) => {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      // Only the two priced sides matter here, so the comparison that follows them fails.
      const isSide = "factor_shocks" in body;
      if (isSide) bodies.push(body);
      return new Response(
        JSON.stringify(isSide ? { analysis_id: "an_1", run_id: `r${bodies.length}` } : { detail: "stop" }),
        { status: isSide ? 200 : 500, headers: { "Content-Type": "application/json" } }
      );
    });
    try {
      render(
        <LanguageProvider>
          <AskNamiDock
            isOpen
            isDesktop
            onClose={() => {}}
            activeScopeLabel="Book saved:p1"
            activeSelector={{ portfolio_id: "p1" }}
            activeHoldings={{ NVDA: 1 }}
            activeNav={999}
            currency="USD"
            launchIntent={{
              id: 1,
              baseline: result("custom", 5_000),
              target: result("saved:p1", null),
              currency: "USD"
            }}
          />
        </LanguageProvider>
      );
      await waitFor(() => expect(bodies).toHaveLength(2));
      expect(bodies[0]).toMatchObject({
        selector: null,
        portfolio_holdings: { AAPL: 0.7, TLT: 0.3 },
        portfolio_nav: 5_000
      });
      expect(bodies[1]).toMatchObject({
        selector: { portfolio_id: "p1" },
        portfolio_holdings: null,
        portfolio_nav: 999
      });
    } finally {
      fetchSpy.mockRestore();
    }
  });
});
