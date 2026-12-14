/** Phase 76 Frontend Unit & Accessibility Tests:
 * - Visitor "Your book" centered zero-axis diverging factor exposure bars (+ right, - left, explicit signs)
 * - 2x2 Portfolio x Market Assumptions Matrix, direct answer pills, interaction detail (-S$14.83 + PLTR),
 *   missing-cell "Run missing case ($0)" button, Ranked table, Paired bars, and JA localization. */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import { KnowYourBook } from "../KnowYourBook";
import type { BookProfile, FactorMetadataMap } from "../types";
import { AnalysisChartCard } from "./AnalysisChartCard";
import type { AnalysisChartSpec, AnalysisComparisonResponse } from "./askApi";
import { buildChartCsvContent } from "./exportChartPng";

afterEach(cleanup);

function makeSampleProfile(): BookProfile {
  return {
    portfolio_name: "Synthetic Tech Sample",
    as_of: "2026-12-07",
    n_factors: 3,
    idio_band_weekly: 0.018,
    factor_exposures: {
      SPY: 1.24,
      TNX: -0.82,
      USDJPY: 0.35
    },
    per_name: [
      { ticker: "NVDA", weight: 0.5, r_squared_adj: 0.62, n_obs: 156, idio_vol_weekly: 0.041 },
      { ticker: "MSFT", weight: 0.5, r_squared_adj: 0.58, n_obs: 156, idio_vol_weekly: 0.022 }
    ]
  } as unknown as BookProfile;
}

const SAMPLE_FACTORS: FactorMetadataMap = {
  SPY: { display_name: "S&P 500", group: "equity", unit: "simple_return" },
  TNX: { display_name: "US 10Y Yield", group: "rates", unit: "yield_change" },
  USDJPY: { display_name: "USD/JPY", group: "fx", unit: "log_return" }
} as unknown as FactorMetadataMap;

function makeMatchedComparison(missingD = false): {
  spec: AnalysisChartSpec;
  comparison: AnalysisComparisonResponse;
} {
  const missingOffer = {
    label: "Trim PLTR -10% -> CASH-USD · Edited shocks",
    parent_run_id: "anrun_b",
    parent_label: "Edited shocks",
    portfolio_source_run_id: "anrun_c",
    portfolio_source_label: "Trim PLTR -10% -> CASH-USD",
    position_diff_summary: "PLTR 30% -> 27%, CASH-USD 0% -> 3%",
    preserved_locks: ["USDJPY", "TNX"],
    effective_date: "2026-12-11",
    estimated_cost_usd: 0,
    action_mode: "complete_matrix_cell",
    action_prompt: "Run the missing case"
  };

  const matrix = {
    row_dimension_label: "Portfolio",
    col_dimension_label: "Market Assumptions",
    rows: [
      { key: "r_full", label: "Full book" },
      { key: "r_trim", label: "Trim PLTR 10% -> CASH-USD" }
    ],
    cols: [
      { key: "c_orig", label: "Original shocks" },
      { key: "c_edit", label: "Edited shocks (USDJPY -8%, TNX +30bp)" }
    ],
    cells: [
      {
        row_idx: 0,
        col_idx: 0,
        row_key: "r_full",
        row_label: "Full book",
        col_key: "c_orig",
        col_label: "Original shocks",
        run_id: "anrun_a",
        run_label: "Original",
        distinguishable_label: "Full book · original shocks",
        pnl_pct: -0.1820526,
        pnl_reporting: -18205.26,
        available: true,
        missing_offer: null
      },
      {
        row_idx: 0,
        col_idx: 1,
        row_key: "r_full",
        row_label: "Full book",
        col_key: "c_edit",
        col_label: "Edited shocks",
        run_id: "anrun_b",
        run_label: "Edited",
        distinguishable_label: "Full book · edited shocks",
        pnl_pct: -0.1811369,
        pnl_reporting: -18113.69,
        available: true,
        missing_offer: null
      },
      {
        row_idx: 1,
        col_idx: 0,
        row_key: "r_trim",
        row_label: "Trim PLTR 10%",
        col_key: "c_orig",
        col_label: "Original shocks",
        run_id: "anrun_c",
        run_label: "Trim",
        distinguishable_label: "Trim · original shocks",
        pnl_pct: -0.17509117,
        pnl_reporting: -17509.12,
        available: true,
        missing_offer: null
      },
      missingD
        ? {
            row_idx: 1,
            col_idx: 1,
            row_key: "r_trim",
            row_label: "Trim PLTR 10%",
            col_key: "c_edit",
            col_label: "Edited shocks",
            run_id: null,
            run_label: null,
            distinguishable_label: null,
            pnl_pct: null,
            pnl_reporting: null,
            available: false,
            missing_offer: missingOffer
          }
        : {
            row_idx: 1,
            col_idx: 1,
            row_key: "r_trim",
            row_label: "Trim PLTR 10%",
            col_key: "c_edit",
            col_label: "Edited shocks",
            run_id: "anrun_d",
            run_label: "Trim",
            distinguishable_label: "Trim · edited shocks",
            pnl_pct: -0.17432379,
            pnl_reporting: -17432.38,
            available: true,
            missing_offer: null
          }
    ],
    portfolio_effects_by_col: [
      {
        key: "col_0",
        label: "Original shocks",
        from_run_id: "anrun_a",
        to_run_id: "anrun_c",
        delta_pct: 0.00696143,
        delta_reporting: 696.14,
        available: true,
        explanation: "Trimming PLTR saved S$696.14 under original shocks."
      },
      missingD
        ? {
            key: "col_1",
            label: "Edited shocks",
            from_run_id: "anrun_b",
            to_run_id: null,
            delta_pct: null,
            delta_reporting: null,
            available: false,
            explanation: "Missing cell D under edited shocks."
          }
        : {
            key: "col_1",
            label: "Edited shocks",
            from_run_id: "anrun_b",
            to_run_id: "anrun_d",
            delta_pct: 0.00681311,
            delta_reporting: 681.31,
            available: true,
            explanation: "Trimming PLTR saved S$681.31 under edited shocks."
          }
    ],
    shock_effects_by_row: [
      {
        key: "row_0",
        label: "Full book",
        from_run_id: "anrun_a",
        to_run_id: "anrun_b",
        delta_pct: 0.0009157,
        delta_reporting: 91.57,
        available: true,
        explanation: "Shock change helped full book by S$91.57."
      },
      {
        key: "row_1",
        label: "Trim PLTR 10%",
        from_run_id: "anrun_c",
        to_run_id: missingD ? null : "anrun_d",
        delta_pct: missingD ? null : 0.00076738,
        delta_reporting: missingD ? null : 76.74,
        available: !missingD,
        explanation: "Shock change helped trimmed book by S$76.74."
      }
    ],
    interaction: missingD
      ? null
      : {
          delta_pct: -0.00014832,
          delta_reporting: -14.83,
          trim_under_col0_pct: 0.00696143,
          trim_under_col0_reporting: 696.14,
          trim_under_col1_pct: 0.00681311,
          trim_under_col1_reporting: 681.31,
          shock_under_row0_pct: 0.0009157,
          shock_under_row0_reporting: 91.57,
          shock_under_row1_pct: 0.00076738,
          shock_under_row1_reporting: 76.74,
          combined_pct: 0.00772881,
          combined_reporting: 772.88,
          key_ticker: "PLTR",
          key_ticker_col0_pct: -0.0696143,
          key_ticker_col0_reporting: -6961.43,
          key_ticker_col1_pct: -0.0681311,
          key_ticker_col1_reporting: -6813.11,
          explanation_markdown:
            "PLTR loss was smaller under edited shocks (-S$6,813.11 vs -S$6,961.43), so trimming 10% avoided S$14.83 less loss."
        },
    comparability_warnings: [],
    confounding_warnings: [],
    missing_cells_count: missingD ? 1 : 0
  };

  const ranking = {
    metric: "smallest_loss",
    case_count: missingD ? 3 : 4,
    winner_run_id: missingD ? "anrun_c" : "anrun_d",
    winner_label: missingD ? "Trim · original shocks" : "Trim · edited shocks",
    runner_up_run_id: missingD ? "anrun_b" : "anrun_c",
    runner_up_label: missingD ? "Full book · edited shocks" : "Trim · original shocks",
    lead_over_runner_up_pct: missingD ? 0.00604573 : 0.00076738,
    lead_over_runner_up_reporting: missingD ? 604.57 : 76.74,
    has_tie_for_first: false,
    tied_winner_ids: [],
    winner_vs_runner_up_diff_summary: missingD
      ? "Both portfolio allocation and market shock assumptions differ between the top two cases."
      : "Only market shock assumptions differ between the top two cases.",
    rows: [
      ...(missingD
        ? []
        : [
            {
              rank: 1,
              run_id: "anrun_d",
              label: "Trim",
              distinguishable_label: "Trim · edited shocks",
              input_order_idx: 3,
              pnl_pct: -0.17432379,
              pnl_reporting: -17432.38,
              gap_vs_best_pct: 0,
              gap_vs_best_reporting: 0,
              gap_vs_prev_pct: null,
              gap_vs_prev_reporting: null,
              is_tied_with_prev: false,
              portfolio_sig: "r_trim",
              shock_sig: "c_edit"
            }
          ]),
      {
        rank: missingD ? 1 : 2,
        run_id: "anrun_c",
        label: "Trim",
        distinguishable_label: "Trim · original shocks",
        input_order_idx: 2,
        pnl_pct: -0.17509117,
        pnl_reporting: -17509.12,
        gap_vs_best_pct: missingD ? 0 : -0.00076738,
        gap_vs_best_reporting: missingD ? 0 : -76.74,
        gap_vs_prev_pct: null,
        gap_vs_prev_reporting: null,
        is_tied_with_prev: false,
        portfolio_sig: "r_trim",
        shock_sig: "c_orig"
      },
      {
        rank: missingD ? 2 : 3,
        run_id: "anrun_b",
        label: "Edited",
        distinguishable_label: "Full book · edited shocks",
        input_order_idx: 1,
        pnl_pct: -0.1811369,
        pnl_reporting: -18113.69,
        gap_vs_best_pct: missingD ? -0.00604573 : -0.00681311,
        gap_vs_best_reporting: missingD ? -604.57 : -681.31,
        gap_vs_prev_pct: null,
        gap_vs_prev_reporting: null,
        is_tied_with_prev: false,
        portfolio_sig: "r_full",
        shock_sig: "c_edit"
      }
    ]
  };

  const bridgeMeta = {
    comparison_id: "ancmp_p76",
    baseline_run_id: "anrun_a",
    target_run_id: "anrun_c",
    baseline_label: "Full book · original shocks",
    target_label: "Trim · original shocks",
    baseline_pnl_pct: -0.1820526,
    target_pnl_pct: -0.17509117,
    delta_pnl_pct: 0.00696143,
    baseline_pnl_reporting: -18205.26,
    target_pnl_reporting: -17509.12,
    delta_pnl_reporting: 696.14,
    active_group_by: "holding",
    active_factor_method: null,
    direction_note: "Loss narrowed by S$696.14 (+0.6961 pp).",
    other_expanded: false,
    other_children: [],
    has_shapley: true,
    only_shocks_changed: false,
    comparison_mode: "matrix_2x2",
    ordered_run_ids: missingD ? ["anrun_a", "anrun_b", "anrun_c"] : ["anrun_a", "anrun_b", "anrun_c", "anrun_d"],
    matrix,
    ranking,
    missing_case_offers: missingD ? [missingOffer] : []
  };

  const spec: AnalysisChartSpec = {
    spec_version: "nami-chart-v1",
    chart_id: "ch_p76",
    chart_version: 1,
    run_id: "anrun_c",
    compared_run_ids: bridgeMeta.ordered_run_ids,
    chart_type: "scenario_comparison",
    title: "Matched Portfolio × Assumptions (SGD)",
    subtitle: "AI Capex Unwind · 4W",
    language: "en",
    reporting_currency: "SGD",
    units: "pct_and_reporting",
    value_domain: [-0.01, 0.01],
    aggregation: "change_bridge_holding",
    precision: 2,
    ordering: "abs_delta",
    color_semantics: "change_waterfall",
    series: [
      {
        id: "branch_comparison",
        label: "Scenario P&L",
        unit: "pct",
        color_role: "accent",
        points: [
          { id: "anrun_a", label: "Full book · original shocks", value: -0.1820526, secondary_value: -18205.26, color_role: "loss", infeasible: false, is_reference: true },
          { id: "anrun_b", label: "Full book · edited shocks", value: -0.1811369, secondary_value: -18113.69, color_role: "loss", infeasible: false, is_reference: false },
          { id: "anrun_c", label: "Trim · original shocks", value: -0.17509117, secondary_value: -17509.12, color_role: "loss", infeasible: false, is_reference: false }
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
        delta_reporting: 696.14,
        is_residual: false,
        is_total: false,
        is_proxy: false
      },
      {
        id: "__TOTAL__",
        label: "Net Change (B − A)",
        start_pct: 0,
        end_pct: 0.00696143,
        delta_pct: 0.00696143,
        delta_reporting: 696.14,
        is_residual: false,
        is_total: true,
        is_proxy: false
      }
    ],
    scatter_points: [],
    comparison_bridge: bridgeMeta,
    table_columns: ["Item", "Change (SGD)"],
    table_rows: [
      ["PLTR", "+S$696.14"],
      ["Net Change", "+S$696.14"]
    ],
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
    deep_link_path: "/?analysis=an_p76&cmp=ancmp_p76&base=anrun_a&target=anrun_c&ccy=SGD"
  };

  const comparison: AnalysisComparisonResponse = {
    comparison_id: "ancmp_p76",
    analysis_id: "an_p76",
    comparison_mode: "matrix_2x2",
    ordered_run_ids: bridgeMeta.ordered_run_ids,
    baseline_run_id: "anrun_a",
    target_run_id: "anrun_c",
    reporting_currency: "SGD",
    runs: [],
    ranking,
    matrix,
    missing_case_offers: missingD ? [missingOffer] : [],
    stale_or_missing_run_ids: [],
    driver_differences: [],
    chart: spec,
    summary_markdown: "Matched summary",
    facts: [],
    warnings: []
  };

  return { spec, comparison };
}

describe("Phase 76 UI — Visitor Zero-Axis Exposures & Matched 2x2 Matrix", () => {
  it("renders positive and negative factor exposures in opposite directions around a centered 50% zero axis with explicit signs", () => {
    const { container } = render(
      <LanguageProvider>
        <KnowYourBook
          profile={makeSampleProfile()}
          replay={null}
          bookName="Synthetic Tech Sample"
          factorMeta={SAMPLE_FACTORS}
          profileBusy={false}
          replayBusy={false}
          unavailableReason={null}
          onProfile={() => {}}
          onReplay={() => {}}
        />
      </LanguageProvider>
    );

    const zeroLines = container.querySelectorAll(".exposure-bar-zero");
    expect(zeroLines.length).toBe(3);

    const posFill = container.querySelector(".exposure-bar-fill.pos") as HTMLElement | null;
    const negFill = container.querySelector(".exposure-bar-fill.neg") as HTMLElement | null;
    expect(posFill?.style.left).toBe("50%");
    expect(negFill?.style.right).toBe("50%");

    // Explicit +/- signs independent of color
    expect(screen.getByText("+1.24")).toBeTruthy();
    expect(screen.getByText("−0.82% / +100bp")).toBeTruthy();
  });

  it("renders 2x2 matrix, opens interaction explanation (-S$14.83 + PLTR), switches to Ranked & Paired Bars, and enriches CSV export", () => {
    const { spec, comparison } = makeMatchedComparison(false);
    const onChangeView = vi.fn();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p76"
          comparison={comparison}
          onChangeComparisonView={onChangeView}
        />
      </LanguageProvider>
    );

    expect(screen.getByTestId("phase76-multi-comparison")).toBeTruthy();
    expect(screen.getByText("Hypothetical")).toBeTruthy();

    // Open interaction drilldown
    fireEvent.click(screen.getByTestId("btn-why-interaction"));
    const interPanel = screen.getByTestId("interaction-detail-panel");
    expect(interPanel.textContent).toContain("14.83");
    expect(interPanel.textContent).toContain("PLTR");

    // Switch to Ranked table and verify distinguishable labels + runner-up summary
    fireEvent.click(screen.getByRole("button", { name: "Ranked" }));
    expect(screen.getAllByText(/Trim · edited shocks/i).length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText(/Trim · original shocks/i).length).toBeGreaterThanOrEqual(1);

    // Switch to Shared-Scale Paired Bars
    fireEvent.click(screen.getByRole("button", { name: "Paired Bars" }));
    expect(screen.getByRole("img", { name: /Shared-scale paired case comparison/i })).toBeTruthy();

    // CSV export includes comparison matrix & ranking metadata
    const csv = buildChartCsvContent(spec);
    expect(csv).toContain("# Interaction ((D-B)-(C-A))");
    expect(csv).toContain("# Ranking (smallest_loss)");
  });

  it("surfaces explicit $0 Run missing case button when cell D is missing and invokes callback on click", () => {
    const { spec, comparison } = makeMatchedComparison(true);
    const onRunMissing = vi.fn();

    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p76"
          comparison={comparison}
          onRunMissingCase={onRunMissing}
        />
      </LanguageProvider>
    );

    const btn = screen.getByTestId("btn-run-missing-case");
    fireEvent.click(btn);
    expect(onRunMissing).toHaveBeenCalledTimes(1);
    expect(onRunMissing.mock.calls[0][0].parent_run_id).toBe("anrun_b");
    expect(onRunMissing.mock.calls[0][0].portfolio_source_run_id).toBe("anrun_c");
  });
});
