import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { AdjustmentPanel } from "./AdjustmentPanel";
import { completeShocks } from "./api";
import { FALLBACK_FACTORS, formatFactorShock } from "./factors";
import type { HoldingRow, HoldingUnits } from "./holdings";
import { PortfolioPanel } from "./panels/PortfolioPanel";
import { CompareArea } from "./panels/CompareArea";
import { parseQuickHoldings } from "./panels/StressPackBody";
import { CoherencePanel } from "./results/CoherencePanel";
import { buildResultsCsvBundle } from "./results/exportBundle";
import { WhatIfStrip } from "./results/WhatIfStrip";
import { JA_BUNDLE } from "./i18n/ja";
import { ToastProvider } from "./toast";
import type {
  AccessResponse,
  ScenarioResult,
  ShockCompletionResponse
} from "./types";

vi.mock("./api", async () => {
  const actual = await vi.importActual<typeof import("./api")>("./api");
  return {
    ...actual,
    completeShocks: vi.fn(),
    validatePortfolio: vi.fn()
  };
});

const adminAccess: AccessResponse = {
  access_mode: "admin",
  admin_available: true,
  latest_market_date: "2026-07-10",
  permissions: {
    custom_portfolio: true,
    free_text_scenario: true,
    narrative_decomposition: true
  }
};

function baseScenarioResult(overrides: Partial<ScenarioResult> = {}): ScenarioResult {
  return {
    scenario_text: "Rates surge and equity drawdown",
    market_date: "2024-08-05",
    portfolio_key: "us_tech_growth",
    portfolio_name: "US Tech Growth",
    portfolio_holdings: { AAPL: 0.6, MSFT: 0.4 },
    analogs_selected: [
      { event_id: "e1", why_relevant: "short" },
      { event_id: "e2", why_relevant: "long" }
    ],
    factor_shocks: [
      { factor: "SPY", shock: -0.1, reasoning: "broad selloff" },
      { factor: "TNX", shock: 0.0075, reasoning: "+75 bps yield rise" }
    ],
    periphery_shocks: [],
    narrative: "Narrative",
    citations: [],
    factor_envelope: {
      SPY: { mean: -0.1, min: -0.25, p10: -0.18, p90: 0.02, max: 0.06, count: 4 },
      TNX: { mean: 0.005, min: -0.005, p10: -0.002, p90: 0.008, max: 0.012, count: 4 }
    },
    portfolio_pnl: {
      total_pnl: -0.12,
      by_factor_naive: { SPY: -0.09, TNX: -0.03 },
      by_factor_conditional_shapley: null,
      by_factor_conditional_shapley_explicit: { SPY: -0.09, TNX: -0.03 },
      by_factor_conditional_shapley_grouped: null,
      by_ticker_factor: { AAPL: -0.08, MSFT: -0.04 },
      by_ticker_periphery: { AAPL: 0, MSFT: 0 },
      by_ticker_total: { AAPL: -0.08, MSFT: -0.04 }
    },
    narrative_shapley: null,
    adjustment_history: [],
    requested_as_of_date: "2024-08-05",
    narrative_mode: "analog_only",
    selected_event_ids: ["e1", "e2"],
    ...overrides
  };
}

function completionPayload(): ShockCompletionResponse {
  return {
    anchors: { SPY: -0.1, TNX: 0.0075 },
    completed_shocks: { SPY: -0.1, TNX: 0.0075, SHY: -0.006, GLD: 0.025 },
    implied_shocks: { SHY: -0.006, GLD: 0.025 },
    horizon_weeks: 4,
    mahalanobis_distance: 2.1,
    dof: 2,
    chi2_tail_prob: 0.11,
    student_t_tail_prob: 0.185,
    tail_model: "student_t_5",
    plausibility_band: "typical",
    shrinkage_delta: 0.11,
    anchored_pnl: -0.12,
    completed_pnl: -0.12,
    completion_delta: 0,
    top_implied_impacts: [
      { factor: "GLD", implied_shock: 0.025, exposure: 0.1, pnl_impact: 0.0025 }
    ],
    tensioned_shocks: [
      {
        factor: "TNX",
        proposed_shock: 0.0075,
        conditional_expected: -0.0025,
        conditional_std: 0.003,
        conditional_z: 3.3
      }
    ]
  };
}

describe("Phase 58 factor universe & native formatting", () => {
  it("exposes 28 fallback factors including EWJ and USDJPY with native units", () => {
    expect(Object.keys(FALLBACK_FACTORS)).toHaveLength(28);
    expect(FALLBACK_FACTORS.EWJ.unit).toBe("simple_return");
    expect(FALLBACK_FACTORS.USDJPY.unit).toBe("log_return");
    expect(FALLBACK_FACTORS.TNX.unit).toBe("yield_change");
    expect(formatFactorShock("TNX", 0.0075)).toBe("+75 bps");
    expect(formatFactorShock("TNX", -0.0025)).toBe("-25 bps");
    expect(formatFactorShock("TNX", 0)).toBe("0 bps");
    expect(formatFactorShock("SPY", -0.1, undefined, 1)).toBe("-10.0%");
    // Log-return macro factors convert via exp(v)-1 so VIX +ln(2) reads +100.0%
    expect(formatFactorShock("VIX", Math.log(2), undefined, 1)).toBe("+100.0%");
    expect(formatFactorShock("USDJPY", -0.1, undefined, 1)).toBe("-9.5%");
  });
});

describe("Phase 58 WhatIfStrip hedge sleeves & trim cap", () => {
  it("uses covariance-implied shocks when available, disables unavailable sleeves, and caps TRIM_WORST to holding weight", () => {
    render(
      <WhatIfStrip
        totalPnl={-0.12}
        nav={null}
        currency="USD"
        factorShocks={[{ factor: "GLD", shock: 0.04, reasoning: "haven" }]}
        completedShocks={{ GLD: 0.04, SHY: 0.008 }}
        holdings={{ NVDA: 0.15, AAPL: 0.85 }}
        byTickerTotal={{ NVDA: -0.05, AAPL: -0.07 }}
      />
    );

    fireEvent.click(screen.getByRole("button", { name: /Quick What-If/i }));

    // GLD is explicit (+4.00%), SHY is covariance-implied (~+0.80%), USMV has neither -> disabled
    const gldBtn = screen.getByRole("button", { name: /GLD \(\+4\.00%\)/i });
    const shyBtn = screen.getByRole("button", { name: /SHY \(~\+0\.80%\)/i });
    const usmvBtn = screen.getByRole("button", { name: /^USMV$/i });
    expect(gldBtn).toBeEnabled();
    expect(shyBtn).toBeEnabled();
    expect(usmvBtn).toBeDisabled();

    // Verify SHY uses its implied +0.80% shock rather than 0% cash
    fireEvent.click(shyBtn);
    // 10% shift: -0.12 * 0.9 + 0.008 * 0.1 = -0.1072 -> -10.72%
    expect(screen.getAllByText("-10.72%").length).toBeGreaterThan(0);

    // Worst holding here is AAPL (-7% pnl, 85% weight) -> capped at 50%; let's test small weight below
  });

  it("caps TRIM_WORST slider max to worst holding's weight when under 50%", () => {
    render(
      <WhatIfStrip
        totalPnl={-0.12}
        nav={null}
        currency="USD"
        factorShocks={[{ factor: "GLD", shock: 0.04, reasoning: "haven" }]}
        holdings={{ NVDA: 0.12, AAPL: 0.88 }}
        byTickerTotal={{ NVDA: -0.09, AAPL: -0.03 }}
      />
    );

    fireEvent.click(screen.getByRole("button", { name: /Quick What-If/i }));
    const slider = screen.getByLabelText("Cash cushion") as HTMLInputElement;
    fireEvent.change(slider, { target: { value: "40" } });
    expect(slider.value).toBe("40");

    // Switching to Trim NVDA (12% weight) immediately caps max to 12 and clamps current value to 12!
    fireEvent.click(screen.getByRole("button", { name: /Trim NVDA/i }));
    const trimSlider = screen.getByLabelText("Hedge / rebalance shift") as HTMLInputElement;
    expect(trimSlider.max).toBe("12");
    expect(trimSlider.value).toBe("12");
  });

  it("supports covering losing short legs and floors long-only What-If NAV at -100%", () => {
    render(
      <WhatIfStrip
        totalPnl={-0.6}
        nav={100_000}
        currency="USD"
        holdings={{ NVDA: 0.5, TSLA: 0.5 }}
        byTickerTotal={{ NVDA: -0.35, TSLA: -0.25 }}
      />
    );
    fireEvent.click(screen.getByRole("button", { name: /Quick What-If/i }));
    // Scaling 2x on -60% would be -120%, which must floor at -100.00% ($0 NAV, never negative)
    fireEvent.click(screen.getByRole("button", { name: "2×" }));
    expect(screen.getAllByText(/-100\.00%/).length).toBeGreaterThan(0);

    // Losing short leg renders "Cover <ticker>"
    const { container } = render(
      <WhatIfStrip
        totalPnl={-0.1}
        nav={null}
        currency="USD"
        holdings={{ AAPL: 0.5, GME: -0.2 }}
        byTickerTotal={{ AAPL: 0.02, GME: -0.12 }}
      />
    );
    fireEvent.click(container.querySelector(".whatif-toggle") as HTMLButtonElement);
    expect(screen.getByRole("button", { name: /Cover GME/i })).toBeInTheDocument();
  });
});

describe("Phase 58 CoherencePanel hydration, as_of_date, and exact median horizon", () => {
  beforeEach(() => {
    vi.mocked(completeShocks).mockReset();
  });

  it("hydrates directly from result.shock_completion with Student-t₅ pill and bps tension formatting", () => {
    const res = baseScenarioResult({ shock_completion: completionPayload() });
    render(<CoherencePanel result={res} analogEvents={{}} factorMeta={{}} />);

    expect(screen.queryByRole("button", { name: /Check shock coherence/i })).toBeNull();
    expect(screen.getByText(/p\(t₅\) = 18\.5%/)).toBeInTheDocument();
    expect(screen.getByText(/\+75 bps vs -25 bps/)).toBeInTheDocument();
    expect(completeShocks).not.toHaveBeenCalled();
  });

  it("passes as_of_date and exact even-length median horizon when auditing legacy payloads", async () => {
    vi.mocked(completeShocks).mockResolvedValueOnce(completionPayload());
    const res = baseScenarioResult({ shock_completion: null });
    const analogEvents = {
      e1: {
        event_id: "e1",
        name: "Short",
        start_date: "2020-01-01",
        end_date: "2020-01-15", // 14 days = 2 weeks
        tags: [],
        description: ""
      },
      e2: {
        event_id: "e2",
        name: "Long",
        start_date: "2020-01-01",
        end_date: "2020-02-12", // 42 days = 6 weeks -> even median = 28 days = 4.0 weeks!
        tags: [],
        description: ""
      }
    };
    render(<CoherencePanel result={res} analogEvents={analogEvents} factorMeta={{}} />);
    fireEvent.click(screen.getByRole("button", { name: /Check shock coherence/i }));

    await waitFor(() => expect(completeShocks).toHaveBeenCalledTimes(1));
    expect(completeShocks).toHaveBeenCalledWith(
      expect.objectContaining({
        as_of_date: "2024-08-05",
        horizon_weeks: 4
      })
    );
  });
});

describe("Phase 58/61 AdjustmentPanel advisory analog refs & TNX bps inputs", () => {
  it("shows advisory [min, max] analog refs with unlocked slider range and renders TNX controls in bps", () => {
    const res = baseScenarioResult();
    render(
      <ToastProvider>
        <AdjustmentPanel
          envelope={{ result: res, analog_events: {}, cache_key: "ck-1", reproducibility: null }}
          canonicalSnapshot={res}
          factorMeta={{}}
          onResult={() => {}}
          prefillRerun={() => {}}
        />
      </ToastProvider>
    );

    const spySlider = screen.getByLabelText(
      "US large-cap equities (SPY) shock (slider)"
    ) as HTMLInputElement;
    // Slider spans at least the advisory [min, max] analog range (-0.25..0.06) without hard-locking it
    expect(Number(spySlider.min)).toBeLessThanOrEqual(-0.25);
    expect(Number(spySlider.max)).toBeGreaterThanOrEqual(0.06);

    const tnxInput = screen.getByLabelText(
      "US 10Y yield (TNX) shock value (bps)"
    ) as HTMLInputElement;
    expect(tnxInput.value).toBe("75"); // +0.0075 -> 75 bps
    expect(screen.getByText(/analog ref -50 bps to \+120 bps/)).toBeInTheDocument();
  });
});

describe("Phase 58 long/short custom portfolios", () => {
  function Harness({ initialRows }: { initialRows: HoldingRow[] }) {
    const [rows, setRows] = useState(initialRows);
    const [units, setUnits] = useState<HoldingUnits>("weights");
    return (
      <PortfolioPanel
        access={adminAccess}
        portfolios={[]}
        portfolioKey=""
        setPortfolioKey={() => {}}
        portfolioMode="custom"
        setPortfolioMode={() => {}}
        customName="L/S Book"
        setCustomName={() => {}}
        customRows={rows}
        setCustomRows={setRows}
        customUnits={units}
        setCustomUnits={setUnits}
        customBenchmark=""
        setCustomBenchmark={() => {}}
      />
    );
  }

  it("displays balanced Net and Gross exposure for funded 130/30 and dollar-neutral books", async () => {
    const { unmount } = render(
      <Harness
        initialRows={[
          { id: "r1", ticker: "AAPL", weight: "0.65" },
          { id: "r2", ticker: "MSFT", weight: "0.65" },
          { id: "r3", ticker: "XLE", weight: "-0.30" }
        ]}
      />
    );
    const bar = (await screen.findByText("Net: 100.0% · Gross: 160.0%")).closest(".weight-total-bar");
    expect(bar).toHaveClass("is-ok");
    unmount();

    render(
      <Harness
        initialRows={[
          { id: "r1", ticker: "AAPL", weight: "50" },
          { id: "r2", ticker: "XLE", weight: "-50" }
        ]}
      />
    );
    const dnBar = (await screen.findByText("Net: 0.0% · Gross: 100.0%")).closest(".weight-total-bar");
    expect(dnBar).toHaveClass("is-ok");
  });

  it("parses funded and dollar-neutral L/S books in StressPackBody quick input", () => {
    const funded = parseQuickHoldings("NVDA 65, AAPL 65, XLE -30");
    expect(funded.error).toBeNull();
    expect(funded.holdings).toEqual({ NVDA: 0.65, AAPL: 0.65, XLE: -0.3 });

    const dn = parseQuickHoldings("NVDA 50, XLE -50");
    expect(dn.error).toBeNull();
    expect(dn.holdings).toEqual({ NVDA: 0.5, XLE: -0.5 });

    const overGross = parseQuickHoldings("NVDA 350, XLE -250");
    expect(overGross.error).toMatch(/500%/);
  });
});

describe("Phase 58 second-pass audit regressions", () => {
  it("formats TNX shocks in bps in CompareArea instead of percent", () => {
    const resA = baseScenarioResult();
    const resB = baseScenarioResult({
      factor_shocks: [
        { factor: "SPY", shock: -0.12, reasoning: "deeper selloff" },
        { factor: "TNX", shock: 0.0125, reasoning: "+125 bps yield rise" }
      ],
      portfolio_pnl: {
        ...resA.portfolio_pnl,
        total_pnl: -0.15,
        by_factor_naive: { SPY: -0.11, TNX: -0.04 },
        by_factor_conditional_shapley_explicit: { SPY: -0.11, TNX: -0.04 }
      }
    });
    render(
      <CompareArea
        history={[
          {
            id: "a",
            label: "Run A",
            capturedAt: "2026-12-11T00:00:00Z",
            envelope: { result: resA, analog_events: {}, cache_key: "ck-a", reproducibility: null }
          },
          {
            id: "b",
            label: "Run B",
            capturedAt: "2026-12-11T00:01:00Z",
            envelope: { result: resB, analog_events: {}, cache_key: "ck-b", reproducibility: null }
          }
        ]}
        factorMeta={{}}
        nav={null}
        onOpenEnvelope={() => {}}
      />
    );
    expect(screen.getByText("+75 bps")).toBeInTheDocument();
    expect(screen.getByText("+125 bps")).toBeInTheDocument();
  });

  it("formats JA diagnostics accurately for periphery_vol_outlier, TNX covariance_tension, and short squeeze", () => {
    const fName = (k: string) => k;
    const outlierMsg = JA_BUNDLE.formatDiagnostic(
      {
        kind: "periphery_vol_outlier",
        severity: "warning",
        message: "raw",
        factors: [],
        evidence: { ticker: "NVDA", shock: -0.45, z_idio: 4.5, episode_idio_vol: 0.1 }
      },
      fName
    );
    expect(outlierMsg).toContain("+10.0%");
    expect(outlierMsg).not.toContain("（—）");

    const tnxTensionMsg = JA_BUNDLE.formatDiagnostic(
      {
        kind: "covariance_tension",
        severity: "warning",
        message: "raw",
        factors: ["TNX"],
        evidence: {
          mahalanobis_d: 6.0,
          dof: 4,
          horizon_weeks: 4,
          proposed_shock: 0.01,
          implied_shock: 0.0055,
          max_cond_z: 2.3
        }
      },
      fName
    );
    expect(tnxTensionMsg).toContain("+100 bps");
    expect(tnxTensionMsg).toContain("+55 bps");

    const shortBlownMsg = JA_BUNDLE.formatDiagnostic(
      {
        kind: "position_loss_exceeds_100pct",
        severity: "warning",
        message: "raw",
        factors: [],
        evidence: { ticker: "XLE", modeled_return: 1.25 }
      },
      fName
    );
    expect(shortBlownMsg).toContain("ショートポジション");
    expect(shortBlownMsg).toContain("+125.0%");
  });

  it("labels inline-completed CoherencePanel and exports Phase 58 CSV fields", () => {
    const res = baseScenarioResult({
      shock_completion: completionPayload(),
      pnl_uncertainty: {
        band_1sigma: 0.024,
        portfolio_idio_vol_weekly: 0.012,
        horizon_weeks: 4,
        idio_vol_method: "empirical_portfolio_residual"
      }
    });
    render(<CoherencePanel result={res} analogEvents={{}} factorMeta={{}} />);
    expect(screen.getByText("3y-covariance completed reference")).toBeInTheDocument();
    expect(
      screen.getByText(/Headline P&L is priced directly from the LLM shock vector/)
    ).toBeInTheDocument();

    const files = buildResultsCsvBundle({
      envelope: { result: res, analog_events: {}, cache_key: "ck-1", reproducibility: null },
      factorMeta: {},
      nav: null
    });
    const summary = files.find((f) => f.filename === "summary.csv");
    const drivers = files.find((f) => f.filename === "drivers-and-attribution.csv");
    expect(summary?.rows).toContainEqual(["idio_vol_method", "empirical_portfolio_residual"]);
    expect(summary?.rows).toContainEqual(["plausibility_band", "typical"]);
    expect(summary?.rows).toContainEqual(["plausibility_student_t_p", 0.185]);
    expect(drivers?.headers).toContain("envelope_min");
    expect(drivers?.headers).toContain("envelope_max");
  });
});
