import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import type { ScenarioResult, ScenarioRunResponse } from "../types";
import { fmtCoveragePct } from "../wealthFormat";
import { CompareArea, type SessionRunEntry } from "./CompareArea";

afterEach(() => {
  cleanup();
});

function makeScenarioResult(overrides: Partial<ScenarioResult> = {}): ScenarioResult {
  return {
    scenario_text: "AI Capex Unwind",
    portfolio_key: "msci_world",
    portfolio_name: "MSCI World",
    market_date: "2026-12-11",
    requested_as_of_date: null,
    narrative_mode: "grounded",
    benchmark_ticker: "ACWI",
    benchmark_pnl: null,
    active_return: null,
    analogs_selected: [],
    citations: [],
    factor_shocks: [{ factor: "SPY", shock: -0.15, reasoning: "Equity selloff" }],
    periphery_shocks: [],
    factor_envelope: {},
    portfolio_pnl: {
      total_pnl: -0.2166,
      by_factor_naive: { SPY: -0.2166 },
      by_factor_conditional_shapley: { SPY: -0.2166 },
      by_factor_conditional_shapley_explicit: { SPY: -0.2166 },
      by_factor_conditional_shapley_grouped: null,
      by_ticker_factor: { AAPL: -0.11, MSFT: -0.1066 },
      by_ticker_periphery: {},
      by_ticker_total: { AAPL: -0.11, MSFT: -0.1066 }
    },
    portfolio_holdings: { AAPL: 0.5, MSFT: 0.5 },
    position_quantities: null,
    portfolio_nav: null,
    reporting_currency: "USD",
    narrative: "Test narrative",
    pnl_uncertainty: null,
    shock_completion: null,
    severity_ladder: null,
    analog_replay: null,
    diagnostics: [],
    adjustments: [],
    disclaimer: "Educational tool only",
    ...overrides
  } as ScenarioResult;
}

function makeEntry(id: string, label: string, result: ScenarioResult): SessionRunEntry {
  const envelope: ScenarioRunResponse = {
    result,
    cache_key: `ck_${id}`,
    cached: false,
    analog_events: [],
    reproducibility: null
  } as unknown as ScenarioRunResponse;
  return {
    id,
    label,
    capturedAt: "2026-12-13T00:00:00Z",
    envelope,
    canonical: result
  };
}

describe("Phase 73 Release Blockers C & D (Frontend)", () => {
  it("Blocker C: CompareArea never mutates -21.66% MSCI World losses when live sidebar NAV changes", () => {
    const entryA = makeEntry("run_a", "Run A", makeScenarioResult({ portfolio_nav: null, reporting_currency: "USD" }));
    const entryB = makeEntry(
      "run_b",
      "Run B",
      makeScenarioResult({
        portfolio_nav: null,
        reporting_currency: "USD",
        portfolio_pnl: {
          ...makeScenarioResult().portfolio_pnl,
          total_pnl: -0.185
        }
      })
    );

    // Simulate switching sidebar across 3 different private books whose NAV * 0.2166
    // would produce SGD 28,107 / 28,839 / 83,568 if sidebar NAV leaked into CompareArea.
    const sidebarNavs = [28_107 / 0.2166, 28_839 / 0.2166, 83_568 / 0.2166];
    const renderedOutputs: string[] = [];
    for (const liveSidebarNav of sidebarNavs) {
      const { container, unmount } = render(
        <LanguageProvider>
          <CompareArea
            history={[entryA, entryB]}
            factorMeta={{}}
            nav={liveSidebarNav}
            currency="SGD"
            onOpenEnvelope={vi.fn()}
          />
        </LanguageProvider>
      );
      const text = container.textContent ?? "";
      expect(text).toContain("-21.66%");
      expect(text).toContain("Original NAV unavailable");
      expect(text).not.toContain("28,107");
      expect(text).not.toContain("28,839");
      expect(text).not.toContain("83,568");
      renderedOutputs.push(text);
      unmount();
    }
    expect(renderedOutputs[0]).toBe(renderedOutputs[1]);
    expect(renderedOutputs[1]).toBe(renderedOutputs[2]);
  });

  it("CompareArea compares factor contributions by one method when only one run has the correlation-aware one", () => {
    const withBoth = makeScenarioResult();
    withBoth.portfolio_pnl = {
      ...withBoth.portfolio_pnl,
      by_factor_naive: { SPY: -0.2 },
      by_factor_conditional_shapley_explicit: { SPY: -0.05 }
    };
    const directOnly = makeScenarioResult();
    directOnly.portfolio_pnl = {
      ...directOnly.portfolio_pnl,
      by_factor_naive: { SPY: -0.2 },
      by_factor_conditional_shapley_explicit: null
    };
    const { container } = render(
      <LanguageProvider>
        <CompareArea
          history={[makeEntry("a", "Run A", withBoth), makeEntry("b", "Run B", directOnly)]}
          factorMeta={{}}
          currency="USD"
          onOpenEnvelope={vi.fn()}
        />
      </LanguageProvider>
    );
    const text = container.textContent ?? "";
    expect(text).toContain("both are compared by direct contribution");
    expect(text).not.toContain("-5.00");
  });

  it("Blocker C: CompareArea pins monetary P&L strictly to each run's own portfolio_nav and currency", () => {
    const entryA = makeEntry(
      "pinned_a",
      "Household A",
      makeScenarioResult({
        portfolio_key: "grp_hh",
        portfolio_name: "Household",
        portfolio_nav: 385_806.9,
        reporting_currency: "SGD"
      })
    );
    const entryB = makeEntry(
      "pinned_b",
      "Household B",
      makeScenarioResult({
        portfolio_key: "grp_hh",
        portfolio_name: "Household",
        portfolio_nav: 385_806.9,
        reporting_currency: "SGD",
        portfolio_pnl: {
          ...makeScenarioResult().portfolio_pnl,
          total_pnl: -0.10
        }
      })
    );

    render(
      <LanguageProvider>
        <CompareArea
          history={[entryA, entryB]}
          factorMeta={{}}
          nav={9_999_999}
          currency="JPY"
          onOpenEnvelope={vi.fn()}
        />
      </LanguageProvider>
    );
    // Must stay in SGD on 385,806.90 (-21.66% = -83,566 SGD; -10% = -38,581 SGD),
    // completely ignoring sidebar's 9,999,999 JPY!
    const text = document.body.textContent ?? "";
    expect(text).toMatch(/SGD[\s\u00a0]*83,566/);
    expect(text).toMatch(/SGD[\s\u00a0]*38,581/);
    expect(text).not.toContain("¥");
    expect(text).not.toContain("9,999,999");
  });

  it("Blocker D: fmtCoveragePct never rounds small positive proxy shares down to 0%", () => {
    expect(fmtCoveragePct(0)).toBe("0%");
    expect(fmtCoveragePct(0.0004)).toBe("<0.1%");
    expect(fmtCoveragePct(0.004)).toBe("0.4%");
    expect(fmtCoveragePct(0.996)).toBe("99.6%");
    expect(fmtCoveragePct(1)).toBe("100.0%");
  });
});
