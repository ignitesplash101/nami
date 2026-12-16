/** Phase 80 Frontend Auditability, Non-Monotonic Fee Jump, Disabled Invalid Actions,
 * Honest Verification Status & Enriched CSV Export Tests (EN & JA). */
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import { AnalysisChartCard } from "./AnalysisChartCard";
import type {
  AnalysisChartSpec,
  AnalysisComparisonResponse,
  PositionSizingResult,
  SizingVerificationReport
} from "./askApi";
import { buildChartCsvContent } from "./exportChartPng";

afterEach(() => {
  cleanup();
  window.history.replaceState({}, "", "/");
});

function wrapSizingSpec(ps: PositionSizingResult): {
  spec: AnalysisChartSpec;
  comparison: AnalysisComparisonResponse;
} {
  const matrix = {
    row_dimension_label: "Portfolio",
    col_dimension_label: "Market",
    rows: [
      { key: "r_full", label: "Full book" },
      { key: "r_trim", label: "Trim PLTR" }
    ],
    cols: [
      { key: "c_ai", label: "AI capex unwind" },
      { key: "c_rfx", label: "Rates and FX edit" },
      { key: "c_reb", label: "Synthetic rebound" }
    ],
    cells: [
      { row_idx: 0, col_idx: 0, row_key: "r_full", row_label: "Full book", col_key: "c_ai", col_label: "AI capex unwind", run_id: "anrun_a", available: true, status: "present" as const, pnl_pct: -0.1821, pnl_reporting: -18205.26 },
      { row_idx: 0, col_idx: 1, row_key: "r_full", row_label: "Full book", col_key: "c_rfx", col_label: "Rates and FX edit", run_id: "anrun_b", available: true, status: "present" as const, pnl_pct: -0.1811, pnl_reporting: -18113.69 },
      { row_idx: 0, col_idx: 2, row_key: "r_full", row_label: "Full book", col_key: "c_reb", col_label: "Synthetic rebound", run_id: "anrun_f", available: true, status: "present" as const, pnl_pct: 0.0911, pnl_reporting: 9112.06 },
      { row_idx: 1, col_idx: 0, row_key: "r_trim", row_label: "Trim PLTR", col_key: "c_ai", col_label: "AI capex unwind", run_id: "anrun_c", available: true, status: "present" as const, pnl_pct: -0.1751, pnl_reporting: -17509.12 },
      { row_idx: 1, col_idx: 1, row_key: "r_trim", row_label: "Trim PLTR", col_key: "c_rfx", col_label: "Rates and FX edit", run_id: "anrun_d", available: true, status: "present" as const, pnl_pct: -0.1743, pnl_reporting: -17432.38 },
      { row_idx: 1, col_idx: 2, row_key: "r_trim", row_label: "Trim PLTR", col_key: "c_reb", col_label: "Synthetic rebound", run_id: "anrun_g", available: true, status: "present" as const, pnl_pct: 0.0876, pnl_reporting: 8762.5 }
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
    chart_id: "ch_p80",
    chart_type: "scenario_comparison",
    chart_version: 3,
    run_id: "anrun_c",
    compared_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
    title: "Phase 80 Audit Sizing",
    subtitle: "6 selected cases · 4W",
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
        end_pct: 0.00671,
        delta_pct: 0.00671,
        delta_reporting: 671.0,
        is_residual: false,
        is_total: false,
        is_proxy: false
      }
    ],
    scatter_points: [],
    comparison_bridge: {
      comparison_id: "ancmp_p80",
      baseline_run_id: "anrun_a",
      target_run_id: "anrun_c",
      reference_run_id: "anrun_a",
      baseline_label: "Full book",
      target_label: "Trim PLTR",
      baseline_pnl_pct: -0.1820526,
      target_pnl_pct: -0.1750912,
      delta_pnl_pct: 0.0069614,
      baseline_pnl_reporting: -18205.26,
      target_pnl_reporting: -17509.12,
      delta_pnl_reporting: 696.14,
      active_group_by: "holding",
      direction_note: "Trim reduced sell-off loss",
      other_expanded: false,
      other_children: [],
      has_shapley: false,
      only_shocks_changed: false,
      comparison_mode: "matrix",
      ordered_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
      matrix,
      position_sizing: ps
    },
    table_columns: ["Case", "P&L (SGD)"],
    table_rows: [
      ["Full book", "-S$18,205.26"],
      ["Trim PLTR", "-S$17,509.12"]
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
      unknown_value_count: 0,
      stale_or_missing_count: 0,
      presentation_only_fx_translated: false,
      disclaimer: "Hypothetical stress explorer; educational/research use only."
    },
    deep_link_path: "/?ask=1&cmp=ancmp_p80"
  };
  const comparison: AnalysisComparisonResponse = {
    comparison_id: "ancmp_p80",
    analysis_id: "an_p80",
    comparison_mode: "matrix",
    ordered_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
    reference_run_id: "anrun_a",
    baseline_run_id: "anrun_a",
    target_run_id: "anrun_c",
    reporting_currency: "SGD",
    runs: [],
    matrix,
    position_sizing: ps,
    driver_differences: [],
    chart: spec,
    summary_markdown: ps.summary_markdown,
    facts: [],
    warnings: []
  };
  return { spec, comparison };
}

function makeControl29Sizing(): PositionSizingResult {
  const futureIso = new Date(Date.now() + 30 * 60_000).toISOString();
  return {
    status: "feasible",
    proof_status: "verified_pass",
    search_coverage: "complete_bounded_dp",
    data_completeness: "complete",
    account_feasibility: "feasible",
    work_steps_evaluated: 42,
    ticker: "PLTR",
    proceeds_ticker: "CASH-USD",
    size_unit: "shares",
    increment: 1,
    objective: "smallest_change",
    direction: "trim",
    current_example_size: 30,
    current_example_feasible: false,
    discrete_min: 29,
    discrete_max: 29,
    feasible_sizes: [29],
    lower_binding_constraint: {
      rule_id: "selloff_protection",
      rule_label: "Save >= S$650",
      market_col_key: "c_rfx",
      market_label: "Rates and FX edit",
      kind: "min_savings",
      bound_side: "lower",
      continuous_size: 28.7,
      discrete_size: 29,
      is_binding: true,
      equation: "net protection >= S$650 after S$3 fees"
    },
    upper_binding_constraint: {
      rule_id: "rebound_upside_cap",
      rule_label: "Rebound cost <= S$350",
      market_col_key: "c_reb",
      market_label: "Synthetic rebound",
      kind: "max_upside_cost",
      bound_side: "upper",
      continuous_size: 29.7,
      discrete_size: 29,
      is_binding: true,
      equation: "rebound cost <= S$350 after S$3 fees"
    },
    all_bounds: [],
    recommended_point: {
      size_value: 29,
      size_unit: "shares",
      size_display: "29 shares",
      label: "Recommended",
      feasible: true,
      confirmable: true,
      meets_financial_limits: true,
      meets_size_constraints: true,
      new_ticker_weight_pct: 27.1,
      new_proceeds_weight_pct: 2.9,
      starting_shares: 300,
      ending_shares: 271,
      per_market_effects: [
        { market_col_key: "c_ai", market_label: "AI capex unwind", market_regime: "selloff", delta_reporting: 671.0, delta_display: "+S$671.00", rule_status: "pass", margin_display: "+S$21.00" },
        { market_col_key: "c_rfx", market_label: "Rates and FX edit", market_regime: "selloff", delta_reporting: 656.85, delta_display: "+S$656.85", rule_status: "pass", margin_display: "+S$6.85" },
        { market_col_key: "c_reb", market_label: "Synthetic rebound", market_regime: "rebound", delta_reporting: -341.59, delta_display: "-S$341.59", rule_status: "pass", margin_display: "+S$8.41" }
      ],
      account_legs: [
        { account_id: "acct_a", account_label: "Account A", starting_shares: 200, locked_shares: 180, available_shares: 20, delta_shares: -20, ending_shares: 180, step_shares: 10, gross_value_reporting: 2000, explicit_fee_reporting: 1, net_cash_delta_reporting: 1999, used: true, fee_known: true },
        { account_id: "acct_b", account_label: "Account B", starting_shares: 100, locked_shares: 90, available_shares: 10, delta_shares: -9, ending_shares: 91, step_shares: 1, gross_value_reporting: 900, explicit_fee_reporting: 2, net_cash_delta_reporting: 898, used: true, fee_known: true }
      ],
      fee_summary: {
        currency: "SGD",
        gross_transfer_reporting: 2900,
        total_fee_reporting: 3,
        net_cash_delta_reporting: 2897,
        opening_nav_reporting: 100000,
        post_fee_nav_reporting: 99997,
        fee_applied: true,
        fee_schedule_complete: true,
        gross_only_preview: false
      },
      failed_reasons: [],
      verification_basis: "pinned_additive_verified"
    },
    selected_preview: null,
    adjacent_excluded: [],
    neighbor_comparisons: [
      {
        size_value: 28,
        size_unit: "shares",
        size_display: "28 shares",
        label: "Neighbor",
        feasible: false,
        new_ticker_weight_pct: 27.2,
        new_proceeds_weight_pct: 2.8,
        per_market_effects: [
          { market_col_key: "c_rfx", market_label: "Rates and FX edit", market_regime: "selloff", delta_reporting: 634.09, delta_display: "+S$634.09" }
        ],
        account_legs: [
          { account_id: "acct_a", account_label: "Account A", starting_shares: 200, locked_shares: 180, available_shares: 20, delta_shares: -20, ending_shares: 180, step_shares: 10, gross_value_reporting: 2000, explicit_fee_reporting: 1, net_cash_delta_reporting: 1999, used: true, fee_known: true },
          { account_id: "acct_b", account_label: "Account B", starting_shares: 100, locked_shares: 90, available_shares: 10, delta_shares: -8, ending_shares: 92, step_shares: 1, gross_value_reporting: 800, explicit_fee_reporting: 2, net_cash_delta_reporting: 798, used: true, fee_known: true }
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
          gross_only_preview: false
        },
        failed_reasons: ["Short S$15.91 in Rates and FX edit"],
        verification_basis: "pinned_additive_verified"
      }
    ],
    relaxation_suggestions: [],
    preconditions: { passed: true, method: "pinned_additive_verified", reasons: [], missing_inputs: [] },
    multi_market_test_offer: {
      ticker: "PLTR",
      proceeds_ticker: "CASH-USD",
      size_value: 29,
      size_unit: "shares",
      size_display: "29 shares",
      proposed_weights: { PLTR: 0.271, NVDA: 0.3, MSFT: 0.25, VTI: 0.15, "CASH-USD": 0.029 },
      position_diff_summary: "PLTR 27.100% (271 sh), CASH-USD 2.900% (+S$2,897 net after S$3 fees)",
      child_market_plans: [
        { market_col_key: "c_ai", market_label: "AI capex unwind", parent_run_id: "anrun_a", parent_label: "Full", preserved_locks: [], effective_date: "2026-12-11", branch_label: "Trim 29 sh" },
        { market_col_key: "c_rfx", market_label: "Rates and FX edit", parent_run_id: "anrun_b", parent_label: "Full", preserved_locks: ["USDJPY", "TNX"], effective_date: "2026-12-11", branch_label: "Trim 29 sh" },
        { market_col_key: "c_reb", market_label: "Synthetic rebound", parent_run_id: "anrun_f", parent_label: "Full", preserved_locks: [], effective_date: "2026-12-11", branch_label: "Trim 29 sh" }
      ],
      estimated_cost_usd: 0,
      action_mode: "test_size_across_markets",
      action_prompt: "Test 29 shares across all 3 markets",
      preview_id: "pv_p80_ctrl",
      preview_digest: "dig_p80_ctrl",
      account_plan_digest: "acctplan:ctrl29",
      confirmable: true,
      settings_version: 2,
      direction: "trim",
      expires_at: futureIso
    },
    active_request: {
      ticker: "PLTR",
      proceeds_ticker: "CASH-USD",
      size_unit: "shares",
      increment: 1,
      objective: "smallest_change",
      direction: "trim",
      include_fees: true,
      account_constraints: [
        { account_id: "acct_a", account_label: "Account A", total_shares: 200, locked_shares: 180, step_shares: 10, fee_fixed_reporting: 1, unit_price_reporting: 100 },
        { account_id: "acct_b", account_label: "Account B", total_shares: 100, locked_shares: 90, step_shares: 1, fee_fixed_reporting: 2, unit_price_reporting: 100 }
      ]
    },
    headline: "Trim 29 shares (20 from Account A + 9 from Account B; S$3.00 fees).",
    summary_markdown: "Trim 29 shares.",
    currency: "SGD",
    verification_basis: "pinned_additive_verified",
    preview_id: "pv_p80_ctrl",
    preview_digest: "dig_p80_ctrl",
    confirmable: true,
    warnings: []
  };
}

describe("Phase 80 Web UI Auditability, Verification & CSV Parity", () => {
  it("leads in EN & JA with selected size, net protection, rebound cost, fees, binding constraint, and full Before/Change/After account table with Total row", () => {
    const ps = makeControl29Sizing();
    const { spec, comparison } = wrapSizingSpec(ps);
    const onChange = vi.fn();

    // 1. English
    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          comparison={comparison}
          onChangeComparisonView={onChange}
          onTestSizeAcrossMarkets={vi.fn()}
        />
      </LanguageProvider>
    );
    const lead = screen.getByTestId("sizing-lead-summary");
    expect(lead.textContent).toContain("29 shares");
    expect(lead.textContent).toContain("+S$671.00");
    expect(lead.textContent).toContain("+S$656.85");
    expect(lead.textContent).toContain("-S$341.59");
    expect(lead.textContent).toContain("S$3.00");
    expect(lead.textContent).toContain("Rates and FX edit");

    // Full Before / Change / After account table + Total footer row
    const acctTbl = screen.getByTestId("sizing-account-breakdown");
    expect(acctTbl.textContent).toContain("Before");
    expect(acctTbl.textContent).toContain("Locked");
    expect(acctTbl.textContent).toContain("Available");
    expect(acctTbl.textContent).toContain("After");
    expect(acctTbl.textContent).toContain("Gross");
    expect(acctTbl.textContent).toContain("Net cash");
    const totRow = screen.getByTestId("sizing-account-total-row");
    expect(totRow.textContent).toContain("300");
    expect(totRow.textContent).toContain("270");
    expect(totRow.textContent).toContain("30");
    expect(totRow.textContent).toContain("-29");
    expect(totRow.textContent).toContain("271");
    expect(totRow.textContent).toContain("S$2,900.00");
    expect(totRow.textContent).toContain("S$3.00");
    expect(totRow.textContent).toContain("+S$2,897.00");

    // Neighbor click preserves active_request (account_constraints + include_fees + size_unit)
    const nbTable = screen.getByTestId("sizing-neighbor-table");
    expect(nbTable.textContent).toContain("Account A -20, Account B -8");
    expect(nbTable.textContent).toContain("S$3.00");
    fireEvent.click(within(nbTable).getByRole("button", { name: "28 shares" }));
    expect(onChange).toHaveBeenCalledTimes(1);
    const reqSent = onChange.mock.calls[0][0].sizingRequest;
    expect(reqSent.size_unit).toBe("shares");
    expect(reqSent.preview_size).toBe(28);
    expect(reqSent.include_fees).toBe(true);
    expect(reqSent.account_constraints).toHaveLength(2);

    // 2. Japanese localization check
    cleanup();
    window.history.replaceState({}, "", "/?lang=ja");
    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={{ ...spec, language: "ja" }}
          comparison={comparison}
          onTestSizeAcrossMarkets={vi.fn()}
        />
      </LanguageProvider>
    );
    const jaLead = screen.getByTestId("sizing-lead-summary");
    expect(jaLead.textContent).toContain("選択サイズ");
    expect(jaLead.textContent).toContain("手数料控除後・下落保護");
    expect(jaLead.textContent).toContain("手数料控除後・反発コスト");
    expect(jaLead.textContent).toContain("明示的手数料");
    expect(jaLead.textContent).toContain("決定制約");
    expect(screen.getByTestId("sizing-account-breakdown").textContent).toContain("変更前");
    expect(screen.getByTestId("sizing-account-breakdown").textContent).toContain("変更後");
    expect(screen.getByTestId("sizing-account-total-row").textContent).toContain("合計");
    expect(screen.getByTestId("sizing-neighbor-table").textContent).toContain("不適合");
  });

  it("explains non-monotonic fee jumps (28 vs 29 shares) and disables invalid actions (gross-only, expired, invalid input)", () => {
    const ps = makeControl29Sizing();
    ps.non_monotonic_note =
      "Trimming 29 shares triggers Account B's S$35.00 fixed fee, reducing weaker sell-off protection from +S$637.09 (at 28 shares, S$0.00 fee) to +S$624.85.";
    // Mark preview expired -> Confirm button MUST be disabled!
    ps.multi_market_test_offer!.expires_at = new Date(Date.now() - 60_000).toISOString();
    const { spec, comparison } = wrapSizingSpec(ps);

    render(
      <LanguageProvider>
        <AnalysisChartCard spec={spec} comparison={comparison} onTestSizeAcrossMarkets={vi.fn()} />
      </LanguageProvider>
    );
    expect(screen.getByTestId("sizing-non-monotonic-note").textContent).toContain(
      "Why a larger change can protect less"
    );
    expect(screen.getByTestId("btn-preview-multi-market-test")).toBeDisabled();
    expect(screen.getByTestId("sizing-confirm-blocked-reason").textContent).toContain("expired");

    // Invalid negative input shows accessible alert & disables confirm
    const numIn = screen.getByTestId("sizing-preview-input");
    fireEvent.change(numIn, { target: { value: "-5" } });
    expect(screen.getByTestId("sizing-input-error")).toBeInTheDocument();
    expect(screen.getByTestId("btn-preview-multi-market-test")).toBeDisabled();

    // Gross-only preview with missing fees -> localized INCOMPLETE + disabled Confirm + no verified_pass!
    cleanup();
    const psGross = makeControl29Sizing();
    psGross.status = "incomplete";
    psGross.proof_status = "gross_only_estimate";
    psGross.confirmable = false;
    psGross.multi_market_test_offer = null;
    psGross.recommended_point!.confirmable = false;
    psGross.recommended_point!.fee_summary!.gross_only_preview = true;
    psGross.recommended_point!.fee_summary!.fee_schedule_complete = false;
    const wrappedGross = wrapSizingSpec(psGross);
    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={wrappedGross.spec}
          comparison={wrappedGross.comparison}
          onTestSizeAcrossMarkets={vi.fn()}
        />
      </LanguageProvider>
    );
    expect(screen.getByTestId("sizing-status-pill").textContent).toBe("INCOMPLETE");
    expect(screen.getByTestId("sizing-proof-pill").textContent).toBe("Gross-only estimate");
    expect(screen.getByTestId("btn-preview-multi-market-test")).toBeDisabled();
    expect(screen.getByTestId("sizing-confirm-blocked-reason").textContent).toContain("Gross-only");
  });

  it("renders honest verification status (limit_flipped & partial_failures, never Engine-verified) and exports full Phase 80 CSV metadata", () => {
    const ps = makeControl29Sizing();
    ps.non_monotonic_note = "29 shares triggers higher fee than 28 shares.";
    const { spec, comparison } = wrapSizingSpec(ps);
    const vr: SizingVerificationReport = {
      verification_status: "limit_flipped",
      verification_summary:
        "Engine run completed for Trim 29 shares, but a predicted-vs-actual difference flipped an active threshold verdict (not a verified pass).",
      partial_failures: ["Synthetic rebound: transient quote timeout"],
      original_comparison_id: "ancmp_p80",
      currency: "SGD",
      predicted_vs_actual: [
        {
          market_col_key: "c_rfx",
          market_label: "Rates and FX edit",
          parent_run_id: "anrun_b",
          child_run_id: "anrun_child_b",
          predicted_delta_reporting: 656.85,
          actual_delta_reporting: 649.1,
          discrepancy_reporting: -7.75,
          explicit_fee_reporting: 3.0,
          within_tolerance: false,
          limit_flipped: true,
          status: "limit_flipped",
          currency: "SGD",
          note: "Limit 'Save >= S$650' flipped (PASS predicted vs FAIL actual).",
          cause: "Factor bar refresh differed from linear preview.",
          recovery_action: "Re-preview under refreshed inputs."
        }
      ]
    };

    render(
      <LanguageProvider>
        <AnalysisChartCard spec={spec} comparison={comparison} verificationReport={vr} />
      </LanguageProvider>
    );
    const vPanel = screen.getByTestId("sizing-verification-panel");
    expect(screen.getByTestId("verification-status-pill").textContent).toBe("LIMIT FLIPPED");
    expect(vPanel.textContent).not.toContain("Engine-verified");
    expect(vPanel.textContent).toContain("Rates and FX edit");
    expect(vPanel.textContent).toContain("-S$7.75");
    expect(vPanel.textContent).toContain("Factor bar refresh differed");
    expect(vPanel.textContent).toContain("Re-preview under refreshed inputs");
    expect(screen.getByTestId("verification-partial-failures").textContent).toContain(
      "transient quote timeout"
    );

    const csv = buildChartCsvContent(spec, vr);
    expect(csv).toContain("# Non-Monotonic Fee Note: 29 shares triggers higher fee");
    expect(csv).toContain("gross=2000.00 | fee=1.00 SGD | net_cash=1999.00");
    expect(csv).toContain("split=Account A -20, Account B -8");
    expect(csv).toContain("# Multi-Market Verification (LIMIT_FLIPPED)");
    expect(csv).toContain("# Partial Failure: Synthetic rebound: transient quote timeout");
    expect(csv).toContain("# Predicted vs Actual | Rates and FX edit");
    expect(csv).toContain("limit_flipped=YES");
  });
});
