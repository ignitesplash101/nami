/** Phase 78 Frontend Unit & Accessibility Tests:
 * - Persistent editable limit summary bar (chips + remove + S$300 -> S$360 change pill + Saved/Preview + Undo + Reset)
 * - Zero upside allowance accepted in limits form (no defaults pre-filled)
 * - Visual Feasible Position Sizing interval SVG, selectable Lower/Upper boundary constraints,
 *   accessible numeric input + synced slider live preview (9.53% vs 10%), adjacent excluded checks,
 *   infeasible single-limit relaxation suggestions (never auto-applied), and preview-then-run
 *   "Test 9.53% in all 3 markets ($0)" confirmation workflow
 * - Enriched CSV export carrying limit changes, sub-cent borderline precision (never S$0.00), and sizing evidence. */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import { AnalysisChartCard } from "./AnalysisChartCard";
import type {
  AnalysisChartSpec,
  AnalysisComparisonResponse,
  ComparisonMatrixView,
  ComparisonThresholdEvaluation,
  PositionSizingResult
} from "./askApi";
import { buildChartCsvContent } from "./exportChartPng";

afterEach(cleanup);

function makePhase78Fixture(opts?: {
  sizingStatus?: "feasible" | "infeasible";
  isPreview?: boolean;
  borderline?: boolean;
}): {
  spec: AnalysisChartSpec;
  comparison: AnalysisComparisonResponse;
} {
  const sizingStatus = opts?.sizingStatus ?? "feasible";
  const isPreview = opts?.isPreview ?? false;
  const borderline = opts?.borderline ?? false;

  const thresholdEval: ComparisonThresholdEvaluation = {
    overall_status: "fail",
    headline: borderline
      ? "No. Rebound upside cost S$349.5609 exceeded your S$349.56 limit by less than S$0.01 (S$0.0009)."
      : "No. Rates and FX edit saved S$682.60 (short of your S$690.00 floor by S$7.40). Updated rebound cap: S$300.00 → S$360.00.",
    reference_portfolio_label: "Full book",
    alternate_portfolio_label: "Trim PLTR 10% -> CASH-USD",
    rules: [
      {
        rule_id: "selloff_protection",
        label: "Minimum sell-off loss avoided",
        kind: "min_savings",
        market_role: "selloff",
        threshold_value: 690,
        currency: "SGD",
        unit: "reporting_money",
        comparator: ">=",
        enabled: true
      },
      {
        rule_id: "rebound_upside_cap",
        label: "Maximum rebound upside given up",
        kind: "max_upside_cost",
        market_role: "rebound",
        threshold_value: borderline ? 349.56 : 360,
        currency: "SGD",
        unit: "reporting_money",
        comparator: "<=",
        enabled: true
      }
    ],
    checks: [
      {
        rule_id: "selloff_protection",
        label: "Minimum sell-off loss avoided",
        kind: "min_savings",
        market_col_key: "c_ai",
        market_label: "AI capex unwind",
        baseline_run_id: "anrun_a",
        alternate_run_id: "anrun_c",
        status: "pass",
        observed_value: 697.2375258,
        threshold_value: 690,
        margin: 7.2375258,
        unit: "reporting_money",
        currency: "SGD",
        original_threshold_value: 690,
        original_currency: "SGD",
        observed_display: "+S$697.24",
        threshold_display: "≥ S$690.00",
        margin_display: "+S$7.24"
      },
      {
        rule_id: "selloff_protection",
        label: "Minimum sell-off loss avoided",
        kind: "min_savings",
        market_col_key: "c_rfx",
        market_label: "Rates and FX edit",
        baseline_run_id: "anrun_b",
        alternate_run_id: "anrun_d",
        status: "fail",
        observed_value: 682.6003614,
        threshold_value: 690,
        margin: -7.3996386,
        unit: "reporting_money",
        currency: "SGD",
        original_threshold_value: 690,
        original_currency: "SGD",
        observed_display: "+S$682.60",
        threshold_display: "≥ S$690.00",
        margin_display: "−S$7.40"
      },
      {
        rule_id: "rebound_upside_cap",
        label: "Maximum rebound upside given up",
        kind: "max_upside_cost",
        market_col_key: "c_reb",
        market_label: "Synthetic rebound",
        baseline_run_id: "anrun_f",
        alternate_run_id: "anrun_g",
        status: borderline ? "fail" : "pass",
        observed_value: borderline ? 349.5609425 : 350.2654364,
        threshold_value: borderline ? 349.56 : 360,
        margin: borderline ? -0.0009425 : 9.7345636,
        unit: "reporting_money",
        currency: "SGD",
        original_threshold_value: borderline ? 349.56 : 360,
        original_currency: "SGD",
        observed_display: borderline ? "S$349.5609" : "S$350.27",
        threshold_display: borderline ? "≤ S$349.56" : "≤ S$360.00",
        margin_display: borderline ? "−less than S$0.01 (−S$0.0009)" : "+S$9.73"
      }
    ],
    failed_checks_count: borderline ? 2 : 1,
    passed_checks_count: borderline ? 1 : 2,
    not_evaluable_checks_count: 0,
    has_known_failure_with_incomplete_coverage: false,
    limit_changes: [
      {
        rule_id: "rebound_upside_cap",
        label: "Maximum rebound upside given up",
        action: "updated",
        before_display: "S$300.00",
        after_display: "S$360.00",
        before_value: 300,
        after_value: 360,
        currency: "SGD"
      }
    ],
    settings_version: 3,
    is_preview: isPreview,
    can_undo: true,
    currency: "SGD",
    borderline_notes: [],
    missing_cases: []
  };

  const positionSizing: PositionSizingResult =
    sizingStatus === "feasible"
      ? {
          status: "feasible",
          ticker: "PLTR",
          proceeds_ticker: "CASH-USD",
          size_unit: "pct_of_holding",
          increment: 0.01,
          objective: "smallest_change",
          current_example_size: 10.0,
          current_example_feasible: false,
          continuous_min: 9.522409,
          continuous_max: 9.992422,
          discrete_min: 9.53,
          discrete_max: 9.99,
          lower_binding_constraint: {
            rule_id: "selloff_protection",
            rule_label: "Save >= S$650",
            market_col_key: "c_rfx",
            market_label: "Rates and FX edit",
            kind: "min_savings",
            bound_side: "lower",
            continuous_size: 9.522409,
            discrete_size: 9.53,
            is_binding: true,
            equation: "x >= 10 × 650 / 682.600361 = 9.522409% -> 9.53%"
          },
          upper_binding_constraint: {
            rule_id: "rebound_upside_cap",
            rule_label: "Give up <= S$350",
            market_col_key: "c_reb",
            market_label: "Synthetic rebound",
            kind: "max_upside_cost",
            bound_side: "upper",
            continuous_size: 9.992422,
            discrete_size: 9.99,
            is_binding: true,
            equation: "x <= 10 × 350 / 350.265436 = 9.992422% -> 9.99%"
          },
          all_bounds: [],
          recommended_point: {
            size_value: 9.53,
            size_unit: "pct_of_holding",
            size_display: "9.53%",
            label: "Smallest feasible",
            feasible: true,
            new_ticker_weight_pct: 27.141,
            new_proceeds_weight_pct: 2.859,
            per_market_effects: [
              {
                market_col_key: "c_ai",
                market_label: "AI capex unwind",
                market_regime: "selloff",
                delta_reporting: 664.467362,
                delta_display: "+S$664.47",
                baseline_example_delta_reporting: 697.237526,
                baseline_example_delta_display: "+S$697.24",
                rule_status: "pass"
              },
              {
                market_col_key: "c_rfx",
                market_label: "Rates and FX edit",
                market_regime: "selloff",
                delta_reporting: 650.518144,
                delta_display: "+S$650.52",
                baseline_example_delta_reporting: 682.600361,
                baseline_example_delta_display: "+S$682.60",
                rule_status: "pass"
              },
              {
                market_col_key: "c_reb",
                market_label: "Synthetic rebound",
                market_regime: "rebound",
                delta_reporting: -333.802961,
                delta_display: "−S$333.80",
                baseline_example_delta_reporting: -350.265436,
                baseline_example_delta_display: "−S$350.27",
                rule_status: "pass"
              }
            ],
            failed_reasons: [],
            verification_basis: "pinned_additive_verified"
          },
          current_example_point: {
            size_value: 10.0,
            size_unit: "pct_of_holding",
            size_display: "10.00%",
            label: "Current 10%",
            feasible: false,
            new_ticker_weight_pct: 27.0,
            new_proceeds_weight_pct: 3.0,
            per_market_effects: [
              {
                market_col_key: "c_ai",
                market_label: "AI capex unwind",
                market_regime: "selloff",
                delta_reporting: 697.237526,
                delta_display: "+S$697.24",
                baseline_example_delta_reporting: 697.237526
              },
              {
                market_col_key: "c_rfx",
                market_label: "Rates and FX edit",
                market_regime: "selloff",
                delta_reporting: 682.600361,
                delta_display: "+S$682.60",
                baseline_example_delta_reporting: 682.600361
              },
              {
                market_col_key: "c_reb",
                market_label: "Synthetic rebound",
                market_regime: "rebound",
                delta_reporting: -350.265436,
                delta_display: "−S$350.27",
                baseline_example_delta_reporting: -350.265436
              }
            ],
            failed_reasons: ["Rebound cost S$350.27 exceeds S$350.00"],
            verification_basis: "pinned_additive_verified"
          },
          adjacent_excluded: [
            {
              size_value: 9.52,
              size_unit: "pct_of_holding",
              size_display: "9.52%",
              label: "Just below min",
              feasible: false,
              new_ticker_weight_pct: 27.144,
              new_proceeds_weight_pct: 2.856,
              per_market_effects: [],
              failed_reasons: ["Rates and FX edit saves S$649.84 < S$650.00"],
              verification_basis: "pinned_additive_verified"
            },
            {
              size_value: 10.0,
              size_unit: "pct_of_holding",
              size_display: "10.00%",
              label: "Just above max",
              feasible: false,
              new_ticker_weight_pct: 27.0,
              new_proceeds_weight_pct: 3.0,
              per_market_effects: [],
              failed_reasons: ["Synthetic rebound costs S$350.27 > S$350.00"],
              verification_basis: "pinned_additive_verified"
            }
          ],
          relaxation_suggestions: [],
          preconditions: {
            passed: true,
            method: "pinned_additive_verified",
            reference_size_pct: 10.0,
            reference_ticker_weight_pct: 30.0,
            alternate_ticker_weight_pct: 27.0,
            proceeds_ticker: "CASH-USD",
            reasons: [],
            missing_inputs: []
          },
          multi_market_test_offer: {
            ticker: "PLTR",
            proceeds_ticker: "CASH-USD",
            size_value: 9.53,
            size_unit: "pct_of_holding",
            size_display: "9.53%",
            proposed_weights: { PLTR: 0.27141, NVDA: 0.3, MSFT: 0.25, VTI: 0.15, "CASH-USD": 0.02859 },
            position_diff_summary: "PLTR: 30.000% → 27.141%, CASH-USD: 0.000% → 2.859%",
            child_market_plans: [
              {
                market_col_key: "c_ai",
                market_label: "AI capex unwind",
                parent_run_id: "anrun_a",
                parent_label: "AI capex unwind",
                preserved_locks: [],
                effective_date: "2026-12-11",
                branch_label: "AI capex unwind · PLTR -9.53%"
              },
              {
                market_col_key: "c_rfx",
                market_label: "Rates and FX edit",
                parent_run_id: "anrun_b",
                parent_label: "Rates and FX edit",
                preserved_locks: ["USDJPY", "TNX"],
                effective_date: "2026-12-11",
                branch_label: "Rates and FX edit · PLTR -9.53%"
              },
              {
                market_col_key: "c_reb",
                market_label: "Synthetic rebound",
                parent_run_id: "anrun_f",
                parent_label: "Synthetic rebound",
                preserved_locks: [],
                effective_date: "2026-12-11",
                branch_label: "Synthetic rebound · PLTR -9.53%"
              }
            ],
            preserves_comparison_id: "ancmp_p78",
            estimated_cost_usd: 0,
            action_mode: "test_size_across_markets",
            action_prompt: "Test 9.53% in all 3 markets"
          },
          headline: "Feasible PLTR trim range: 9.53%–9.99% of holding (smallest: 9.53%).",
          summary_markdown: "Feasible range 9.53%–9.99%",
          currency: "SGD",
          verification_basis: "pinned_additive_verified",
          warnings: []
        }
      : {
          status: "infeasible",
          ticker: "PLTR",
          proceeds_ticker: "CASH-USD",
          size_unit: "pct_of_holding",
          increment: 0.01,
          objective: "smallest_change",
          current_example_size: 10.0,
          current_example_feasible: false,
          continuous_min: 9.522409,
          continuous_max: 8.564933,
          discrete_min: null,
          discrete_max: null,
          all_bounds: [],
          adjacent_excluded: [],
          relaxation_suggestions: [
            {
              rule_id: "rebound_upside_cap",
              rule_label: "Max rebound cost",
              market_label: "Synthetic rebound",
              current_limit_value: 300,
              current_limit_display: "S$300.00",
              suggested_limit_value: 333.81,
              suggested_limit_display: "S$333.81",
              delta_value: 33.81,
              delta_display: "+S$33.81",
              resulting_size_value: 9.53,
              resulting_size_display: "9.53%",
              explanation: "Raise rebound cap from S$300.00 to S$333.81 (+S$33.81) so 9.53% passes."
            }
          ],
          preconditions: {
            passed: true,
            method: "pinned_additive_verified",
            reference_size_pct: 10.0,
            reference_ticker_weight_pct: 30.0,
            alternate_ticker_weight_pct: 27.0,
            proceeds_ticker: "CASH-USD",
            reasons: [],
            missing_inputs: []
          },
          headline: "No PLTR trim size satisfies both S$650 sell-off floor (min 9.53%) and S$300 rebound cap (max 8.56%).",
          summary_markdown: "Infeasible: 9.53% > 8.56%",
          currency: "SGD",
          verification_basis: "pinned_additive_verified",
          warnings: []
        };

  const matrix: ComparisonMatrixView = {
    row_dimension_label: "Portfolio",
    col_dimension_label: "Market",
    rows: [
      { key: "r_full", label: "Full book" },
      { key: "r_trim", label: "Trim PLTR 10% -> CASH-USD" }
    ],
    cols: [
      { key: "c_ai", label: "AI capex unwind" },
      { key: "c_rfx", label: "Rates and FX edit" },
      { key: "c_reb", label: "Synthetic rebound" }
    ],
    cells: [
      { row_idx: 0, col_idx: 0, row_key: "r_full", row_label: "Full book", col_key: "c_ai", col_label: "AI capex unwind", run_id: "anrun_a", available: true, status: "present", pnl_pct: -0.1821, pnl_reporting: -18212.38 },
      { row_idx: 0, col_idx: 1, row_key: "r_full", row_label: "Full book", col_key: "c_rfx", col_label: "Rates and FX edit", run_id: "anrun_b", available: true, status: "present", pnl_pct: -0.1813, pnl_reporting: -18136.0 },
      { row_idx: 0, col_idx: 2, row_key: "r_full", row_label: "Full book", col_key: "c_reb", col_label: "Synthetic rebound", run_id: "anrun_f", available: true, status: "present", pnl_pct: 0.0912, pnl_reporting: 9122.65 },
      { row_idx: 1, col_idx: 0, row_key: "r_trim", row_label: "Trim PLTR 10% -> CASH-USD", col_key: "c_ai", col_label: "AI capex unwind", run_id: "anrun_c", available: true, status: "present", pnl_pct: -0.1752, pnl_reporting: -17515.14 },
      { row_idx: 1, col_idx: 1, row_key: "r_trim", row_label: "Trim PLTR 10% -> CASH-USD", col_key: "c_rfx", col_label: "Rates and FX edit", run_id: "anrun_d", available: true, status: "present", pnl_pct: -0.1745, pnl_reporting: -17453.4 },
      { row_idx: 1, col_idx: 2, row_key: "r_trim", row_label: "Trim PLTR 10% -> CASH-USD", col_key: "c_reb", col_label: "Synthetic rebound", run_id: "anrun_g", available: true, status: "present", pnl_pct: 0.0877, pnl_reporting: 8772.39 }
    ],
    reference_row_idx: 0,
    portfolio_effects_by_col: [
      {
        key: "c_ai",
        label: "AI capex unwind",
        from_run_id: "anrun_a",
        to_run_id: "anrun_c",
        delta_pct: 0.00697238,
        delta_reporting: 697.24,
        available: true,
        col_idx: 0,
        explanation: "Avoided S$697.24 of loss"
      },
      {
        key: "c_rfx",
        label: "Rates and FX edit",
        from_run_id: "anrun_b",
        to_run_id: "anrun_d",
        delta_pct: 0.006826,
        delta_reporting: 682.6,
        available: true,
        col_idx: 1,
        explanation: "Avoided S$682.60 of loss"
      },
      {
        key: "c_reb",
        label: "Synthetic rebound",
        from_run_id: "anrun_f",
        to_run_id: "anrun_g",
        delta_pct: -0.00350265,
        delta_reporting: -350.27,
        available: true,
        col_idx: 2,
        explanation: "Gave up S$350.27 of rebound gain"
      }
    ],
    shock_effects_by_row: [],
    threshold_evaluation: thresholdEval,
    comparability_warnings: [],
    confounding_warnings: [],
    missing_cells_count: 0
  };

  const spec: AnalysisChartSpec = {
    spec_version: "nami-chart-v1",
    chart_id: "ch_p78",
    chart_type: "scenario_comparison",
    chart_version: 2,
    run_id: "anrun_c",
    compared_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
    title: "Scenario Trade-Offs & Sizing (SGD)",
    subtitle: "6 selected cases · 4W · Pinned 2026-12-11",
    reporting_currency: "SGD",
    units: "pct_and_reporting",
    aggregation: "all_holdings",
    language: "en",
    value_domain: [-0.01, 0.01],
    precision: 2,
    ordering: "abs_delta",
    color_semantics: "change_waterfall",
    series: [],
    waterfall_bars: [
      {
        id: "PLTR",
        label: "PLTR",
        start_pct: 0,
        end_pct: 0.00697238,
        delta_pct: 0.00697238,
        delta_reporting: 697.2375,
        is_residual: false,
        is_total: false,
        is_proxy: false
      },
      {
        id: "__TOTAL__",
        label: "Net Change (C − A)",
        start_pct: 0,
        end_pct: 0.00697238,
        delta_pct: 0.00697238,
        delta_reporting: 697.2375,
        is_residual: false,
        is_total: true,
        is_proxy: false
      }
    ],
    scatter_points: [],
    comparison_bridge: {
      comparison_id: "ancmp_p78",
      baseline_run_id: "anrun_a",
      target_run_id: "anrun_c",
      reference_run_id: "anrun_a",
      baseline_label: "Full book · AI capex unwind",
      target_label: "Trim · AI capex unwind",
      baseline_pnl_pct: -0.1821,
      target_pnl_pct: -0.1752,
      delta_pnl_pct: 0.006972,
      baseline_pnl_reporting: -18212.38,
      target_pnl_reporting: -17515.14,
      delta_pnl_reporting: 697.24,
      active_group_by: "holding",
      direction_note: "Allocation change under identical shocks",
      other_expanded: false,
      other_children: [],
      has_shapley: false,
      only_shocks_changed: false,
      comparison_mode: "matrix",
      ordered_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
      matrix,
      threshold_evaluation: thresholdEval,
      position_sizing: positionSizing
    },
    table_columns: ["Item", "Change (SGD)"],
    table_rows: [["PLTR", "+S$697.24"]],
    warnings: [],
    provenance: {
      run_id: "anrun_c",
      scope_label: "Synthetic SGD Book",
      reporting_currency: "SGD",
      effective_pricing_date: "2026-12-11",
      effective_fx_date: "2026-12-11",
      effective_factor_date: "2026-12-07",
      horizon: "4W",
      model_version: "0.3.0",
      valuation_unresolved: false,
      proxy_coverage_pct: 0,
      unmodeled_exposure_pct: 0,
      unknown_value_count: 0,
      stale_or_missing_count: 0,
      presentation_only_fx_translated: false,
      disclaimer: "Hypothetical stress explorer; educational/research use only."
    },
    deep_link_path: "/?analysis=an_p78&cmp=ancmp_p78"
  };

  const comparison: AnalysisComparisonResponse = {
    comparison_id: "ancmp_p78",
    analysis_id: "an_p78",
    comparison_mode: "matrix",
    ordered_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
    reference_run_id: "anrun_a",
    baseline_run_id: "anrun_a",
    target_run_id: "anrun_c",
    reporting_currency: "SGD",
    runs: [],
    matrix,
    threshold_evaluation: thresholdEval,
    position_sizing: positionSizing,
    driver_differences: [],
    chart: spec,
    summary_markdown: thresholdEval.headline,
    facts: [],
    warnings: []
  };

  return { spec, comparison };
}

describe("Phase 78 UI — Persistent Limits, Feasible Position Sizing, Live Preview & Exports", () => {
  it("renders editable limit summary, change highlight, Undo, zero-allowance form, feasible sizing SVG, selectable bounds, live preview, and multi-market preview-then-run", () => {
    const { spec, comparison } = makePhase78Fixture({ sizingStatus: "feasible" });
    const onChangeView = vi.fn();
    const onTestMarkets = vi.fn();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p78"
          comparison={comparison}
          onChangeComparisonView={onChangeView}
          onTestSizeAcrossMarkets={onTestMarkets}
        />
      </LanguageProvider>
    );

    // 1. Editable Limit Summary Bar: active chips, change pill (S$300 -> S$360), Undo button
    expect(screen.getByTestId("active-limit-chip-selloff_protection")).toBeTruthy();
    expect(screen.getByTestId("active-limit-chip-rebound_upside_cap")).toBeTruthy();
    expect(screen.getByTestId("limit-change-pill").textContent).toContain("S$300.00 → S$360.00");

    // Click Undo limit edit
    fireEvent.click(screen.getByTestId("btn-undo-limits"));
    expect(onChangeView).toHaveBeenCalledWith(
      expect.objectContaining({
        persist: true,
        thresholdMutation: expect.objectContaining({ op: "undo", expected_settings_version: 3 })
      })
    );

    // Zero upside allowance (0) is accepted when saving from the limits form!
    fireEvent.click(screen.getByTestId("btn-toggle-limits"));
    const inputs = screen.getByTestId("user-limits-form").querySelectorAll('input[type="number"]');
    expect((inputs[0] as HTMLInputElement).value).toBe("");
    expect((inputs[1] as HTMLInputElement).value).toBe("");
    fireEvent.change(inputs[1], { target: { value: "0" } });
    fireEvent.click(screen.getByTestId("btn-save-limits"));
    expect(onChangeView).toHaveBeenCalledWith(
      expect.objectContaining({
        persist: true,
        thresholdMutation: expect.objectContaining({
          op: "update",
          rules: [expect.objectContaining({ kind: "max_upside_cost", threshold_value: 0 })]
        })
      })
    );

    // 2. Feasible Position Sizing SVG + Selectable Boundary Constraints
    expect(screen.getByTestId("feasible-sizing-panel")).toBeTruthy();
    expect(screen.getByTestId("feasible-sizing-svg")).toBeTruthy();
    fireEvent.click(screen.getByTestId("sizing-bound-lower"));
    expect(screen.getByTestId("sizing-bound-detail").textContent).toContain("9.522409%");
    fireEvent.click(screen.getByTestId("sizing-bound-upper"));
    expect(screen.getByTestId("sizing-bound-detail").textContent).toContain("9.992422%");

    // 3. Accessible Numeric Input + Synced Slider Live Preview (9.53% vs 10%)
    const numInput = screen.getByTestId("sizing-preview-input") as HTMLInputElement;
    const slider = screen.getByTestId("sizing-preview-slider") as HTMLInputElement;
    expect(numInput.value).toBe("9.53");
    expect(slider.value).toBe("9.53");
    expect(screen.getByTestId("sizing-preview-verdict").textContent).toContain("Meets all limits");
    expect(screen.getByTestId("sizing-preview-table").textContent).toContain("+S$664.47");
    expect(screen.getByTestId("sizing-preview-table").textContent).toContain("+S$650.52");
    expect(screen.getByTestId("sizing-preview-table").textContent).toContain("333.80");

    // Changing input to 10.00 updates preview verdict to "Fails limit" live
    fireEvent.change(numInput, { target: { value: "10" } });
    expect(screen.getByTestId("sizing-preview-verdict").textContent).toContain("Fails limit");

    // Adjacent excluded evidence displayed
    expect(screen.getByTestId("sizing-adjacent-excluded").textContent).toContain("9.52%");
    expect(screen.getByTestId("sizing-adjacent-excluded").textContent).toContain("10.00%");

    // 4. Preview-then-Run "Test in all 3 markets ($0)"
    fireEvent.click(screen.getByTestId("btn-jump-smallest"));
    expect(onTestMarkets).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("btn-preview-multi-market-test"));
    expect(screen.getByTestId("multi-market-test-preview").textContent).toContain("USDJPY, TNX");
    expect(onTestMarkets).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("btn-confirm-multi-market-test"));
    expect(onTestMarkets).toHaveBeenCalledWith(
      expect.objectContaining({
        ticker: "PLTR",
        size_value: 9.53,
        action_mode: "test_size_across_markets"
      })
    );
  });

  it("shows infeasible relaxation suggestions (not auto-applied) and exports sub-cent borderline & sizing evidence to CSV without S$0.00", () => {
    const { spec, comparison } = makePhase78Fixture({ sizingStatus: "infeasible", borderline: true });
    const onChangeView = vi.fn();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p78"
          comparison={comparison}
          onChangeComparisonView={onChangeView}
        />
      </LanguageProvider>
    );

    const relBox = screen.getByTestId("sizing-relaxation-suggestions");
    expect(relBox.textContent).toContain("S$333.81");
    expect(onChangeView).not.toHaveBeenCalled();

    // Enriched CSV contains sub-cent borderline wording (NEVER S$0.00), limit changes, and sizing bounds
    const csv = buildChartCsvContent(spec);
    expect(csv).toContain("# Threshold Verdict (FAIL):");
    expect(csv).toContain("less than S$0.01");
    expect(csv).not.toContain("by S$0.00");
    expect(csv).toContain("# Limit Change [UPDATED]");
    expect(csv).toContain("S$300.00 -> S$360.00");
    expect(csv).toContain("# Feasible Sizing (INFEASIBLE");
    expect(csv).toContain("# Relaxation Suggestion");
  });
});
