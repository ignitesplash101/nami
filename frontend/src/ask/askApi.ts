/** Lazy-only typed & runtime-validated API client for Phase 73 Interactive Analysis (`/api/analysis/*`). */
import type { UnifiedPortfolioSelector } from "../types";

export interface SelectionContext {
  analysis_id?: string | null;
  run_id?: string | null;
  chart_id?: string | null;
  chart_version?: number | null;
  mark_type?: string | null;
  mark_id?: string | null;
  row_idx?: number | null;
  col_idx?: number | null;
  x_factor?: string | null;
  x_shock_native?: number | null;
  y_factor?: string | null;
  y_shock_native?: number | null;
  comparison_id?: string | null;
  baseline_run_id?: string | null;
  target_run_id?: string | null;
}

export interface ComparisonFactorTerm {
  factor: string;
  label: string;
  delta_pct: number;
  delta_reporting?: number | null;
  shock_before_display?: string | null;
  shock_after_display?: string | null;
}

export interface ComparisonBridgeRow {
  id: string;
  key: string;
  label: string;
  group_kind: string;
  baseline_pct: number;
  target_pct: number;
  delta_pct: number;
  baseline_reporting?: number | null;
  target_reporting?: number | null;
  delta_reporting?: number | null;
  baseline_weight?: number | null;
  target_weight?: number | null;
  status: string;
  contrarian: boolean;
  account?: string | null;
  instrument_id?: string | null;
  risk_proxy?: string | null;
  factor_terms: ComparisonFactorTerm[];
  children_count?: number | null;
  children?: ComparisonBridgeRow[];
}

export interface ComparisonBreakdownView {
  kind: string;
  label: string;
  method_note: string;
  ranking_mode: string;
  top_n?: number | null;
  rows: ComparisonBridgeRow[];
  all_rows: ComparisonBridgeRow[];
  sum_delta_pct: number;
  sum_delta_reporting?: number | null;
  residual_pct: number;
  residual_reporting?: number | null;
  rounding_residual_reporting?: number | null;
  reconciled: boolean;
  other_count: number;
  other_delta_pct: number;
  other_delta_reporting?: number | null;
  sign_explanation: string;
}

export interface ComparisonComparability {
  only_shocks_changed: boolean;
  same_shocks?: boolean;
  is_identical_inputs?: boolean;
  same_scope: boolean;
  same_nav: boolean;
  same_holdings: boolean;
  same_pricing_date: boolean;
  same_fx_date: boolean;
  same_factor_date: boolean;
  same_model_version: boolean;
  same_horizon: boolean;
  nav_baseline_reporting?: number | null;
  nav_target_reporting?: number | null;
  nav_size_effect_reporting?: number | null;
  return_change_effect_reporting?: number | null;
  common_nav_delta_reporting?: number | null;
  allocation_effect_pct?: number | null;
  shock_effect_pct?: number | null;
  interaction_residual_pct?: number | null;
  model_drift_pct?: number | null;
  attribution_status?: string;
  reference_book_label?: string | null;
  reference_scenario_label?: string | null;
  unknown_return_tickers?: string[];
  lock_only_differences?: string[];
  differences: string[];
  can_decompose_holdings: boolean;
  can_decompose_factors: boolean;
  unavailable_reason?: string | null;
}

export interface ComparisonAxisEntry {
  key: string;
  label: string;
}

export interface MissingCaseOffer {
  label: string;
  parent_run_id: string;
  parent_label: string;
  portfolio_source_run_id: string;
  portfolio_source_label: string;
  position_diff_summary: string;
  preserved_locks: string[];
  effective_date?: string | null;
  estimated_cost_usd: number;
  action_mode: string;
  action_prompt: string;
}

export interface ComparisonMatrixCell {
  row_idx: number;
  col_idx: number;
  row_key: string;
  row_label: string;
  col_key: string;
  col_label: string;
  run_id?: string | null;
  run_label?: string | null;
  distinguishable_label?: string | null;
  pnl_pct?: number | null;
  pnl_reporting?: number | null;
  status?: "present" | "missing" | "conflict" | string;
  direction?: string | null;
  conflict_run_ids?: string[];
  available?: boolean;
  missing_offer?: MissingCaseOffer | null;
}

export interface ComparisonMatrixDiff {
  key: string;
  label: string;
  row_idx?: number | null;
  col_idx?: number | null;
  baseline_row_idx?: number | null;
  baseline_col_idx?: number | null;
  from_run_id?: string | null;
  to_run_id?: string | null;
  baseline_pnl_pct?: number | null;
  baseline_pnl_reporting?: number | null;
  target_pnl_pct?: number | null;
  target_pnl_reporting?: number | null;
  delta_pct?: number | null;
  delta_reporting?: number | null;
  available: boolean;
  direction?: "improved" | "worsened" | "unchanged" | "unavailable" | string | null;
  market_regime?: "loss" | "gain" | "zero_crossing" | "flat" | "unknown" | string | null;
  explanation: string;
  formula?: string | null;
  driver_summary?: string | null;
}

export interface ComparisonInteractionDetail {
  label?: string | null;
  row_idx?: number | null;
  col0_idx?: number | null;
  col1_idx?: number | null;
  col0_label?: string | null;
  col1_label?: string | null;
  delta_pct: number;
  delta_reporting?: number | null;
  trim_under_col0_pct: number;
  trim_under_col0_reporting?: number | null;
  trim_under_col1_pct: number;
  trim_under_col1_reporting?: number | null;
  shock_under_row0_pct: number;
  shock_under_row0_reporting?: number | null;
  shock_under_row1_pct: number;
  shock_under_row1_reporting?: number | null;
  combined_pct: number;
  combined_reporting?: number | null;
  key_ticker?: string | null;
  key_ticker_col0_pct?: number | null;
  key_ticker_col0_reporting?: number | null;
  key_ticker_col1_pct?: number | null;
  key_ticker_col1_reporting?: number | null;
  explanation_markdown: string;
}

export interface ComparisonThresholdRule {
  rule_id: string;
  label: string;
  kind:
    | "min_savings"
    | "max_upside_cost"
    | "min_delta_vs_baseline"
    | "max_drag_vs_baseline"
    | "min_absolute_pnl"
    | "max_regret"
    | string;
  market_run_ids?: string[];
  market_col_keys?: string[];
  market_role?: "selloff" | "rebound" | "all" | string | null;
  portfolio_row_key?: string | null;
  threshold_value: number;
  currency?: string | null;
  unit?: "reporting_money" | "pct_points" | "fraction" | string;
  comparator?: ">=" | "<=" | string | null;
  metric?: string | null;
  reference_portfolio_key?: string | null;
  alternate_portfolio_key?: string | null;
  enabled?: boolean;
}

export interface ThresholdRuleMutation {
  op: "add" | "update" | "remove" | "clear_all" | "replace_all" | "undo";
  rule_id?: string | null;
  rules?: ComparisonThresholdRule[];
  expected_settings_version?: number | null;
  is_preview?: boolean;
}

export interface ThresholdRuleChangeSummary {
  rule_id: string;
  label: string;
  action: "added" | "updated" | "removed" | "cleared" | "unchanged" | string;
  before_display?: string | null;
  after_display?: string | null;
  before_value?: number | null;
  after_value?: number | null;
  currency?: string | null;
}

export interface ComparisonThresholdCheck {
  rule_id: string;
  label: string;
  kind: string;
  market_col_key: string;
  market_label: string;
  baseline_run_id?: string | null;
  alternate_run_id?: string | null;
  status: "pass" | "fail" | "not_evaluable" | string;
  observed_value?: number | null;
  threshold_value: number;
  margin?: number | null;
  unit: string;
  currency?: string | null;
  original_threshold_value: number;
  original_currency?: string | null;
  observed_display: string;
  threshold_display: string;
  margin_display: string;
  missing_reason?: string | null;
  formula?: string | null;
}

export interface ComparisonThresholdEvaluation {
  overall_status: "pass" | "fail" | "incomplete" | "none" | string;
  headline: string;
  reference_portfolio_label: string;
  alternate_portfolio_label: string;
  rules: ComparisonThresholdRule[];
  checks: ComparisonThresholdCheck[];
  missing_cases: MissingCaseOffer[];
  currency: string;
  base_threshold_currency?: string | null;
  borderline_notes: string[];
  failed_checks_count?: number;
  passed_checks_count?: number;
  not_evaluable_checks_count?: number;
  has_known_failure_with_incomplete_coverage?: boolean;
  binding_failure_summary?: string | null;
  limit_changes?: ThresholdRuleChangeSummary[];
  settings_version?: number;
  is_preview?: boolean;
  can_undo?: boolean;
}

export interface SizingAccountConfig {
  account_id: string;
  account_label?: string | null;
  tax_wrapper?: string | null;
  instrument_id?: string | null;
  total_shares: number;
  locked_shares?: number;
  locked?: boolean;
  excluded?: boolean;
  step_shares?: number | null;
  fee_fixed_reporting?: number | null;
  fee_bps?: number | null;
  unit_price_reporting?: number | null;
  allow_fractional?: boolean;
  cash_available_reporting?: number | null;
  fee_currency?: string | null;
  unit_price_currency?: string | null;
}

export interface SizingAccountLeg {
  account_id: string;
  account_label: string;
  tax_wrapper?: string | null;
  instrument_id?: string | null;
  starting_shares: number;
  locked_shares: number;
  available_shares: number;
  delta_shares: number;
  ending_shares: number;
  step_shares: number;
  gross_value_reporting: number;
  explicit_fee_reporting: number;
  net_cash_delta_reporting: number;
  used: boolean;
  locked_reason?: string | null;
  cash_available_reporting?: number | null;
  fee_known?: boolean;
}

export interface SizingFeeSummary {
  currency: string;
  gross_transfer_reporting: number;
  total_fee_reporting: number;
  net_cash_delta_reporting: number;
  opening_nav_reporting: number;
  post_fee_nav_reporting: number;
  fee_applied: boolean;
  fee_schedule_complete: boolean;
  gross_only_preview: boolean;
  fee_note?: string;
}

export interface MultiMarketPredictedVsActualRow {
  market_col_key: string;
  market_label: string;
  parent_run_id: string;
  child_run_id: string;
  predicted_delta_reporting?: number | null;
  actual_delta_reporting?: number | null;
  discrepancy_reporting?: number | null;
  within_tolerance: boolean;
  note?: string | null;
  currency?: string | null;
  predicted_gross_delta_reporting?: number | null;
  actual_gross_delta_reporting?: number | null;
  explicit_fee_reporting?: number | null;
  tolerance_reporting?: number | null;
  status?:
    | "verified"
    | "discrepancy"
    | "limit_flipped"
    | "missing_prediction"
    | "failed"
    | string;
  limit_flipped?: boolean;
  cause?: string | null;
  recovery_action?: string | null;
}

export interface SizingVerificationReport {
  verification_status: string;
  verification_summary?: string | null;
  predicted_vs_actual: MultiMarketPredictedVsActualRow[];
  partial_failures: string[];
  original_comparison_id?: string | null;
  currency?: string | null;
}

export interface PositionSizingRequest {
  ticker?: string | null;
  proceeds_ticker?: string | null;
  size_unit?: "pct_of_holding" | "weight_pp" | "shares" | "cash" | "lots" | string;
  increment?: number | null;
  objective?:
    | "smallest_change"
    | "largest_change"
    | "feasible_range"
    | "min_rebound_cost"
    | "max_selloff_protection"
    | string;
  direction?: "trim" | "add" | string | null;
  lot_size?: number | null;
  preview_size?: number | null;
  allow_new_runs?: boolean;
  min_bound?: number | null;
  max_bound?: number | null;
  locked_accounts?: string[];
  excluded_accounts?: string[];
  account_constraints?: SizingAccountConfig[];
  include_fees?: boolean;
  compare_sizes?: number[];
  client_tab_id?: string | null;
  preview_id?: string | null;
  gross_only_if_fees_missing?: boolean;
  size_currency?: string | null;
  weight_only_research?: boolean;
}

export interface PositionSizingPreconditionCheck {
  passed: boolean;
  method: "pinned_additive_verified" | "engine_verified" | "unsupported" | string;
  reference_size_pct?: number | null;
  reference_ticker_weight_pct?: number | null;
  alternate_ticker_weight_pct?: number | null;
  proceeds_ticker?: string | null;
  reasons: string[];
  missing_inputs: string[];
}

export interface SizingConstraintBound {
  rule_id: string;
  rule_label: string;
  market_col_key: string;
  market_label: string;
  kind: string;
  bound_side: "lower" | "upper" | "infeasible" | "unconstrained" | string;
  continuous_size?: number | null;
  discrete_size?: number | null;
  is_binding: boolean;
  equation: string;
}

export interface SizingMarketEffect {
  market_col_key: string;
  market_label: string;
  market_regime: string;
  reference_pnl_reporting?: number | null;
  projected_pnl_reporting?: number | null;
  delta_reporting?: number | null;
  delta_pct?: number | null;
  delta_display: string;
  baseline_example_delta_reporting?: number | null;
  baseline_example_delta_display?: string | null;
  rule_status?: "pass" | "fail" | "not_evaluable" | string | null;
  margin_reporting?: number | null;
  margin_display?: string | null;
}

export interface SizingCandidatePoint {
  size_value: number;
  size_unit: string;
  size_display: string;
  label: string;
  feasible: boolean;
  new_ticker_weight_pct: number;
  new_proceeds_weight_pct: number;
  per_market_effects: SizingMarketEffect[];
  failed_reasons: string[];
  verification_basis: string;
  exact_holding_fraction?: number | null;
  converted_pct_of_holding?: number | null;
  converted_weight_pp?: number | null;
  converted_gross_cash_reporting?: number | null;
  converted_net_cash_reporting?: number | null;
  converted_shares?: number | null;
  converted_lots?: number | null;
  starting_shares?: number | null;
  ending_shares?: number | null;
  opening_cash_weight_pct?: number | null;
  meets_financial_limits?: boolean;
  meets_size_constraints?: boolean;
  on_step_grid?: boolean;
  nearest_valid_steps?: number[];
  nearest_valid_displays?: string[];
  account_legs?: SizingAccountLeg[];
  fee_summary?: SizingFeeSummary | null;
  tied_account_splits?: string[];
  confirmable?: boolean;
  blocked_reason?: string | null;
  preview_id?: string | null;
  preview_digest?: string | null;
  fee_known_for_all_used_accounts?: boolean;
  objective_score?: number | null;
}

export interface SizingRelaxationSuggestion {
  rule_id: string;
  rule_label: string;
  market_label: string;
  current_limit_value: number;
  current_limit_display: string;
  suggested_limit_value: number;
  suggested_limit_display: string;
  delta_value: number;
  delta_display: string;
  resulting_size_value: number;
  resulting_size_display: string;
  explanation: string;
}

export interface MultiMarketChildPlan {
  market_col_key: string;
  market_label: string;
  parent_run_id: string;
  parent_label: string;
  preserved_locks: string[];
  effective_date?: string | null;
  branch_label: string;
}

export interface MultiMarketTestOffer {
  ticker: string;
  proceeds_ticker: string;
  size_value: number;
  size_unit: string;
  size_display: string;
  proposed_weights: Record<string, number>;
  position_diff_summary: string;
  child_market_plans: MultiMarketChildPlan[];
  preserves_comparison_id?: string | null;
  estimated_cost_usd: number;
  action_mode: string;
  action_prompt: string;
  preview_id?: string | null;
  preview_digest?: string | null;
  confirmable?: boolean;
  blocked_reason?: string | null;
  settings_version?: number | null;
  direction?: "trim" | "add" | string | null;
  exact_holding_fraction?: number | null;
  account_legs?: SizingAccountLeg[];
  fee_summary?: SizingFeeSummary | null;
  predicted_effects_by_parent?: Record<string, number>;
  expires_at?: string | null;
  currency?: string | null;
  account_plan_digest?: string | null;
}

export interface SizingInterval {
  continuous_min: number;
  continuous_max: number;
  discrete_min?: number | null;
  discrete_max?: number | null;
  discrete_count?: number | null;
  label?: string | null;
}

export interface PositionSizingResult {
  status: "feasible" | "infeasible" | "incomplete" | "unsupported" | string;
  ticker: string;
  proceeds_ticker: string;
  size_unit: string;
  increment: number;
  objective: string;
  direction?: "trim" | "add" | string;
  lot_size?: number | null;
  current_example_size?: number | null;
  current_example_feasible?: boolean | null;
  continuous_min?: number | null;
  continuous_max?: number | null;
  discrete_min?: number | null;
  discrete_max?: number | null;
  intervals?: SizingInterval[];
  feasible_sizes?: number[];
  disconnected_intervals?: SizingInterval[];
  lower_binding_constraint?: SizingConstraintBound | null;
  upper_binding_constraint?: SizingConstraintBound | null;
  all_bounds: SizingConstraintBound[];
  recommended_point?: SizingCandidatePoint | null;
  upper_boundary_point?: SizingCandidatePoint | null;
  current_example_point?: SizingCandidatePoint | null;
  selected_preview?: SizingCandidatePoint | null;
  adjacent_excluded: SizingCandidatePoint[];
  neighbor_comparisons?: SizingCandidatePoint[];
  relaxation_suggestions: SizingRelaxationSuggestion[];
  preconditions: PositionSizingPreconditionCheck;
  multi_market_test_offer?: MultiMarketTestOffer | null;
  headline: string;
  summary_markdown: string;
  currency: string;
  verification_basis: string;
  search_coverage?: string;
  search_bound_note?: string | null;
  proof_status?: string;
  fee_model_note?: string | null;
  opening_cash_weight_pct?: number | null;
  reference_total_shares?: number | null;
  unit_price_reporting?: number | null;
  preview_id?: string | null;
  preview_digest?: string | null;
  confirmable?: boolean;
  active_request?: PositionSizingRequest | null;
  non_monotonic_note?: string | null;
  data_completeness?: string | null;
  account_feasibility?: string | null;
  work_steps_evaluated?: number | null;
  warnings: string[];
}

export interface PortfolioCrossMarketSummary {
  row_idx: number;
  portfolio_key: string;
  portfolio_label: string;
  is_reference: boolean;
  present_markets: number;
  total_markets: number;
  missing_markets: number;
  matched_markets: number;
  wins: number;
  ties: number;
  losses: number;
  best_pnl_pct?: number | null;
  best_pnl_reporting?: number | null;
  best_market_label?: string | null;
  worst_pnl_pct?: number | null;
  worst_pnl_reporting?: number | null;
  worst_market_label?: string | null;
  max_regret_pct?: number | null;
  max_regret_reporting?: number | null;
  max_regret_market_key?: string | null;
  max_regret_market_label?: string | null;
  partial_regret_coverage?: boolean;
  shared_subset_only?: boolean;
}

export interface ConflictingDuplicateCell {
  row_idx: number;
  col_idx: number;
  row_label: string;
  col_label: string;
  run_ids: string[];
  reasons: string[];
}

export interface ReplayVerificationResult {
  status:
    | "verified_recomputation"
    | "within_tolerance"
    | "stored_only"
    | "unavailable_inputs"
    | "mismatch"
    | string;
  recomputed: boolean;
  stored_pnl_pct?: number | null;
  replayed_pnl_pct?: number | null;
  abs_diff_pct?: number | null;
  max_ticker_diff_pct?: number | null;
  tolerance_pct: number;
  input_hash_matched?: boolean | null;
  factor_date_stored?: string | null;
  factor_date_replayed?: string | null;
  reason: string;
}

export interface ComparisonMatrixView {
  row_dimension_label: string;
  col_dimension_label: string;
  rows: ComparisonAxisEntry[];
  cols: ComparisonAxisEntry[];
  cells: ComparisonMatrixCell[];
  reference_row_idx?: number;
  portfolio_effects_by_col: ComparisonMatrixDiff[];
  shock_effects_by_row: ComparisonMatrixDiff[];
  interaction?: ComparisonInteractionDetail | null;
  interactions?: ComparisonInteractionDetail[];
  portfolio_summaries?: PortfolioCrossMarketSummary[];
  minimax_regret_row_idx?: number | null;
  dominance_summary?: string | null;
  conflicting_duplicates?: ConflictingDuplicateCell[];
  threshold_evaluation?: ComparisonThresholdEvaluation | null;
  comparability_warnings: string[];
  confounding_warnings: string[];
  missing_cells_count: number;
}

export interface ComparisonCaseRankRow {
  rank: number;
  run_id: string;
  label: string;
  distinguishable_label: string;
  input_order_idx: number;
  pnl_pct?: number | null;
  pnl_reporting?: number | null;
  gap_vs_best_pct?: number | null;
  gap_vs_best_reporting?: number | null;
  gap_vs_prev_pct?: number | null;
  gap_vs_prev_reporting?: number | null;
  is_tied_with_prev: boolean;
  portfolio_sig: string;
  shock_sig: string;
}

export interface ComparisonRankingSummary {
  metric: string;
  case_count: number;
  winner_run_id: string;
  winner_label: string;
  runner_up_run_id?: string | null;
  runner_up_label?: string | null;
  lead_over_runner_up_pct?: number | null;
  lead_over_runner_up_reporting?: number | null;
  has_tie_for_first: boolean;
  tied_winner_ids: string[];
  winner_vs_runner_up_diff_summary: string;
  rows: ComparisonCaseRankRow[];
}

export interface PersistedComparisonView {
  comparison_id: string;
  analysis_id: string;
  baseline_run_id: string;
  target_run_id: string;
  reference_run_id?: string | null;
  run_ids?: string[];
  baseline_hash: string;
  target_hash: string;
  reporting_currency: string;
  active_tab: string;
  factor_method?: string | null;
  comparison_mode?: string | null;
  sort_metric?: string | null;
  fx_basis_note?: string | null;
  language?: string | null;
  top_n?: number | null;
  ranking_mode?: string | null;
  expand_other: boolean;
  selected_mark_id?: string | null;
  threshold_rules?: ComparisonThresholdRule[];
  chart_version: number;
  settings_version?: number;
  previous_threshold_rules?: ComparisonThresholdRule[];
  previous_settings_version?: number | null;
  is_preview?: boolean;
  source_comparison_id?: string | null;
  preview_sizing_value?: number | null;
  preview_sizing_unit?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ComparisonBridgeChartMeta {
  comparison_id: string;
  baseline_run_id: string;
  target_run_id: string;
  reference_run_id?: string | null;
  baseline_label: string;
  target_label: string;
  baseline_pnl_pct: number;
  target_pnl_pct: number;
  delta_pnl_pct: number;
  baseline_pnl_reporting?: number | null;
  target_pnl_reporting?: number | null;
  delta_pnl_reporting?: number | null;
  active_group_by: string;
  active_factor_method?: string | null;
  direction_note: string;
  other_expanded: boolean;
  other_children: ComparisonBridgeRow[];
  has_shapley: boolean;
  only_shocks_changed: boolean;
  comparison_mode?: string | null;
  ordered_run_ids?: string[];
  matrix?: ComparisonMatrixView | null;
  ranking?: ComparisonRankingSummary | null;
  threshold_evaluation?: ComparisonThresholdEvaluation | null;
  position_sizing?: PositionSizingResult | null;
  missing_case_offers?: MissingCaseOffer[];
}

export interface AnalysisRunSummary {
  run_id: string;
  analysis_id: string;
  parent_run_id?: string | null;
  branch_label: string;
  operation_kind: string;
  analysis_kind: string;
  scope_label: string;
  reporting_currency: string;
  nav_reporting?: number | null;
  headline_metric_label: string;
  headline_pct?: number | null;
  headline_reporting?: number | null;
  effective_pricing_date?: string | null;
  effective_fx_date?: string | null;
  effective_factor_date?: string | null;
  holdings_basis?: string;
  horizon_label?: string;
  model_version?: string;
  input_pin_hash?: string;
  fx_snapshot_id?: string | null;
  data_complete?: boolean | null;
  excluded_balance_count?: number;
  locked_factors: string[];
  created_at: string;
}

export interface AnalysisComparisonResponse {
  comparison_id?: string | null;
  analysis_id: string;
  comparison_mode?: string;
  ordered_run_ids?: string[];
  reference_run_id?: string | null;
  baseline_run_id?: string | null;
  target_run_id?: string | null;
  baseline_hash?: string | null;
  target_hash?: string | null;
  reporting_currency: string;
  fx_snapshot?: FxSnapshotMetadata | null;
  comparability?: ComparisonComparability | null;
  baseline_pnl_pct?: number | null;
  target_pnl_pct?: number | null;
  headline_delta_pct?: number | null;
  baseline_pnl_reporting?: number | null;
  target_pnl_reporting?: number | null;
  headline_delta_reporting?: number | null;
  runs: AnalysisRunSummary[];
  ranking?: ComparisonRankingSummary | null;
  matrix?: ComparisonMatrixView | null;
  threshold_evaluation?: ComparisonThresholdEvaluation | null;
  position_sizing?: PositionSizingResult | null;
  coverage_warnings?: string[];
  missing_case_offers?: MissingCaseOffer[];
  stale_or_missing_run_ids?: string[];
  driver_differences: AssumptionDiffRow[];
  holdings_breakdown?: ComparisonBreakdownView | null;
  factors_direct_breakdown?: ComparisonBreakdownView | null;
  factors_shapley_breakdown?: ComparisonBreakdownView | null;
  chart: AnalysisChartSpec;
  holdings_chart?: AnalysisChartSpec | null;
  factors_chart?: AnalysisChartSpec | null;
  summary_markdown: string;
  facts: TraceableFact[];
  deep_link_path?: string | null;
  persisted_view?: PersistedComparisonView | null;
  warnings: string[];
}

export interface FxLegMetadata {
  pair: string;
  rate: number;
  source: string;
  observation_date?: string | null;
  fallback_used: boolean;
}

export interface FxSnapshotMetadata {
  snapshot_id: string;
  base_currency: string;
  quote_currency: string;
  effective_rate: number;
  quote_convention: string;
  source: string;
  observation_date?: string | null;
  effective_close?: string | null;
  verified: boolean;
  fallback_used: boolean;
  mismatched_closes: boolean;
  legs: FxLegMetadata[];
  note?: string | null;
}

export interface AssumptionDiffRow {
  key: string;
  label: string;
  unit: string;
  before?: number | null;
  after?: number | null;
  delta?: number | null;
  before_display: string;
  after_display: string;
  locked: boolean;
  source: string;
}

export interface TraceableCalculationRow {
  item: string;
  value: number;
  display: string;
  detail: string;
}

export interface TraceableFact {
  label: string;
  value_display: string;
  run_id: string;
  metric: string;
  formula: string;
  denominator?: string | null;
  sign_convention: string;
  currency: string;
  horizon: string;
  exclusions: string[];
  rows: TraceableCalculationRow[];
}

export interface WaterfallBarPoint {
  id: string;
  label: string;
  start_pct: number;
  end_pct: number;
  delta_pct: number;
  delta_reporting?: number | null;
  is_residual: boolean;
  is_total: boolean;
  is_proxy: boolean;
  is_other?: boolean;
  other_count?: number | null;
  contrarian?: boolean;
  baseline_pct?: number | null;
  target_pct?: number | null;
  baseline_reporting?: number | null;
  target_reporting?: number | null;
  status?: string | null;
}

export interface ScatterPoint {
  id: string;
  ticker: string;
  label: string;
  capital_weight: number;
  risk_share: number;
  risk_to_capital_ratio: number;
  scenario_loss_pct?: number | null;
  scenario_loss_reporting?: number | null;
  sector?: string | null;
  account?: string | null;
}

export interface SensitivityHeatmapCell {
  row_idx: number;
  col_idx: number;
  x_factor: string;
  x_shock_native: number;
  x_label: string;
  y_factor: string;
  y_shock_native: number;
  y_label: string;
  pnl_pct: number;
  pnl_reporting?: number | null;
  top_driver_ticker?: string | null;
  top_driver_pnl_pct?: number | null;
  holding_impacts_pct?: Record<string, number>;
  is_reference: boolean;
  is_exact_parent?: boolean;
  is_nearest_parent?: boolean;
  is_worst: boolean;
  is_best: boolean;
}

export interface SensitivityHeatmapGrid {
  parent_run_id: string;
  x_factor: string;
  x_factor_label: string;
  x_unit: string;
  x_steps_label: string[];
  x_steps_native: number[];
  y_factor: string;
  y_factor_label: string;
  y_unit: string;
  y_steps_label: string[];
  y_steps_native: number[];
  cells: SensitivityHeatmapCell[];
  reference_cell?: [number, number] | null;
  nearest_grid_cell?: [number, number] | null;
  parent_exact_on_grid?: boolean;
  parent_baseline_pnl_pct?: number | null;
  parent_baseline_pnl_reporting?: number | null;
  parent_x_shock_native?: number | null;
  parent_x_label?: string | null;
  parent_y_shock_native?: number | null;
  parent_y_label?: string | null;
  worst_cell: [number, number];
  best_cell: [number, number];
  worst_cell_explanation: string;
}

export interface ChartDataPoint {
  id: string;
  label: string;
  value: number;
  secondary_value?: number | null;
  pct_value?: number | null;
  category?: string | null;
  color_role: string;
  detail?: string | null;
  infeasible: boolean;
  is_reference: boolean;
}

export interface ChartSeries {
  id: string;
  label: string;
  unit: string;
  color_role: string;
  points: ChartDataPoint[];
}

export interface ChartProvenance {
  run_id: string;
  scope_label: string;
  reporting_currency: string;
  effective_pricing_date?: string | null;
  effective_fx_date?: string | null;
  effective_factor_date?: string | null;
  horizon: string;
  model_version: string;
  valuation_unresolved: boolean;
  proxy_coverage_pct?: number | null;
  unmodeled_exposure_pct?: number | null;
  unknown_value_count: number;
  stale_or_missing_count: number;
  presentation_only_fx_translated: boolean;
  fx_verified?: boolean;
  fx_source?: string | null;
  fx_snapshot_id?: string | null;
  data_complete?: boolean;
  excluded_balance_count?: number;
  disclaimer: string;
}

export interface AnalysisChartSpec {
  spec_version: string;
  chart_version?: number;
  chart_id: string;
  run_id: string;
  compared_run_ids: string[];
  chart_type:
    | "pnl_waterfall"
    | "risk_vs_capital_scatter"
    | "scenario_comparison"
    | "sensitivity_heatmap"
    | "loss_distribution"
    | "risk_turnover_frontier"
    | "allocation_liquidity"
    | "nav_drawdown";
  title: string;
  subtitle: string;
  language: string;
  reporting_currency: string;
  units: string;
  value_domain: [number, number];
  aggregation: string;
  precision: number;
  ordering: string;
  color_semantics: string;
  selected_id?: string | null;
  series: ChartSeries[];
  waterfall_bars: WaterfallBarPoint[];
  scatter_points: ScatterPoint[];
  heatmap?: SensitivityHeatmapGrid | null;
  comparison_bridge?: ComparisonBridgeChartMeta | null;
  table_columns: string[];
  table_rows: string[][];
  data_requirement?: string | null;
  warnings: string[];
  provenance: ChartProvenance;
  deep_link_path: string;
}

export interface AnalysisCostQuote {
  action: string;
  estimated_input_tokens: number;
  max_output_tokens: number;
  estimated_cost_usd: number;
  max_cost_usd: number;
  daily_spent_usd: number;
  daily_cap_usd: number;
  daily_remaining_usd: number;
  daily_runs_used: number;
  daily_run_cap: number;
  search_enabled: boolean;
  can_proceed: boolean;
  block_reason?: string | null;
}

export interface DeterministicDiagnostic {
  code: string;
  severity: string;
  title: string;
  detail: string;
  factors: string[];
}

export interface AnalysisReviewRecord {
  review_id: string;
  run_id: string;
  created_at: string;
  provider: string;
  as_of_date: string;
  search_used: boolean;
  deterministic_diagnostics: DeterministicDiagnostic[];
  observed_facts: string[];
  calculated_values: string[];
  model_judgments: string[];
  issues: Array<{ code: string; severity: string; title: string; detail: string }>;
  assumptions_to_retain: string[];
  has_defensible_alternative: boolean;
  no_alternative_reason?: string | null;
  suggested_patch?: {
    label: string;
    summary: string;
    factor_overrides: Record<string, number>;
    preserved_locks: string[];
    rejected_suggestions: string[];
  } | null;
  actual_cost_usd: number;
  deduplicated: boolean;
}

export interface ClarificationPrompt {
  question: string;
  options: Array<{
    id: string;
    label: string;
    description: string;
    follow_up_prompt: string;
  }>;
}

export interface AnalysisRunRecord {
  run_id: string;
  analysis_id: string;
  parent_run_id?: string | null;
  branch_label: string;
  operation_kind: string;
  analysis_kind: string;
  scope_label: string;
  reporting_currency: string;
  nav_reporting?: number | null;
  effective_pricing_date?: string | null;
  effective_fx_date?: string | null;
  effective_factor_date?: string | null;
  horizon_label?: string;
  input_pin_hash?: string;
  fx_snapshot?: FxSnapshotMetadata | null;
  data_complete?: boolean;
  excluded_balance_count?: number;
  locked_factors: string[];
  assumption_diff: AssumptionDiffRow[];
  charts: AnalysisChartSpec[];
  reviews: AnalysisReviewRecord[];
  warnings: string[];
  created_at: string;
}

export interface AnalysisTurn {
  turn_id: string;
  at: string;
  prompt: string;
  language: string;
  action_kind: string;
  run_id: string;
  chart_id?: string | null;
  answer_markdown: string;
  facts: TraceableFact[];
  assumption_diff: AssumptionDiffRow[];
  clarification?: ClarificationPrompt | null;
  cost_usd: number;
}

export interface AnalysisThreadRecord {
  analysis_id: string;
  title: string;
  language: string;
  active_run_id: string;
  active_chart_id?: string | null;
  active_currency: string;
  run_ids: string[];
  turns: AnalysisTurn[];
  comparisons?: PersistedComparisonView[];
  version: number;
  updated_at: string;
}

export interface AskAnalysisResponse {
  analysis_id: string;
  run_id: string;
  parent_run_id?: string | null;
  chart_id?: string | null;
  comparison_id?: string | null;
  thread_version: number;
  operation_kind: string;
  answer_markdown: string;
  facts: TraceableFact[];
  assumption_diff: AssumptionDiffRow[];
  chart?: AnalysisChartSpec | null;
  charts?: AnalysisChartSpec[];
  selection_context?: SelectionContext | null;
  fx_snapshot?: FxSnapshotMetadata | null;
  scope_label?: string | null;
  reporting_currency?: string | null;
  input_pin_hash?: string | null;
  data_complete?: boolean;
  review?: AnalysisReviewRecord | null;
  comparison?: AnalysisComparisonResponse | null;
  preview_id?: string | null;
  preview_digest?: string | null;
  predicted_vs_actual?: MultiMarketPredictedVsActualRow[];
  verification_status?: string | null;
  verification_summary?: string | null;
  partial_failures?: string[];
  original_comparison_id?: string | null;
  clarification?: ClarificationPrompt | null;
  cost_quote?: AnalysisCostQuote | null;
  actual_cost_usd: number;
  deep_link_path: string;
  warnings: string[];
  disclaimer: string;
}

async function reqJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...(init?.headers ?? {}) },
    ...init
  });
  const text = await res.text();
  let parsed: unknown = null;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {
    throw new Error(`Invalid JSON from ${url} (HTTP ${res.status})`);
  }
  if (!res.ok) {
    const msg =
      parsed && typeof parsed === "object" && "detail" in parsed
        ? String((parsed as { detail: unknown }).detail)
        : `HTTP ${res.status}`;
    throw new Error(msg);
  }
  if (!parsed || typeof parsed !== "object") {
    throw new Error(`Unexpected response shape from ${url}`);
  }
  return parsed as T;
}

export async function listAnalyses(): Promise<{
  threads: AnalysisThreadRecord[];
  runs: AnalysisRunRecord[];
}> {
  const data = await reqJson<{ threads?: unknown; runs?: unknown }>("/api/analysis");
  return {
    threads: Array.isArray(data.threads) ? (data.threads as AnalysisThreadRecord[]) : [],
    runs: Array.isArray(data.runs) ? (data.runs as AnalysisRunRecord[]) : []
  };
}

export async function getAnalysisThread(
  analysisId: string,
  signal?: AbortSignal
): Promise<{
  thread: AnalysisThreadRecord;
  runs: AnalysisRunRecord[];
}> {
  const data = await reqJson<{ thread: AnalysisThreadRecord; runs?: unknown }>(
    `/api/analysis/threads/${encodeURIComponent(analysisId)}`,
    { signal }
  );
  return {
    thread: data.thread,
    runs: Array.isArray(data.runs) ? (data.runs as AnalysisRunRecord[]) : []
  };
}

export async function askAnalysisApi(
  payload: {
    prompt: string;
    analysis_id?: string | null;
    run_id?: string | null;
    comparison_id?: string | null;
    expected_thread_version?: number | null;
    expected_settings_version?: number | null;
    threshold_mutation?: ThresholdRuleMutation | null;
    sizing_request?: PositionSizingRequest | null;
    preview_id?: string | null;
    preview_digest?: string | null;
    client_tab_id?: string | null;
    is_preview?: boolean;
    confirm_multi_market_test?: boolean;
    selector?: UnifiedPortfolioSelector | null;
    portfolio_holdings?: Record<string, number> | null;
    portfolio_name?: string | null;
    portfolio_nav?: number | null;
    reporting_currency?: string | null;
    selected_id?: string | null;
    selected_cell?: [number, number] | null;
    selection_context?: SelectionContext | null;
    request_id?: string | null;
    scoped_unlock_factors?: string[];
    allow_paid_review?: boolean;
    allow_search?: boolean;
    max_approved_cost_usd?: number | null;
  },
  signal?: AbortSignal
): Promise<AskAnalysisResponse> {
  return reqJson<AskAnalysisResponse>("/api/analysis/ask", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}

export async function visualizeAnalysisApi(
  payload: {
    run_id?: string | null;
    analysis_id?: string | null;
    chart_type?: AnalysisChartSpec["chart_type"];
    reporting_currency?: string | null;
    top_n?: number | null;
    group_by?: "holding" | "factor" | "account";
    selected_id?: string | null;
    language?: "en" | "ja";
  },
  signal?: AbortSignal
): Promise<AnalysisChartSpec> {
  return reqJson<AnalysisChartSpec>("/api/analysis/visualize", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}

export async function reviewAnalysisApi(
  payload: {
    run_id: string;
    mode: "deterministic" | "estimate" | "gemini";
    focus_note?: string | null;
    locked_factors?: string[];
    allow_search?: boolean;
    max_approved_cost_usd?: number | null;
  },
  signal?: AbortSignal
): Promise<{
  mode: string;
  run_id: string;
  deterministic_diagnostics?: DeterministicDiagnostic[];
  cost_quote?: AnalysisCostQuote;
  review?: AnalysisReviewRecord;
}> {
  return reqJson("/api/analysis/review", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}

export async function createAnalysisRunApi(
  payload: {
    analysis_id?: string | null;
    selector?: UnifiedPortfolioSelector | null;
    portfolio_holdings?: Record<string, number> | null;
    portfolio_name?: string | null;
    portfolio_nav?: number | null;
    reporting_currency?: string | null;
    as_of_date?: string | null;
    scenario_key?: string | null;
    scenario_text?: string | null;
    factor_shocks?: Record<string, number> | null;
    locked_factors?: string[];
    branch_label?: string | null;
    language?: "en" | "ja";
    benchmark?: string | null;
  },
  signal?: AbortSignal
): Promise<AnalysisRunRecord> {
  return reqJson<AnalysisRunRecord>("/api/analysis/runs", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}

export async function compareAnalysesApi(
  payload: {
    run_ids?: string[];
    baseline_run_id?: string | null;
    target_run_id?: string | null;
    reference_run_id?: string | null;
    comparison_id?: string | null;
    analysis_id?: string | null;
    reporting_currency?: string | null;
    top_n?: number | null;
    ranking_mode?: "abs_delta" | "helped_most" | "hurt_most";
    group_by?: "holding" | "factor" | "account";
    factor_method?: "direct" | "shapley";
    expand_other?: boolean;
    swap?: boolean;
    selected_mark_id?: string | null;
    persist?: boolean;
    comparison_mode?: "pairwise" | "multi_case" | "matrix" | "matrix_2x2" | null;
    sort_metric?: "smallest_loss" | "largest_loss" | "signed_pnl" | null;
    asks_why_interaction?: boolean;
    threshold_rules?: ComparisonThresholdRule[] | null;
    threshold_mutation?: ThresholdRuleMutation | null;
    sizing_request?: PositionSizingRequest | null;
    expected_settings_version?: number | null;
    client_tab_id?: string | null;
    preview_id?: string | null;
    is_preview?: boolean;
    language?: "en" | "ja";
  },
  signal?: AbortSignal
): Promise<AnalysisComparisonResponse> {
  return reqJson<AnalysisComparisonResponse>("/api/analysis/compare", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}

export async function rerunAnalysisApi(
  payload: {
    run_id?: string | null;
    mode:
      | "replay"
      | "branch"
      | "branch_from_cell"
      | "complete_matrix_cell"
      | "test_size_across_markets"
      | "heatmap"
      | "review_and_rerun"
      | "refresh";
    portfolio_source_run_id?: string | null;
    comparison_id?: string | null;
    preview_id?: string | null;
    preview_digest?: string | null;
    expected_settings_version?: number | null;
    parent_run_ids?: string[];
    proposed_weights?: Record<string, number>;
    size_label?: string | null;
    reporting_currency?: string | null;
    factor_overrides?: Record<string, number>;
    factor_deltas?: Record<string, number>;
    locked_factors?: string[];
    scoped_unlock_factors?: string[];
    row_idx?: number | null;
    col_idx?: number | null;
    request_id?: string | null;
    apply_latest_review_patch?: boolean;
    branch_label?: string;
    x_factor?: string;
    x_range_pct?: [number, number, number];
    y_factor?: string;
    y_range_pct?: [number, number, number];
    focus_note?: string;
    allow_search?: boolean;
    max_approved_cost_usd?: number | null;
    language?: "en" | "ja";
  },
  signal?: AbortSignal
): Promise<{
  operation_kind: string;
  run?: AnalysisRunRecord | null;
  chart?: AnalysisChartSpec | null;
  comparison?: AnalysisComparisonResponse | null;
  review?: AnalysisReviewRecord | null;
  summary_markdown?: string | null;
  replay_verification?: ReplayVerificationResult | null;
  original_comparison_id?: string | null;
  preview_id?: string | null;
  preview_digest?: string | null;
  new_comparison?: AnalysisComparisonResponse | null;
  created_runs?: AnalysisRunRecord[];
  predicted_vs_actual?: MultiMarketPredictedVsActualRow[];
  verification_status?: string | null;
  verification_summary?: string | null;
  idempotent_hits?: number;
  partial_failures?: string[];
  actual_cost_usd?: number;
  idempotent_hit?: boolean;
  requires_scoped_unlock?: boolean;
  locked_axes_blocked?: string[];
}> {
  return reqJson("/api/analysis/rerun", {
    method: "POST",
    body: JSON.stringify(payload),
    signal
  });
}
