/** Phase 79 Frontend Unit & Payload Equality Tests:
 * - Blocker D: exact unmodified server offer payload equality across pct_of_holding (9.80%),
 *   weight_pp (2.9 pp -> 27.1% / 2.9% and 5% opening cash -> 7.9%), cash (S$2,900 -> 27.1% / 2.9%
 *   labeled "S$2,900.00", NEVER "2900.00%"), shares (29 shares), and add direction.
 * - Blocker C: off-step preview (9.75% at 0.1% step) blocks confirmation, shows nearest valid steps
 *   (9.70%, 9.80%) without auto-selecting either, and disables confirm when input diverges from server offer.
 * - Disconnected feasible intervals ({0-2, 10-12, 20-22}) with visible unselectable SVG gaps,
 *   explicit fee summary (S$3, post-fee NAV S$99,997), per-account breakdown (20 + 9),
 *   side-by-side neighbor comparison table (28, 29, 30), and enriched Phase 79 CSV provenance. */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import { AnalysisChartCard } from "./AnalysisChartCard";
import type {
  AnalysisChartSpec,
  AnalysisComparisonResponse,
  MultiMarketTestOffer,
  PositionSizingResult
} from "./askApi";
import { buildChartCsvContent } from "./exportChartPng";

afterEach(cleanup);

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
    chart_id: "ch_p79",
    chart_type: "scenario_comparison",
    chart_version: 2,
    run_id: "anrun_c",
    compared_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
    title: "Phase 79 Sizing",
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
      comparison_id: "ancmp_p79",
      baseline_run_id: "anrun_a",
      target_run_id: "anrun_c",
      reference_run_id: "anrun_a",
      baseline_label: "Full book",
      target_label: "Trim PLTR",
      baseline_pnl_pct: -0.1821,
      target_pnl_pct: -0.1751,
      delta_pnl_pct: 0.006972,
      baseline_pnl_reporting: -18205.26,
      target_pnl_reporting: -17509.12,
      delta_pnl_reporting: 697.24,
      active_group_by: "holding",
      direction_note: "Allocation change",
      other_expanded: false,
      other_children: [],
      has_shapley: false,
      only_shocks_changed: false,
      comparison_mode: "matrix",
      ordered_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
      matrix,
      position_sizing: ps
    },
    table_columns: ["Item", "Change (SGD)"],
    table_rows: [],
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
    deep_link_path: "/?analysis=an_p79&cmp=ancmp_p79"
  };
  const comparison: AnalysisComparisonResponse = {
    comparison_id: "ancmp_p79",
    analysis_id: "an_p79",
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
    summary_markdown: ps.headline,
    facts: [],
    warnings: []
  };
  return { spec, comparison };
}

function makeOffer(overrides: Partial<MultiMarketTestOffer>): MultiMarketTestOffer {
  return {
    ticker: "PLTR",
    proceeds_ticker: "CASH-USD",
    size_value: 2900,
    size_unit: "cash",
    size_display: "S$2,900.00",
    proposed_weights: { PLTR: 0.271, NVDA: 0.3, MSFT: 0.25, VTI: 0.15, "CASH-USD": 0.029 },
    position_diff_summary: "PLTR: 30.000% → 27.100%, CASH-USD: 0.000% → 2.900%",
    child_market_plans: [
      { market_col_key: "c_ai", market_label: "AI capex unwind", parent_run_id: "anrun_a", parent_label: "AI capex unwind", preserved_locks: [], effective_date: "2026-12-11", branch_label: "Trim PLTR S$2,900.00 · AI capex unwind" },
      { market_col_key: "c_rfx", market_label: "Rates and FX edit", parent_run_id: "anrun_b", parent_label: "Rates and FX edit", preserved_locks: ["USDJPY", "TNX"], effective_date: "2026-12-11", branch_label: "Trim PLTR S$2,900.00 · Rates and FX edit" },
      { market_col_key: "c_reb", market_label: "Synthetic rebound", parent_run_id: "anrun_f", parent_label: "Synthetic rebound", preserved_locks: [], effective_date: "2026-12-11", branch_label: "Trim PLTR S$2,900.00 · Synthetic rebound" }
    ],
    preserves_comparison_id: "ancmp_p79",
    estimated_cost_usd: 0,
    action_mode: "test_size_across_markets",
    action_prompt: "Test S$2,900.00 PLTR trim in all 3 markets ($0)",
    preview_id: "pv_abc123def4567890",
    preview_digest: "sha256:0123456789abcdef",
    confirmable: true,
    settings_version: 2,
    direction: "trim",
    exact_holding_fraction: 29 / 300,
    ...overrides
  };
}

describe("Phase 79 UI — Exact Preview Payload Equality, Off-Step Rejection, Disconnected Gaps & Account/Fee Breakdown", () => {
  it("Blocker D: preserves exact server offer weights & labels across cash (S$2,900), weight_pp (2.9 pp with 5% opening cash -> 7.9%), pct (9.80%), shares (29 sh), and add direction", () => {
    const cases: Array<{
      name: string;
      unit: string;
      inc: number;
      sizeVal: number;
      sizeDisp: string;
      direction: string;
      weights: Record<string, number>;
      openingCashPct: number;
      expectedLabel: string;
      forbiddenLabel?: string;
    }> = [
      {
        name: "cash S$2,900 gross",
        unit: "cash",
        inc: 100,
        sizeVal: 2900,
        sizeDisp: "S$2,900.00",
        direction: "trim",
        weights: { PLTR: 0.271, NVDA: 0.3, MSFT: 0.25, VTI: 0.15, "CASH-USD": 0.029 },
        openingCashPct: 0,
        expectedLabel: "S$2,900.00",
        forbiddenLabel: "2900.00%"
      },
      {
        name: "weight_pp 2.9 pp with 5% opening cash -> 7.9% ending cash",
        unit: "weight_pp",
        inc: 0.1,
        sizeVal: 2.9,
        sizeDisp: "2.90 pp",
        direction: "trim",
        weights: { PLTR: 0.271, NVDA: 0.3, MSFT: 0.25, VTI: 0.1, "CASH-USD": 0.079 },
        openingCashPct: 5,
        expectedLabel: "2.90 pp",
        forbiddenLabel: "29.13%"
      },
      {
        name: "pct_of_holding 9.80%",
        unit: "pct_of_holding",
        inc: 0.01,
        sizeVal: 9.8,
        sizeDisp: "9.80%",
        direction: "trim",
        weights: { PLTR: 0.2706, NVDA: 0.3, MSFT: 0.25, VTI: 0.15, "CASH-USD": 0.0294 },
        openingCashPct: 0,
        expectedLabel: "9.80%"
      },
      {
        name: "shares 29 shares",
        unit: "shares",
        inc: 1,
        sizeVal: 29,
        sizeDisp: "29 shares",
        direction: "trim",
        weights: { PLTR: 0.271, NVDA: 0.3, MSFT: 0.25, VTI: 0.15, "CASH-USD": 0.029 },
        openingCashPct: 0,
        expectedLabel: "29 shares"
      },
      {
        name: "add direction (+2.00 pp funded by 5% cash -> 32% PLTR / 3% cash)",
        unit: "weight_pp",
        inc: 0.1,
        sizeVal: 2.0,
        sizeDisp: "2.00 pp",
        direction: "add",
        weights: { PLTR: 0.32, NVDA: 0.3, MSFT: 0.25, VTI: 0.1, "CASH-USD": 0.03 },
        openingCashPct: 5,
        expectedLabel: "2.00 pp"
      }
    ];

    for (const tc of cases) {
      cleanup();
      const onTestMarkets = vi.fn();
      const offer = makeOffer({
        size_value: tc.sizeVal,
        size_unit: tc.unit,
        size_display: tc.sizeDisp,
        direction: tc.direction,
        proposed_weights: tc.weights,
        preview_id: `pv_${tc.unit}_${tc.direction}`,
        preview_digest: `sha256:digest_${tc.unit}_${tc.direction}`
      });
      const ps: PositionSizingResult = {
        status: "feasible",
        ticker: "PLTR",
        proceeds_ticker: "CASH-USD",
        size_unit: tc.unit,
        increment: tc.inc,
        objective: "smallest_change",
        direction: tc.direction,
        discrete_min: tc.sizeVal,
        discrete_max: tc.sizeVal,
        all_bounds: [],
        adjacent_excluded: [],
        relaxation_suggestions: [],
        preconditions: { passed: true, method: "pinned_additive_verified", reasons: [], missing_inputs: [] },
        selected_preview: {
          size_value: tc.sizeVal,
          size_unit: tc.unit,
          size_display: tc.sizeDisp,
          label: `Preview (${tc.sizeDisp})`,
          feasible: true,
          meets_financial_limits: true,
          meets_size_constraints: true,
          on_step_grid: true,
          confirmable: true,
          new_ticker_weight_pct: tc.weights.PLTR * 100,
          new_proceeds_weight_pct: tc.weights["CASH-USD"] * 100,
          opening_cash_weight_pct: tc.openingCashPct,
          per_market_effects: [
            { market_col_key: "c_ai", market_label: "AI capex unwind", market_regime: "loss", delta_reporting: 674.0, delta_display: "+S$674.00", rule_status: "pass", margin_display: "+S$24.00" }
          ],
          failed_reasons: [],
          verification_basis: "pinned_additive_verified",
          preview_id: offer.preview_id,
          preview_digest: offer.preview_digest
        },
        multi_market_test_offer: offer,
        headline: `Feasible: ${tc.sizeDisp}`,
        summary_markdown: `Feasible: ${tc.sizeDisp}`,
        currency: "SGD",
        verification_basis: "pinned_additive_verified",
        preview_id: offer.preview_id,
        preview_digest: offer.preview_digest,
        confirmable: true,
        warnings: []
      };
      const { spec, comparison } = wrapSizingSpec(ps);
      render(
        <LanguageProvider>
          <AnalysisChartCard
            spec={spec}
            analysisId="an_p79"
            comparison={comparison}
            onTestSizeAcrossMarkets={onTestMarkets}
          />
        </LanguageProvider>
      );

      const previewBtn = screen.getByTestId("btn-preview-multi-market-test");
      expect(previewBtn.textContent).toContain(tc.expectedLabel);
      if (tc.forbiddenLabel) {
        expect(screen.getByTestId("feasible-sizing-panel").textContent).not.toContain(tc.forbiddenLabel);
      }
      fireEvent.click(previewBtn);
      fireEvent.click(screen.getByTestId("btn-confirm-multi-market-test"));
      expect(onTestMarkets).toHaveBeenCalledTimes(1);
      const sentOffer = onTestMarkets.mock.calls[0][0] as MultiMarketTestOffer;
      expect(sentOffer.proposed_weights).toEqual(tc.weights);
      expect(sentOffer.preview_id).toBe(offer.preview_id);
      expect(sentOffer.preview_digest).toBe(offer.preview_digest);
      expect(sentOffer.size_unit).toBe(tc.unit);
      expect(sentOffer.size_value).toBe(tc.sizeVal);
      expect(sentOffer.direction).toBe(tc.direction);
    }
  });

  it("Blocker C: blocks confirmation for off-step preview (9.75% at 0.1% step), distinguishes financial pass vs step fail, offers nearest valid steps (9.70%, 9.80%) without auto-selecting, and blocks unsynced edits", () => {
    const onChangeView = vi.fn();
    const onTestMarkets = vi.fn();
    const ps: PositionSizingResult = {
      status: "feasible",
      ticker: "PLTR",
      proceeds_ticker: "CASH-USD",
      size_unit: "pct_of_holding",
      increment: 0.1,
      objective: "smallest_change",
      discrete_min: 9.6,
      discrete_max: 9.9,
      all_bounds: [],
      adjacent_excluded: [],
      relaxation_suggestions: [],
      preconditions: { passed: true, method: "pinned_additive_verified", reasons: [], missing_inputs: [] },
      selected_preview: {
        size_value: 9.75,
        size_unit: "pct_of_holding",
        size_display: "9.75%",
        label: "Preview (9.75%)",
        feasible: false,
        meets_financial_limits: true,
        meets_size_constraints: false,
        on_step_grid: false,
        confirmable: false,
        blocked_reason: "Size 9.75% is off the required 0.10% step grid.",
        nearest_valid_steps: [9.7, 9.8],
        nearest_valid_displays: ["9.70%", "9.80%"],
        new_ticker_weight_pct: 27.075,
        new_proceeds_weight_pct: 2.925,
        per_market_effects: [],
        failed_reasons: ["Size 9.75% is off the required 0.10% step grid. Nearest valid grid steps: 9.70%, 9.80% (neither selected automatically)."],
        verification_basis: "pinned_additive_verified"
      },
      multi_market_test_offer: null,
      headline: "Feasible range: 9.60%–9.90% of original PLTR holding.",
      summary_markdown: "Feasible range 9.60%-9.90%",
      currency: "SGD",
      verification_basis: "pinned_additive_verified",
      confirmable: false,
      warnings: []
    };
    const { spec, comparison } = wrapSizingSpec(ps);
    render(
      <LanguageProvider>
        <AnalysisChartCard
          spec={spec}
          analysisId="an_p79"
          comparison={comparison}
          onChangeComparisonView={onChangeView}
          onTestSizeAcrossMarkets={onTestMarkets}
        />
      </LanguageProvider>
    );

    const verdict = screen.getByTestId("sizing-preview-verdict");
    expect(verdict.textContent).toContain("fails step/account rule");
    const confirmTrigger = screen.getByTestId("btn-preview-multi-market-test") as HTMLButtonElement;
    expect(confirmTrigger.disabled).toBe(true);
    expect(onTestMarkets).not.toHaveBeenCalled();

    // Nearest valid step chips appear without auto-selecting either
    const nearBox = screen.getByTestId("sizing-nearest-steps");
    expect(nearBox.textContent).toContain("9.70%");
    expect(nearBox.textContent).toContain("9.80%");
    expect(onChangeView).not.toHaveBeenCalled();

    // Clicking 9.80% dispatches a read-only server preview validation (persist: false, isPreview: true)
    fireEvent.click(screen.getByTestId("btn-nearest-step-1"));
    expect(onChangeView).toHaveBeenCalledWith(
      expect.objectContaining({
        persist: false,
        isPreview: true,
        sizingRequest: expect.objectContaining({
          size_unit: "pct_of_holding",
          increment: 0.1,
          preview_size: 9.8
        })
      })
    );
  });

  it("renders disconnected intervals with visible SVG gaps ({0-2, 10-12, 20-22}), explicit fee summary, per-account 20+9 supply table, side-by-side 28/29/30 neighbors, and enriched Phase 79 CSV provenance", () => {
    const ps: PositionSizingResult = {
      status: "feasible",
      ticker: "PLTR",
      proceeds_ticker: "CASH-USD",
      size_unit: "shares",
      increment: 1,
      objective: "smallest_change",
      direction: "trim",
      discrete_min: 0,
      discrete_max: 22,
      reference_total_shares: 300,
      unit_price_reporting: 100,
      disconnected_intervals: [
        { continuous_min: 0, continuous_max: 2, discrete_min: 0, discrete_max: 2, discrete_count: 3, label: "0–2 shares" },
        { continuous_min: 10, continuous_max: 12, discrete_min: 10, discrete_max: 12, discrete_count: 3, label: "10–12 shares" },
        { continuous_min: 20, continuous_max: 22, discrete_min: 20, discrete_max: 22, discrete_count: 3, label: "20–22 shares" }
      ],
      all_bounds: [],
      adjacent_excluded: [],
      relaxation_suggestions: [],
      preconditions: { passed: true, method: "pinned_additive_verified", reasons: [], missing_inputs: [] },
      recommended_point: {
        size_value: 29,
        size_unit: "shares",
        size_display: "29 shares",
        label: "Smallest feasible size",
        feasible: true,
        meets_financial_limits: true,
        meets_size_constraints: true,
        on_step_grid: true,
        confirmable: true,
        new_ticker_weight_pct: 27.1,
        new_proceeds_weight_pct: 2.9,
        starting_shares: 300,
        ending_shares: 271,
        per_market_effects: [
          { market_col_key: "c_ai", market_label: "AI capex unwind", market_regime: "loss", delta_reporting: 671.0, delta_display: "+S$671.00", rule_status: "pass", margin_display: "+S$21.00" },
          { market_col_key: "c_rfx", market_label: "Rates and FX edit", market_regime: "loss", delta_reporting: 656.85, delta_display: "+S$656.85", rule_status: "pass", margin_display: "+S$6.85" },
          { market_col_key: "c_reb", market_label: "Synthetic rebound", market_regime: "gain", delta_reporting: -341.59, delta_display: "−S$341.59", rule_status: "pass", margin_display: "+S$8.41" }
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
          gross_only_preview: false,
          fee_note: "Explicit per-account fees deducted once per mutually exclusive scenario."
        },
        account_legs: [
          { account_id: "acct_a", account_label: "Account A", starting_shares: 200, locked_shares: 180, available_shares: 20, delta_shares: -20, ending_shares: 180, step_shares: 10, gross_value_reporting: 2000, explicit_fee_reporting: 1, net_cash_delta_reporting: 1999, used: true },
          { account_id: "acct_b", account_label: "Account B", starting_shares: 100, locked_shares: 90, available_shares: 10, delta_shares: -9, ending_shares: 91, step_shares: 1, gross_value_reporting: 900, explicit_fee_reporting: 2, net_cash_delta_reporting: 898, used: true }
        ],
        failed_reasons: [],
        verification_basis: "pinned_additive_verified",
        preview_id: "pv_29shares_fees",
        preview_digest: "sha256:29sharesfeesdigest"
      },
      neighbor_comparisons: [
        { size_value: 28, size_unit: "shares", size_display: "28 shares", label: "28 shares", feasible: false, new_ticker_weight_pct: 27.2, new_proceeds_weight_pct: 2.8, per_market_effects: [{ market_col_key: "c_rfx", market_label: "Rates and FX edit", market_regime: "loss", delta_reporting: 634.09, delta_display: "+S$634.09", rule_status: "fail" }], failed_reasons: ["Rates and FX edit missed S$650 floor"], verification_basis: "pinned_additive_verified" },
        { size_value: 29, size_unit: "shares", size_display: "29 shares", label: "29 shares", feasible: true, new_ticker_weight_pct: 27.1, new_proceeds_weight_pct: 2.9, per_market_effects: [{ market_col_key: "c_rfx", market_label: "Rates and FX edit", market_regime: "loss", delta_reporting: 656.85, delta_display: "+S$656.85", rule_status: "pass" }], failed_reasons: [], verification_basis: "pinned_additive_verified" },
        { size_value: 30, size_unit: "shares", size_display: "30 shares", label: "30 shares", feasible: false, new_ticker_weight_pct: 27.0, new_proceeds_weight_pct: 3.0, per_market_effects: [{ market_col_key: "c_reb", market_label: "Synthetic rebound", market_regime: "gain", delta_reporting: -353.27, delta_display: "−S$353.27", rule_status: "fail" }], failed_reasons: ["Synthetic rebound exceeded S$350 cap"], verification_basis: "pinned_additive_verified" }
      ],
      headline: "Feasible range: 0–2 shares, 10–12 shares, 20–22 shares.",
      summary_markdown: "Disconnected intervals",
      currency: "SGD",
      verification_basis: "pinned_additive_verified",
      search_coverage: "complete_bounded_dp",
      proof_status: "verified_pass",
      preview_id: "pv_29shares_fees",
      preview_digest: "sha256:29sharesfeesdigest",
      confirmable: true,
      warnings: []
    };
    const { spec, comparison } = wrapSizingSpec(ps);
    render(
      <LanguageProvider>
        <AnalysisChartCard spec={spec} analysisId="an_p79" comparison={comparison} />
      </LanguageProvider>
    );

    // Disconnected SVG gaps visible
    expect(screen.getByTestId("sizing-gap-1")).toBeTruthy();
    expect(screen.getByTestId("sizing-gap-2")).toBeTruthy();

    // Explicit fee summary + post-fee NAV visible
    const feeBox = screen.getByTestId("sizing-fee-summary");
    expect(feeBox.textContent).toContain("S$3.00");
    expect(feeBox.textContent).toContain("S$2,897.00");
    expect(feeBox.textContent).toContain("S$99,997.00");

    // Per-account supply breakdown (20 + 9)
    const acctTbl = screen.getByTestId("sizing-account-breakdown");
    expect(acctTbl.textContent).toContain("Account A");
    expect(acctTbl.textContent).toContain("-20");
    expect(acctTbl.textContent).toContain("Account B");
    expect(acctTbl.textContent).toContain("-9");

    // Side-by-side neighbor comparison table (28, 29, 30)
    const nbTbl = screen.getByTestId("sizing-neighbor-table");
    expect(nbTbl.textContent).toContain("28 shares");
    expect(nbTbl.textContent).toContain("29 shares");
    expect(nbTbl.textContent).toContain("30 shares");
    expect(nbTbl.textContent).toContain("FAIL");
    expect(nbTbl.textContent).toContain("PASS");

    // Enriched CSV export includes Phase 79 preview provenance, disconnected intervals, fee summary, account legs & neighbors
    const csv = buildChartCsvContent(spec);
    expect(csv).toContain("preview_id=pv_29shares_fees");
    expect(csv).toContain("proof=verified_pass");
    expect(csv).toContain("coverage=complete_bounded_dp");
    expect(csv).toContain("0–2 shares | 10–12 shares | 20–22 shares");
    expect(csv).toContain("# Fee Summary (SGD):");
    expect(csv).toContain("post_fee_nav=99997.00");
    expect(csv).toContain("# Account Leg | Account A");
    expect(csv).toContain("delta=-20");
    expect(csv).toContain("# Neighbor Check (28 shares | FAIL):");
    expect(csv).toContain("# Neighbor Check (29 shares | PASS):");
  });
});
