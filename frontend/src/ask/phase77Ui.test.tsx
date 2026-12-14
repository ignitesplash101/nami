/** Phase 77 Frontend Unit & Accessibility Tests:
 * - 6-case (2x3) Portfolio x Market Trade-Off Matrix, common zero-axis signed-effect SVG
 * - User-defined protection & upside limit verdict (FAIL / PASS / INCOMPLETE) with zero defaults
 * - Portfolio Cross-Market Summary (max regret, minimax regret, W/T/L, coverage)
 * - Show math drawer, Return to all markets, neutral copy, Conflict badge, and cell-local missing offer
 * - Enriched CSV export + dark-theme PNG `--text` CSS variable resolution. */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import { AnalysisChartCard } from "./AnalysisChartCard";
import type {
  AnalysisChartSpec,
  AnalysisComparisonResponse,
  ComparisonMatrixView,
  ComparisonThresholdEvaluation
} from "./askApi";
import { buildChartCsvContent } from "./exportChartPng";

afterEach(cleanup);

function makeSixCaseComparison(opts?: {
  status?: "fail" | "pass" | "incomplete";
  conflictCell?: boolean;
}): {
  spec: AnalysisChartSpec;
  comparison: AnalysisComparisonResponse;
} {
  const status = opts?.status ?? "fail";
  const missingG = status === "incomplete";
  const conflictCell = opts?.conflictCell ?? false;

  const missingOfferG = {
    label: "Trim PLTR 10% -> CASH-USD · Synthetic rebound",
    parent_run_id: "anrun_f",
    parent_label: "Synthetic rebound",
    portfolio_source_run_id: "anrun_c",
    portfolio_source_label: "Trim PLTR 10% -> CASH-USD",
    position_diff_summary: "PLTR 30% -> 27%, CASH-USD 0% -> 3%",
    preserved_locks: [],
    effective_date: "2026-12-11",
    estimated_cost_usd: 0,
    action_mode: "complete_matrix_cell",
    action_prompt: "Run missing trimmed rebound"
  };

  const thresholdEval: ComparisonThresholdEvaluation = {
    overall_status: status,
    headline:
      status === "pass"
        ? "Yes. The trim avoided S$696.14 and S$681.31 of losses while giving up S$349.56 of the rebound gain (within your S$350.00 limit by S$0.44)."
        : status === "incomplete"
          ? "Incomplete: the trimmed rebound case is missing. Both sell-offs saved S$696.14 and S$681.31."
          : "No. The trim avoided S$696.14 and S$681.31 of losses. It gave up S$349.56 of the rebound gain, exceeding your limit by S$49.56.",
    reference_portfolio_label: "Full book",
    alternate_portfolio_label: "Trim PLTR 10% -> CASH-USD",
    rules: [
      {
        rule_id: "min_save",
        label: "Save >= S$650 in sell-offs",
        kind: "min_savings",
        market_role: "selloff",
        threshold_value: 650,
        currency: "SGD",
        unit: "reporting_money"
      },
      {
        rule_id: "max_cost",
        label: status === "pass" ? "Give up <= S$350 in rebound" : "Give up <= S$300 in rebound",
        kind: "max_upside_cost",
        market_role: "rebound",
        threshold_value: status === "pass" ? 350 : 300,
        currency: "SGD",
        unit: "reporting_money"
      }
    ],
    checks: [
      {
        rule_id: "min_save",
        label: "Save >= S$650 in sell-offs",
        kind: "min_savings",
        market_col_key: "c_ai",
        market_label: "AI capex unwind",
        baseline_run_id: "anrun_a",
        alternate_run_id: "anrun_c",
        status: "pass",
        observed_value: 696.143,
        threshold_value: 650,
        margin: 46.143,
        unit: "reporting_money",
        currency: "SGD",
        original_threshold_value: 650,
        original_currency: "SGD",
        observed_display: "+S$696.14",
        threshold_display: "≥ S$650.00",
        margin_display: "+S$46.14",
        formula: "−S$17,509.12 − (−S$18,205.26) = +S$696.14 ≥ S$650.00"
      },
      {
        rule_id: "min_save",
        label: "Save >= S$650 in sell-offs",
        kind: "min_savings",
        market_col_key: "c_rfx",
        market_label: "Rates and FX edit",
        baseline_run_id: "anrun_b",
        alternate_run_id: "anrun_d",
        status: "pass",
        observed_value: 681.311,
        threshold_value: 650,
        margin: 31.311,
        unit: "reporting_money",
        currency: "SGD",
        original_threshold_value: 650,
        original_currency: "SGD",
        observed_display: "+S$681.31",
        threshold_display: "≥ S$650.00",
        margin_display: "+S$31.31",
        formula: "−S$17,432.38 − (−S$18,113.69) = +S$681.31 ≥ S$650.00"
      },
      {
        rule_id: "max_cost",
        label: status === "pass" ? "Give up <= S$350 in rebound" : "Give up <= S$300 in rebound",
        kind: "max_upside_cost",
        market_col_key: "c_reb",
        market_label: "Synthetic rebound",
        baseline_run_id: "anrun_f",
        alternate_run_id: missingG ? null : "anrun_g",
        status: missingG ? "not_evaluable" : status === "pass" ? "pass" : "fail",
        observed_value: missingG ? null : 349.561,
        threshold_value: status === "pass" ? 350 : 300,
        margin: missingG ? null : status === "pass" ? 0.439 : -49.561,
        unit: "reporting_money",
        currency: "SGD",
        original_threshold_value: status === "pass" ? 350 : 300,
        original_currency: "SGD",
        observed_display: missingG ? "Missing" : "S$349.56",
        threshold_display: status === "pass" ? "≤ S$350.00" : "≤ S$300.00",
        margin_display: missingG ? "—" : status === "pass" ? "+S$0.44" : "−S$49.56",
        formula: missingG ? null : "S$8,762.50 − S$9,112.06 = −S$349.56 (cost S$349.56)"
      }
    ],
    missing_cases: missingG ? [missingOfferG] : [],
    currency: "SGD",
    base_threshold_currency: "SGD",
    borderline_notes: []
  };

  const matrix: ComparisonMatrixView = {
    row_dimension_label: "Portfolio",
    col_dimension_label: "Markets",
    reference_row_idx: 0,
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
      {
        row_idx: 0,
        col_idx: 0,
        row_key: "r_full",
        row_label: "Full book",
        col_key: "c_ai",
        col_label: "AI capex unwind",
        run_id: "anrun_a",
        run_label: "A",
        distinguishable_label: "Full · AI capex unwind",
        pnl_pct: -0.1820526,
        pnl_reporting: -18205.26,
        available: true,
        status: conflictCell ? "conflict" : "present",
        conflict_run_ids: conflictCell ? ["anrun_a", "anrun_a_dup"] : [],
        missing_offer: null
      },
      {
        row_idx: 0,
        col_idx: 1,
        row_key: "r_full",
        row_label: "Full book",
        col_key: "c_rfx",
        col_label: "Rates and FX edit",
        run_id: "anrun_b",
        run_label: "B",
        distinguishable_label: "Full · Rates and FX edit",
        pnl_pct: -0.1811369,
        pnl_reporting: -18113.69,
        available: true,
        status: "present",
        missing_offer: null
      },
      {
        row_idx: 0,
        col_idx: 2,
        row_key: "r_full",
        row_label: "Full book",
        col_key: "c_reb",
        col_label: "Synthetic rebound",
        run_id: "anrun_f",
        run_label: "F",
        distinguishable_label: "Full · Synthetic rebound",
        pnl_pct: 0.0911206,
        pnl_reporting: 9112.06,
        available: true,
        status: "present",
        missing_offer: null
      },
      {
        row_idx: 1,
        col_idx: 0,
        row_key: "r_trim",
        row_label: "Trim PLTR 10% -> CASH-USD",
        col_key: "c_ai",
        col_label: "AI capex unwind",
        run_id: "anrun_c",
        run_label: "C",
        distinguishable_label: "Trim · AI capex unwind",
        pnl_pct: -0.17509117,
        pnl_reporting: -17509.12,
        available: true,
        status: "present",
        missing_offer: null
      },
      {
        row_idx: 1,
        col_idx: 1,
        row_key: "r_trim",
        row_label: "Trim PLTR 10% -> CASH-USD",
        col_key: "c_rfx",
        col_label: "Rates and FX edit",
        run_id: "anrun_d",
        run_label: "D",
        distinguishable_label: "Trim · Rates and FX edit",
        pnl_pct: -0.17432379,
        pnl_reporting: -17432.38,
        available: true,
        status: "present",
        missing_offer: null
      },
      missingG
        ? {
            row_idx: 1,
            col_idx: 2,
            row_key: "r_trim",
            row_label: "Trim PLTR 10% -> CASH-USD",
            col_key: "c_reb",
            col_label: "Synthetic rebound",
            run_id: null,
            run_label: null,
            distinguishable_label: null,
            pnl_pct: null,
            pnl_reporting: null,
            available: false,
            status: "missing",
            missing_offer: missingOfferG
          }
        : {
            row_idx: 1,
            col_idx: 2,
            row_key: "r_trim",
            row_label: "Trim PLTR 10% -> CASH-USD",
            col_key: "c_reb",
            col_label: "Synthetic rebound",
            run_id: "anrun_g",
            run_label: "G",
            distinguishable_label: "Trim · Synthetic rebound",
            pnl_pct: 0.08762499,
            pnl_reporting: 8762.5,
            available: true,
            status: "present",
            missing_offer: null
          }
    ],
    portfolio_effects_by_col: [
      {
        key: "c_ai",
        label: "AI capex unwind",
        from_run_id: "anrun_a",
        to_run_id: "anrun_c",
        delta_pct: 0.00696143,
        delta_reporting: 696.143,
        available: true,
        direction: "improved",
        explanation: "Avoided S$696.14 of loss"
      },
      {
        key: "c_rfx",
        label: "Rates and FX edit",
        from_run_id: "anrun_b",
        to_run_id: "anrun_d",
        delta_pct: 0.00681311,
        delta_reporting: 681.311,
        available: true,
        direction: "improved",
        explanation: "Avoided S$681.31 of loss"
      },
      {
        key: "c_reb",
        label: "Synthetic rebound",
        from_run_id: "anrun_f",
        to_run_id: missingG ? null : "anrun_g",
        delta_pct: missingG ? null : -0.00349561,
        delta_reporting: missingG ? null : -349.561,
        available: !missingG,
        direction: missingG ? "unavailable" : "worsened",
        explanation: missingG ? "Missing trimmed rebound" : "Gave up S$349.56 of rebound gain"
      }
    ],
    shock_effects_by_row: [],
    interaction: {
      label: "AI capex unwind → Rates and FX edit",
      delta_pct: -0.00014832,
      delta_reporting: -14.832,
      trim_under_col0_pct: 0.00696143,
      trim_under_col0_reporting: 696.143,
      trim_under_col1_pct: 0.00681311,
      trim_under_col1_reporting: 681.311,
      shock_under_row0_pct: 0.0009157,
      shock_under_row0_reporting: 91.57,
      shock_under_row1_pct: 0.00076738,
      shock_under_row1_reporting: 76.738,
      combined_pct: 0.00772881,
      combined_reporting: 772.881,
      explanation_markdown: "Downturn-to-downturn interaction: −S$14.83."
    },
    interactions: [
      {
        label: "AI capex unwind → Rates and FX edit",
        delta_pct: -0.00014832,
        delta_reporting: -14.832,
        trim_under_col0_pct: 0.00696143,
        trim_under_col0_reporting: 696.143,
        trim_under_col1_pct: 0.00681311,
        trim_under_col1_reporting: 681.311,
        shock_under_row0_pct: 0.0009157,
        shock_under_row0_reporting: 91.57,
        shock_under_row1_pct: 0.00076738,
        shock_under_row1_reporting: 76.738,
        combined_pct: 0.00772881,
        combined_reporting: 772.881,
        explanation_markdown: "Downturn-to-downturn interaction: −S$14.83."
      },
      {
        label: "AI capex unwind → Synthetic rebound",
        delta_pct: -0.01045704,
        delta_reporting: -1045.704,
        trim_under_col0_pct: 0.00696143,
        trim_under_col0_reporting: 696.143,
        trim_under_col1_pct: -0.00349561,
        trim_under_col1_reporting: -349.561,
        shock_under_row0_pct: 0.2731732,
        shock_under_row0_reporting: 27317.32,
        shock_under_row1_pct: 0.26271616,
        shock_under_row1_reporting: 26271.616,
        combined_pct: 0.26967759,
        combined_reporting: 26967.759,
        explanation_markdown: "Downturn-to-rebound interaction: −S$1,045.70 (rebound cost S$349.56)."
      }
    ],
    portfolio_summaries: [
      {
        row_idx: 0,
        portfolio_key: "r_full",
        portfolio_label: "Full book",
        is_reference: true,
        present_markets: 3,
        total_markets: 3,
        missing_markets: 0,
        matched_markets: missingG ? 2 : 3,
        wins: missingG ? 0 : 1,
        ties: 0,
        losses: 2,
        worst_pnl_pct: -0.1820526,
        worst_pnl_reporting: -18205.26,
        worst_market_label: "AI capex unwind",
        max_regret_pct: 0.00696143,
        max_regret_reporting: 696.143,
        max_regret_market_label: "AI capex unwind",
        partial_regret_coverage: missingG,
        shared_subset_only: false
      },
      {
        row_idx: 1,
        portfolio_key: "r_trim",
        portfolio_label: "Trim PLTR 10% -> CASH-USD",
        is_reference: false,
        present_markets: missingG ? 2 : 3,
        total_markets: 3,
        missing_markets: missingG ? 1 : 0,
        matched_markets: missingG ? 2 : 3,
        wins: 2,
        ties: 0,
        losses: missingG ? 0 : 1,
        worst_pnl_pct: -0.17509117,
        worst_pnl_reporting: -17509.12,
        worst_market_label: "AI capex unwind",
        max_regret_pct: missingG ? 0 : 0.00349561,
        max_regret_reporting: missingG ? 0 : 349.561,
        max_regret_market_label: missingG ? null : "Synthetic rebound",
        partial_regret_coverage: missingG,
        shared_subset_only: false
      }
    ],
    minimax_regret_row_idx: 1,
    dominance_summary: "Neither portfolio wins every market: Trim avoids S$696.14/S$681.31 in sell-offs; Full leads by S$349.56 in rebound.",
    conflicting_duplicates: conflictCell
      ? [
          {
            row_idx: 0,
            col_idx: 0,
            row_label: "Full book",
            col_label: "AI capex unwind",
            run_ids: ["anrun_a", "anrun_a_dup"],
            reasons: ["Two runs with different P&L"]
          }
        ]
      : [],
    threshold_evaluation: thresholdEval,
    comparability_warnings: [],
    confounding_warnings: [],
    missing_cells_count: missingG ? 1 : 0
  };

  const bridgeMeta = {
    comparison_id: "ancmp_p77",
    comparison_mode: "matrix",
    ordered_run_ids: missingG
      ? ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f"]
      : ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
    reference_run_id: "anrun_a",
    baseline_run_id: "anrun_a",
    baseline_label: "Full · AI capex unwind",
    target_run_id: "anrun_c",
    target_label: "Trim · AI capex unwind",
    baseline_pnl_pct: -0.1820526,
    baseline_pnl_reporting: -18205.26,
    target_pnl_pct: -0.17509117,
    target_pnl_reporting: -17509.12,
    delta_pnl_pct: 0.00696143,
    delta_pnl_reporting: 696.143,
    active_group_by: "holding",
    active_factor_method: "direct",
    has_shapley: false,
    other_expanded: false,
    other_children: [],
    only_shocks_changed: false,
    direction_note: "Allocation change under identical shocks",
    matrix,
    threshold_evaluation: thresholdEval,
    missing_case_offers: missingG ? [missingOfferG] : []
  };

  const spec: AnalysisChartSpec = {
    spec_version: "nami-chart-v1",
    chart_id: "ch_p77",
    chart_version: 1,
    run_id: "anrun_c",
    compared_run_ids: bridgeMeta.ordered_run_ids,
    chart_type: "scenario_comparison",
    title: "Scenario Trade-Offs (SGD)",
    subtitle: "6 selected cases · 4W · Pinned 2026-12-11",
    reporting_currency: "SGD",
    units: "pct_and_reporting",
    aggregation: "all_holdings",
    language: "en",
    value_domain: [-0.2, 0.1],
    precision: 2,
    ordering: "abs_delta",
    color_semantics: "change_waterfall",
    series: [
      {
        id: "branch_comparison",
        label: "P&L (%)",
        unit: "pct",
        color_role: "accent",
        points: [
          { id: "anrun_a", label: "Full · AI capex unwind", value: -0.1820526, secondary_value: -18205.26, color_role: "loss", infeasible: false, is_reference: true },
          { id: "anrun_f", label: "Full · Synthetic rebound", value: 0.0911206, secondary_value: 9112.06, color_role: "gain", infeasible: false, is_reference: false }
        ]
      }
    ],
    waterfall_bars: [
      {
        id: "PLTR",
        label: "PLTR",
        start_pct: 0,
        end_pct: 0.00696143,
        delta_pct: 0.00696143,
        delta_reporting: 696.143,
        is_residual: false,
        is_total: false,
        is_proxy: false
      },
      {
        id: "__TOTAL__",
        label: "Net Change (C − A)",
        start_pct: 0,
        end_pct: 0.00696143,
        delta_pct: 0.00696143,
        delta_reporting: 696.143,
        is_residual: false,
        is_total: true,
        is_proxy: false
      }
    ],
    scatter_points: [],
    comparison_bridge: bridgeMeta,
    table_columns: ["Item", "Change (SGD)"],
    table_rows: [["PLTR", "+S$696.14"]],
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
    deep_link_path: "/?analysis=an_p77&cmp=ancmp_p77"
  };

  const comparison: AnalysisComparisonResponse = {
    comparison_id: "ancmp_p77",
    analysis_id: "an_p77",
    comparison_mode: "matrix",
    ordered_run_ids: bridgeMeta.ordered_run_ids,
    reference_run_id: "anrun_a",
    baseline_run_id: "anrun_a",
    target_run_id: "anrun_c",
    reporting_currency: "SGD",
    runs: [],
    matrix,
    threshold_evaluation: thresholdEval,
    missing_case_offers: missingG ? [missingOfferG] : [],
    stale_or_missing_run_ids: [],
    driver_differences: [],
    chart: spec,
    summary_markdown: thresholdEval.headline,
    facts: [],
    warnings: []
  };

  return { spec, comparison };
}

describe("Phase 77 UI — 6-Case Scenario Trade-Offs, Limits, Max Regret & Show Math", () => {
  it("renders lead threshold fail headline, zero-axis trade-off SVG, 2x3 matrix, portfolio max regret, Show math drawer, and Return to all markets", () => {
    const { spec, comparison } = makeSixCaseComparison({ status: "fail" });
    const onChangeView = vi.fn();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p77"
          comparison={comparison}
          onChangeComparisonView={onChangeView}
        />
      </LanguageProvider>
    );

    // Lead verdict sentence + FAIL badge + exact release-test figures
    const hero = screen.getByTestId("phase76-multi-comparison");
    expect(hero.textContent).toContain("No.");
    expect(hero.textContent).toContain("696.14");
    expect(hero.textContent).toContain("681.31");
    expect(hero.textContent).toContain("349.56");
    expect(hero.textContent).toContain("49.56");

    // Common zero-axis signed-effect SVG across all 3 markets
    const tradeoffSvg = screen.getByTestId("tradeoff-effects-svg");
    expect(tradeoffSvg.textContent).toContain("AI capex unwind");
    expect(tradeoffSvg.textContent).toContain("Rates and FX edit");
    expect(tradeoffSvg.textContent).toContain("Synthetic rebound");

    // Threshold checks table + Portfolio cross-market max regret summary
    const checksTable = screen.getByTestId("threshold-checks-table");
    expect(checksTable.textContent).toMatch(/Fail/i);
    const summaryTable = screen.getByTestId("portfolio-cross-market-summary");
    expect(summaryTable.textContent).toContain("696.14");
    expect(summaryTable.textContent).toContain("349.56");

    // Open Show math drawer
    fireEvent.click(screen.getByTestId("btn-show-math"));
    const mathDrawer = screen.getByTestId("show-math-drawer");
    expect(mathDrawer.textContent).toContain("17,509.12");
    expect(mathDrawer.textContent).toContain("8,762.50");

    // Click rebound effect SVG bar -> focuses F->G with persist:false and reveals Return to all markets!
    fireEvent.click(screen.getAllByRole("button", { name: /Synthetic rebound:.*349\.56/i })[0]);
    expect(onChangeView).toHaveBeenCalledWith(
      expect.objectContaining({
        baselineRunId: "anrun_f",
        targetRunId: "anrun_g",
        persist: false
      })
    );
    fireEvent.click(screen.getByTestId("btn-return-all-markets"));
    expect(onChangeView).toHaveBeenLastCalledWith(
      expect.objectContaining({ comparisonMode: "matrix", persist: false })
    );

    // Enriched CSV includes market effects, max regret, and threshold checks
    const csv = buildChartCsvContent(spec);
    expect(csv).toContain("# Threshold Verdict (FAIL)");
    expect(csv).toContain("# Portfolio Summary");
    expect(csv).toContain("# Market Effect | Synthetic rebound: -349.56 SGD");
    expect(csv).toContain("696.14");
  });

  it("renders user limits form with empty initial inputs (zero defaults) and submits explicit threshold rules", () => {
    const { spec, comparison } = makeSixCaseComparison({ status: "pass" });
    const onChangeView = vi.fn();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p77"
          comparison={comparison}
          onChangeComparisonView={onChangeView}
        />
      </LanguageProvider>
    );

    fireEvent.click(screen.getByTestId("btn-toggle-limits"));
    const form = screen.getByTestId("user-limits-form");
    const inputs = form.querySelectorAll('input[type="number"]');
    expect(inputs.length).toBe(2);
    expect((inputs[0] as HTMLInputElement).value).toBe("");
    expect((inputs[1] as HTMLInputElement).value).toBe("");

    fireEvent.change(inputs[0], { target: { value: "650" } });
    fireEvent.change(inputs[1], { target: { value: "350" } });
    fireEvent.click(screen.getByRole("button", { name: /Evaluate \(\$0\)/i }));

    expect(onChangeView).toHaveBeenCalledWith(
      expect.objectContaining({
        persist: false,
        thresholdRules: expect.arrayContaining([
          expect.objectContaining({ kind: "min_savings", threshold_value: 650 }),
          expect.objectContaining({ kind: "max_upside_cost", threshold_value: 350 })
        ])
      })
    );
  });

  it("surfaces explicit Conflict badge on duplicate cells and cell-local missing offer for incomplete coverage", () => {
    const { spec, comparison } = makeSixCaseComparison({ status: "incomplete", conflictCell: true });
    const onRunMissing = vi.fn();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p77"
          comparison={comparison}
          onRunMissingCase={onRunMissing}
        />
      </LanguageProvider>
    );

    expect(screen.getByText(/Conflict \(2\)/i)).toBeTruthy();
    const runMissingBtn = screen.getByTestId("btn-run-missing-case");
    fireEvent.click(runMissingBtn);
    expect(onRunMissing).toHaveBeenCalledWith(
      expect.objectContaining({
        parent_run_id: "anrun_f",
        portfolio_source_run_id: "anrun_c",
        estimated_cost_usd: 0
      })
    );
  });
});
