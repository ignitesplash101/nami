/** Shared typed fixture builders for Ask Nami comparison & feasible-sizing Vitest suites. */
import type {
  AnalysisChartSpec,
  AnalysisComparisonResponse,
  ChartProvenance,
  ComparisonMatrixView,
  PositionSizingResult,
  WaterfallBarPoint
} from "./askApi";

export function makeReleaseSixMatrix(): ComparisonMatrixView {
  return {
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
      {
        row_idx: 0,
        col_idx: 0,
        row_key: "r_full",
        row_label: "Full book",
        col_key: "c_ai",
        col_label: "AI capex unwind",
        run_id: "anrun_a",
        available: true,
        status: "present",
        pnl_pct: -0.1821,
        pnl_reporting: -18205.26
      },
      {
        row_idx: 0,
        col_idx: 1,
        row_key: "r_full",
        row_label: "Full book",
        col_key: "c_rfx",
        col_label: "Rates and FX edit",
        run_id: "anrun_b",
        available: true,
        status: "present",
        pnl_pct: -0.1811,
        pnl_reporting: -18113.69
      },
      {
        row_idx: 0,
        col_idx: 2,
        row_key: "r_full",
        row_label: "Full book",
        col_key: "c_reb",
        col_label: "Synthetic rebound",
        run_id: "anrun_f",
        available: true,
        status: "present",
        pnl_pct: 0.0911,
        pnl_reporting: 9112.06
      },
      {
        row_idx: 1,
        col_idx: 0,
        row_key: "r_trim",
        row_label: "Trim PLTR",
        col_key: "c_ai",
        col_label: "AI capex unwind",
        run_id: "anrun_c",
        available: true,
        status: "present",
        pnl_pct: -0.1751,
        pnl_reporting: -17509.12
      },
      {
        row_idx: 1,
        col_idx: 1,
        row_key: "r_trim",
        row_label: "Trim PLTR",
        col_key: "c_rfx",
        col_label: "Rates and FX edit",
        run_id: "anrun_d",
        available: true,
        status: "present",
        pnl_pct: -0.1743,
        pnl_reporting: -17432.38
      },
      {
        row_idx: 1,
        col_idx: 2,
        row_key: "r_trim",
        row_label: "Trim PLTR",
        col_key: "c_reb",
        col_label: "Synthetic rebound",
        run_id: "anrun_g",
        available: true,
        status: "present",
        pnl_pct: 0.0876,
        pnl_reporting: 8762.5
      }
    ],
    reference_row_idx: 0,
    portfolio_effects_by_col: [],
    shock_effects_by_row: [],
    comparability_warnings: [],
    confounding_warnings: [],
    missing_cells_count: 0
  };
}

export function makeBaseProvenance(overrides?: Partial<ChartProvenance>): ChartProvenance {
  return {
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
    disclaimer: "Hypothetical stress explorer; educational/research use only.",
    ...overrides
  };
}

export function makeSizingComparisonFixture(
  ps: PositionSizingResult,
  opts?: {
    chartId?: string;
    comparisonId?: string;
    analysisId?: string;
    chartVersion?: number;
    title?: string;
    directionNote?: string;
    waterfallBars?: WaterfallBarPoint[];
    tableColumns?: string[];
    tableRows?: string[][];
    deepLinkPath?: string;
    summaryMarkdown?: string;
  }
): {
  spec: AnalysisChartSpec;
  comparison: AnalysisComparisonResponse;
} {
  const matrix = makeReleaseSixMatrix();
  const chartId = opts?.chartId ?? "ch_p79";
  const comparisonId = opts?.comparisonId ?? "ancmp_p79";
  const analysisId = opts?.analysisId ?? "an_p79";
  const spec: AnalysisChartSpec = {
    spec_version: "nami-chart-v1",
    chart_id: chartId,
    chart_type: "scenario_comparison",
    chart_version: opts?.chartVersion ?? 2,
    run_id: "anrun_c",
    compared_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
    title: opts?.title ?? "Phase 79 Sizing",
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
    waterfall_bars: opts?.waterfallBars ?? [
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
      comparison_id: comparisonId,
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
      direction_note: opts?.directionNote ?? "Allocation change",
      other_expanded: false,
      other_children: [],
      has_shapley: false,
      only_shocks_changed: false,
      comparison_mode: "matrix",
      ordered_run_ids: ["anrun_a", "anrun_b", "anrun_c", "anrun_d", "anrun_f", "anrun_g"],
      matrix,
      position_sizing: ps
    },
    table_columns: opts?.tableColumns ?? ["Item", "Change (SGD)"],
    table_rows: opts?.tableRows ?? [],
    warnings: [],
    provenance: makeBaseProvenance(),
    deep_link_path: opts?.deepLinkPath ?? `/?analysis=${analysisId}&cmp=${comparisonId}`
  };
  const comparison: AnalysisComparisonResponse = {
    comparison_id: comparisonId,
    analysis_id: analysisId,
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
    summary_markdown: opts?.summaryMarkdown ?? ps.headline,
    facts: [],
    warnings: []
  };
  return { spec, comparison };
}
