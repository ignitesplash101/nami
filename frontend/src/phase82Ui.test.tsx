import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "./i18n";
import { ScenarioPanel } from "./panels/ScenarioPanel";
import { AdjustmentPanel } from "./AdjustmentPanel";
import { AdminReportsArea, type OpenAnalysisTarget } from "./panels/AdminReportsArea";
import { AnalysisChartCard } from "./ask/AnalysisChartCard";
import type { AnalysisChartSpec, PositionSizingResult } from "./ask/askApi";
import type { ScenarioExecutionMode, ScenarioResult } from "./types";

afterEach(() => cleanup());

const SAMPLE_SCENARIOS = [
  {
    key: "china_tariffs",
    name: "Tariff escalation",
    text: "Broad US-China tariff escalation triggers inflation and supply chain repricing."
  },
  {
    key: "covid",
    name: "Pandemic shock",
    text: "Global pandemic lockdowns shock equities and implied volatility."
  }
];

describe("Phase 82 Section A — Honest cost disclosure and deterministic preset toggle", () => {
  it("never labels default narrative preset as $0 Deterministic preset; switches honestly when Fixed-shock replay ($0) is explicitly chosen", () => {
    let mode: ScenarioExecutionMode = "metered_ai";
    const onChangeMode = vi.fn((next: ScenarioExecutionMode) => {
      mode = next;
    });
    const onRun = vi.fn();

    const { rerender } = render(
      <LanguageProvider>
        <ScenarioPanel
          access={{
            access_mode: "admin",
            admin_available: true,
            permissions: {
              custom_portfolio: true,
              free_text_scenario: true,
              narrative_decomposition: true
            },
            latest_market_date: "2026-12-11"
          }}
          scenarios={SAMPLE_SCENARIOS}
          scenarioKey="china_tariffs"
          scenarioDraftMode="sample"
          onSelectScenario={() => {}}
          onSetCustomMode={() => {}}
          scenarioText={SAMPLE_SCENARIOS[0].text}
          setScenarioText={() => {}}
          selectedScenario={SAMPLE_SCENARIOS[0]}
          isRunning={false}
          onRun={onRun}
          asOfDate="2026-12-11"
          setAsOfDate={() => {}}
          latestClose="2026-12-11"
          presetExecutionMode={mode}
          onChangePresetExecutionMode={onChangeMode}
        />
      </LanguageProvider>
    );

    const badge = screen.getByTestId("scenario-cost-disclosure");
    expect(badge.textContent).not.toMatch(/\$0|Deterministic preset/i);
    expect(badge.textContent).toMatch(/May use service AI on cache miss/i);
    expect(badge.textContent).toMatch(/no end-user charge/i);

    // Explicit separate choice for server-guaranteed $0 fixed-shock replay
    fireEvent.click(screen.getByRole("radio", { name: /Fixed-shock replay \(\$0/i }));
    expect(onChangeMode).toHaveBeenCalledWith("deterministic_preset");

    rerender(
      <LanguageProvider>
        <ScenarioPanel
          access={{
            access_mode: "admin",
            admin_available: true,
            permissions: {
              custom_portfolio: true,
              free_text_scenario: true,
              narrative_decomposition: true
            },
            latest_market_date: "2026-12-11"
          }}
          scenarios={SAMPLE_SCENARIOS}
          scenarioKey="china_tariffs"
          scenarioDraftMode="sample"
          onSelectScenario={() => {}}
          onSetCustomMode={() => {}}
          scenarioText={SAMPLE_SCENARIOS[0].text}
          setScenarioText={() => {}}
          selectedScenario={SAMPLE_SCENARIOS[0]}
          isRunning={false}
          onRun={onRun}
          asOfDate="2026-12-11"
          setAsOfDate={() => {}}
          latestClose="2026-12-11"
          presetExecutionMode="deterministic_preset"
          onChangePresetExecutionMode={onChangeMode}
        />
      </LanguageProvider>
    );

    expect(screen.getByTestId("scenario-cost-disclosure").textContent).toMatch(
      /\$0.*Fixed-shock replay/i
    );
    expect(screen.getByRole("button", { name: /Run fixed-shock replay \(\$0\)/i })).toBeEnabled();

    // Ctrl+Enter triggers onRun cleanly
    fireEvent.keyDown(screen.getByLabelText(/Scenario text/i), {
      key: "Enter",
      ctrlKey: true
    });
    expect(onRun).toHaveBeenCalledTimes(1);

    // Switching to custom draft hides deterministic preset mode and never claims $0
    rerender(
      <LanguageProvider>
        <ScenarioPanel
          access={{
            access_mode: "admin",
            admin_available: true,
            permissions: {
              custom_portfolio: true,
              free_text_scenario: true,
              narrative_decomposition: true
            },
            latest_market_date: "2026-12-11"
          }}
          scenarios={SAMPLE_SCENARIOS}
          scenarioKey="china_tariffs"
          scenarioDraftMode="custom"
          onSelectScenario={() => {}}
          onSetCustomMode={() => {}}
          scenarioText="Custom tariff narrative for stress testing."
          setScenarioText={() => {}}
          selectedScenario={SAMPLE_SCENARIOS[0]}
          isRunning={false}
          onRun={onRun}
          asOfDate="2026-12-11"
          setAsOfDate={() => {}}
          latestClose="2026-12-11"
          presetExecutionMode="deterministic_preset"
          onChangePresetExecutionMode={onChangeMode}
        />
      </LanguageProvider>
    );
    expect(screen.queryByRole("radiogroup", { name: /Preset execution mode/i })).toBeNull();
    expect(screen.getByTestId("scenario-cost-disclosure").textContent).toMatch(/Uses service AI/i);
    expect(screen.getByTestId("scenario-cost-disclosure").textContent).not.toMatch(/\$0/);
  });

  it("discloses $0 No AI for manual slider recalculation vs Uses service AI for NL adjustments", () => {
    const result: ScenarioResult = {
      scenario_text: "Tariff escalation",
      market_date: "2026-12-11",
      portfolio_key: "us_tech",
      portfolio_name: "US Tech",
      portfolio_holdings: { NVDA: 0.5, MSFT: 0.5 },
      analogs_selected: [],
      factor_shocks: [{ factor: "SPY", shock: -0.08, reasoning: "Equity selloff" }],
      periphery_shocks: [],
      narrative: "Fixed shock",
      citations: [],
      factor_envelope: { SPY: { min: -0.25, median: -0.1, max: 0.05, count: 5 } },
      portfolio_pnl: {
        total_pnl: -0.09,
        by_factor_naive: { SPY: -0.09 },
        by_factor_conditional_shapley: null,
        by_factor_conditional_shapley_explicit: null,
        by_factor_conditional_shapley_grouped: null,
        by_ticker_factor: { NVDA: -0.05, MSFT: -0.04 },
        by_ticker_periphery: {},
        by_ticker_total: { NVDA: -0.05, MSFT: -0.04 }
      },
      narrative_shapley: null,
      adjustment_history: [],
      requested_as_of_date: "2026-12-11",
      narrative_mode: "deterministic_preset",
      selected_event_ids: []
    };
    render(
      <LanguageProvider>
        <AdjustmentPanel
          envelope={{
            result,
            cache_key: "det_test_1",
            analog_events: {},
            reproducibility: null
          }}
          canonicalSnapshot={result}
          factorMeta={{}}
          onResult={() => {}}
          prefillRerun={() => {}}
        />
      </LanguageProvider>
    );
    expect(screen.getByTestId("adjust-nl-cost-disclosure").textContent).toMatch(/Uses service AI/i);
    expect(screen.getByTestId("adjust-manual-cost-disclosure").textContent).toMatch(/\$0.*No AI/i);
  });
});

describe("Phase 82 Section B — Exact position selection vs calculation scope", () => {
  it("preserves Account B selection and explicitly discloses whole-book stress calculation scope in ScenarioPanel", () => {
    render(
      <LanguageProvider>
        <ScenarioPanel
          access={{
            access_mode: "admin",
            admin_available: true,
            permissions: {
              custom_portfolio: true,
              free_text_scenario: true,
              narrative_decomposition: true
            },
            latest_market_date: "2026-12-11"
          }}
          scenarios={SAMPLE_SCENARIOS}
          scenarioKey="china_tariffs"
          scenarioDraftMode="custom"
          onSelectScenario={() => {}}
          onSetCustomMode={() => {}}
          scenarioText="Targeted stress on PLTR exposure: sharp sector drawdown."
          setScenarioText={() => {}}
          selectedScenario={SAMPLE_SCENARIOS[0]}
          isRunning={false}
          onRun={() => {}}
          asOfDate="2026-12-11"
          setAsOfDate={() => {}}
          latestClose="2026-12-11"
          activeBookName="Synthetic Household Core"
          workspaceFocus={{
            selection: {
              scopeKey: "saved:pf-synth-81",
              portfolioId: "pf-synth-81",
              positionId: "pos-pltr-b",
              accountId: "Account B",
              accountLabel: "Account B",
              ticker: "PLTR",
              weightPct: 0.048,
              dailyPnlText: "+¥21.6k",
              isPrivate: true
            },
            calculationScope: {
              kind: "whole_book_stress",
              accountsLabel: "Account A, Account B",
              portfolioLabel: "Synthetic Household Core"
            },
            origin: {
              area: "book",
              positionId: "pos-pltr-b"
            }
          }}
        />
      </LanguageProvider>
    );
    const scopeNote = screen.getByTestId("stress-calculation-scope");
    expect(scopeNote.textContent).toContain("Selected position · PLTR (Account B)");
    expect(scopeNote.textContent).toContain("Whole-book stress on Synthetic Household Core");
    expect(scopeNote.textContent).toContain("Account A, Account B");
    expect(scopeNote.textContent).toMatch(/does not filter the engine to one account/i);
  });
});

describe("Phase 82 Section D — Distinct saved comparisons & exact pinned reopening in Reports", () => {
  it("lists multiple saved comparisons inside one thread with distinct VERIFIED vs LIMIT FLIPPED badges and reopens exact comparison_id in its pinned currency", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(
      new Response(
        JSON.stringify({
          threads: [
            {
              analysis_id: "an_multi_1",
              title: "PLTR 29-share sizing · 3 markets",
              language: "en",
              active_run_id: "anrun_newer_unrelated",
              active_comparison_id: "cmp_verified",
              active_currency: "SGD",
              run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g", "anrun_newer_unrelated"],
              turns: [],
              comparisons: [
                {
                  comparison_id: "cmp_verified",
                  analysis_id: "an_multi_1",
                  baseline_run_id: "anrun_a",
                  target_run_id: "anrun_c",
                  run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
                  baseline_hash: "h1",
                  target_hash: "h2",
                  reporting_currency: "SGD",
                  active_tab: "holdings",
                  expand_other: false,
                  chart_version: 1,
                  verification_report: {
                    verification_status: "verified",
                    verification_summary: "Verified 29 shares in SGD",
                    predicted_vs_actual: [],
                    partial_failures: [],
                    currency: "SGD"
                  },
                  created_at: "2026-12-15T17:50:00Z",
                  updated_at: "2026-12-15T18:00:00Z"
                },
                {
                  comparison_id: "cmp_flipped",
                  analysis_id: "an_multi_1",
                  baseline_run_id: "anrun_a",
                  target_run_id: "anrun_c",
                  run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
                  baseline_hash: "h1",
                  target_hash: "h3",
                  reporting_currency: "SGD",
                  active_tab: "holdings",
                  expand_other: false,
                  chart_version: 1,
                  verification_report: {
                    verification_status: "limit_flipped",
                    verification_summary: "Rebound cap flipped on actual engine run",
                    predicted_vs_actual: [],
                    partial_failures: [],
                    currency: "SGD"
                  },
                  created_at: "2026-12-15T17:40:00Z",
                  updated_at: "2026-12-15T17:45:00Z"
                }
              ],
              version: 2,
              updated_at: "2026-12-15T18:00:00Z"
            }
          ],
          runs: []
        }),
        { status: 200, headers: { "Content-Type": "application/json" } }
      )
    );

    const opened: Array<string | OpenAnalysisTarget> = [];
    render(
      <LanguageProvider>
        <AdminReportsArea
          wealthSelector={{ portfolio_id: "pf-synth-81", reporting_currency: "JPY" }}
          activeScopeLabel="Synthetic Household Core"
          currency="JPY"
          compareNode={<div />}
          onOpenAnalysisThread={(target) => opened.push(target)}
        />
      </LanguageProvider>
    );

    await waitFor(() => {
      expect(screen.getByTestId("saved-decision-status-cmp_verified")).toHaveTextContent("VERIFIED");
      expect(screen.getByTestId("saved-decision-status-cmp_flipped")).toHaveTextContent("LIMIT FLIPPED");
    });

    const reopenButtons = screen.getAllByRole("button", { name: /Reopen pinned/i });
    expect(reopenButtons).toHaveLength(2);
    fireEvent.click(reopenButtons[1]);
    expect(opened[0]).toEqual({
      analysisId: "an_multi_1",
      comparisonId: "cmp_flipped",
      reportingCurrency: "SGD"
    });
  });
});

describe("Phase 82 Sections E & F — Failing-neighbor verdict isolation and per-account cash column", () => {
  it("never inherits green Feasible/Verified-pass badges when failing neighbor 28 shares is selected, and renders per-account after-cash totals", () => {
    const pt28 = {
      size_value: 28,
      size_unit: "shares",
      size_display: "28 shares",
      label: "28 shares",
      feasible: false,
      new_ticker_weight_pct: 27.2,
      new_proceeds_weight_pct: 7.8,
      per_market_effects: [
        {
          market_col_key: "m1",
          market_label: "AI capex unwind",
          market_regime: "loss",
          delta_reporting: 647.8,
          delta_display: "+S$647.80",
          rule_status: "fail",
          margin_display: "-S$2.20"
        },
        {
          market_col_key: "m2",
          market_label: "Synthetic rebound",
          market_regime: "gain",
          delta_reporting: -329.8,
          delta_display: "-S$329.80",
          rule_status: "pass",
          margin_display: "+S$20.20"
        }
      ],
      failed_reasons: ["AI capex unwind protects +S$647.80, below S$650.00 floor"],
      verification_basis: "pinned_additive_verified",
      meets_financial_limits: false,
      meets_size_constraints: true,
      on_step_grid: true,
      confirmable: false,
      account_legs: [
        {
          account_id: "acct_a",
          account_label: "Account A",
          starting_shares: 200,
          locked_shares: 180,
          available_shares: 20,
          delta_shares: -20,
          ending_shares: 180,
          step_shares: 10,
          gross_value_reporting: 2000,
          explicit_fee_reporting: 1,
          net_cash_delta_reporting: 1999,
          opening_cash_reporting: 3000,
          ending_cash_reporting: 4999,
          used: true,
          fee_known: true
        },
        {
          account_id: "acct_b",
          account_label: "Account B",
          starting_shares: 100,
          locked_shares: 90,
          available_shares: 10,
          delta_shares: -8,
          ending_shares: 92,
          step_shares: 1,
          gross_value_reporting: 800,
          explicit_fee_reporting: 2,
          net_cash_delta_reporting: 798,
          opening_cash_reporting: 2000,
          ending_cash_reporting: 2798,
          used: true,
          fee_known: true
        }
      ],
      fee_summary: {
        currency: "SGD",
        gross_transfer_reporting: 2800,
        total_fee_reporting: 3,
        net_cash_delta_reporting: 2797,
        opening_nav_reporting: 100000,
        post_fee_nav_reporting: 99997,
        fee_applied: true,
        fee_schedule_complete: true,
        gross_only_preview: false,
        fee_note: ""
      }
    };
    const pt29 = {
      ...pt28,
      size_value: 29,
      size_display: "29 shares",
      label: "29 shares",
      feasible: true,
      failed_reasons: [],
      confirmable: true,
      account_legs: [
        pt28.account_legs[0],
        {
          ...pt28.account_legs[1],
          delta_shares: -9,
          ending_shares: 91,
          gross_value_reporting: 900,
          net_cash_delta_reporting: 898,
          ending_cash_reporting: 2898
        }
      ],
      fee_summary: {
        ...pt28.fee_summary,
        gross_transfer_reporting: 2900,
        net_cash_delta_reporting: 2897
      }
    };
    const ps: PositionSizingResult = {
      status: "feasible",
      proof_status: "verified_pass",
      headline: "Trim 29 shares of PLTR meets all limits after fees",
      ticker: "PLTR",
      proceeds_ticker: "CASH-USD",
      direction: "trim",
      size_unit: "shares",
      increment: 1,
      objective: "smallest_change",
      currency: "SGD",
      verification_basis: "pinned_additive_verified",
      preconditions: { passed: true, method: "pinned_additive_verified", reasons: [], missing_inputs: [] },
      current_example_size: 30,
      current_example_feasible: false,
      continuous_min: 28.6,
      continuous_max: 29.4,
      discrete_min: 29,
      discrete_max: 29,
      feasible_sizes: [29],
      all_bounds: [],
      lower_binding_constraint: {
        rule_id: "r1",
        rule_label: "Sell-off floor",
        market_col_key: "m1",
        market_label: "AI capex unwind",
        kind: "min_savings",
        bound_side: "lower",
        continuous_size: 28.6,
        discrete_size: 29,
        is_binding: true,
        equation: ">= S$650"
      },
      upper_binding_constraint: {
        rule_id: "r2",
        rule_label: "Rebound cap",
        market_col_key: "m2",
        market_label: "Synthetic rebound",
        kind: "max_upside_cost",
        bound_side: "upper",
        continuous_size: 29.4,
        discrete_size: 29,
        is_binding: true,
        equation: "<= S$350"
      },
      recommended_point: pt29,
      selected_preview: pt28,
      neighbor_comparisons: [pt28, pt29],
      adjacent_excluded: [],
      relaxation_suggestions: [],
      confirmable: false,
      summary_markdown: "",
      warnings: []
    };
    const matrix = {
      row_dimension_label: "Portfolio",
      col_dimension_label: "Market",
      rows: [
        { key: "r_full", label: "Full book" },
        { key: "r_trim", label: "Trim PLTR" }
      ],
      cols: [
        { key: "m1", label: "AI capex unwind" },
        { key: "m2", label: "Synthetic rebound" }
      ],
      cells: [
        { row_idx: 0, col_idx: 0, row_key: "r_full", row_label: "Full book", col_key: "m1", col_label: "AI capex unwind", run_id: "anrun_a", available: true, status: "present" as const, pnl_pct: -0.182, pnl_reporting: -18200 },
        { row_idx: 0, col_idx: 1, row_key: "r_full", row_label: "Full book", col_key: "m2", col_label: "Synthetic rebound", run_id: "anrun_f", available: true, status: "present" as const, pnl_pct: 0.091, pnl_reporting: 9100 },
        { row_idx: 1, col_idx: 0, row_key: "r_trim", row_label: "Trim PLTR", col_key: "m1", col_label: "AI capex unwind", run_id: "anrun_c", available: true, status: "present" as const, pnl_pct: -0.175, pnl_reporting: -17500 },
        { row_idx: 1, col_idx: 1, row_key: "r_trim", row_label: "Trim PLTR", col_key: "m2", col_label: "Synthetic rebound", run_id: "anrun_g", available: true, status: "present" as const, pnl_pct: 0.088, pnl_reporting: 8800 }
      ],
      reference_row_idx: 0,
      portfolio_effects_by_col: [],
      shock_effects_by_row: [],
      comparability_warnings: [],
      confounding_warnings: [],
      missing_cells_count: 0
    };
    const spec: AnalysisChartSpec = {
      spec_version: "nami-chart-v1",
      chart_id: "cht_p82_f",
      run_id: "anrun_a",
      chart_type: "scenario_comparison",
      chart_version: 3,
      compared_run_ids: ["anrun_a", "anrun_c", "anrun_f", "anrun_g"],
      title: "PLTR sizing",
      subtitle: "4 cases · 4W",
      reporting_currency: "SGD",
      units: "pct_and_reporting",
      aggregation: "all_holdings",
      language: "en",
      precision: 2,
      ordering: "abs_delta",
      color_semantics: "change_waterfall",
      series: [],
      waterfall_bars: [
        {
          id: "PLTR",
          label: "PLTR",
          start_pct: 0,
          end_pct: 0.007,
          delta_pct: 0.007,
          delta_reporting: 700,
          is_residual: false,
          is_total: false,
          is_proxy: false
        }
      ],
      value_domain: [-0.2, 0.1],
      scatter_points: [],
      table_columns: [],
      table_rows: [],
      warnings: [],
      deep_link_path: "",
      provenance: {
        run_id: "anrun_a",
        scope_label: "Synthetic",
        reporting_currency: "SGD",
        horizon: "4w",
        model_version: "0.3.0",
        data_complete: true,
        valuation_unresolved: false,
        unknown_value_count: 0,
        stale_or_missing_count: 0,
        presentation_only_fx_translated: false,
        excluded_balance_count: 0,
        effective_pricing_date: "2026-12-11",
        effective_factor_date: "2026-12-07",
        disclaimer: "Hypothetical research tool only."
      },
      comparison_bridge: {
        comparison_id: "cmp_p82_f",
        baseline_run_id: "anrun_a",
        target_run_id: "anrun_c",
        baseline_label: "Full",
        target_label: "Trim",
        baseline_pnl_pct: -0.182,
        target_pnl_pct: -0.175,
        delta_pnl_pct: 0.007,
        active_group_by: "holding",
        direction_note: "",
        other_expanded: false,
        other_children: [],
        has_shapley: false,
        only_shocks_changed: false,
        comparison_mode: "matrix",
        matrix,
        position_sizing: ps
      }
    };

    render(
      <LanguageProvider>
        <AnalysisChartCard spec={spec} />
      </LanguageProvider>
    );

    const statusPill = screen.getByTestId("sizing-status-pill");
    expect(statusPill.textContent).toBe("Preview fails");
    expect(statusPill.className).toContain("down");
    expect(statusPill.className).not.toContain("up");

    const proofPill = screen.getByTestId("sizing-proof-pill");
    expect(proofPill.textContent).toBe("Selected candidate fails");
    expect(proofPill.className).toContain("down");
    expect(proofPill.className).not.toContain("up");

    const leadSummary = screen.getByTestId("sizing-lead-summary");
    expect(leadSummary.textContent).toContain("AI capex unwind protects +S$647.80, below S$650.00 floor");

    const acctBreakdown = screen.getByTestId("sizing-account-breakdown");
    expect(acctBreakdown.textContent).toContain("After cash");
    expect(acctBreakdown.textContent).toContain("S$4,999.00");
    expect(acctBreakdown.textContent).toContain("S$2,798.00");
    expect(acctBreakdown.textContent).toContain("S$7,797.00");
  });
});
