export type EntityViewMode = "household_only" | "business_only" | "combined";
export type EntityScope = "household" | "business" | "shared";
export type WealthAccountKind =
  | "bank_cash"
  | "brokerage_cash"
  | "brokerage_investment"
  | "equity"
  | "mutual_fund_per10k"
  | "foreign_mmf"
  | "digital_asset"
  | "pension"
  | "restricted_savings"
  | "property"
  | "mortgage"
  | "credit_card"
  | "manual_asset"
  | "manual_liability"
  | "future_commitment";

export type WealthLiquidityTier =
  | "immediate_cash"
  | "near_cash"
  | "marketable"
  | "restricted"
  | "illiquid";

export type QuoteBasis = "per_unit" | "per10000_units" | "value_only" | "face_value";
export type GoalKind =
  | "home_purchase"
  | "emergency_reserve"
  | "education"
  | "retirement"
  | "relocation"
  | "custom";

export type CashflowKind =
  | "take_home_income"
  | "gross_business_revenue"
  | "business_expense"
  | "business_tax"
  | "owner_distribution"
  | "expense"
  | "card_purchase"
  | "card_settlement"
  | "internal_transfer"
  | "loan_interest"
  | "loan_principal"
  | "investment_buy"
  | "investment_sell"
  | "reimbursement"
  | "exceptional_cost"
  | "tax_payment"
  | "fee"
  | "fx_transfer";

export type ImportSourceKind =
  | "paste"
  | "csv"
  | "tsv"
  | "structured_json"
  | "manual"
  | "assistant_handoff";

export type ImportDataShape =
  | "dated_account_balances"
  | "latest_named_holdings"
  | "monthly_category_summary"
  | "dated_transactions"
  | "overseas_brokerage_statement"
  | "business_summary";

export interface WealthRunManifest {
  run_ref: string;
  household_id: string;
  as_of_date: string;
  reporting_currency: string;
  entity_view: EntityViewMode;
  engine_version: string;
  schema_version: number;
  fx_as_of_date?: string | null;
  fx_rates_per_usd: Record<string, number>;
  plan_id?: string | null;
  plan_version?: number | null;
  generated_at: string;
}

export interface PlanningAssumptions {
  annual_inflation_rate: number;
  expected_equity_return: number;
  expected_equity_vol: number;
  expected_bond_return: number;
  expected_bond_vol: number;
  expected_cash_return: number;
  annual_fx_vol: number;
  equity_fx_correlation: number;
  annual_fee_rate: number;
  annual_tax_drag: number;
  default_horizon_months: number;
  fx_conversion_spread_bps: number;
  notes?: string | null;
}

export interface HouseholdConfigRecord {
  household_id: string;
  owner_id: string;
  name: string;
  base_reporting_currency: string;
  linked_portfolio_ids: string[];
  linked_group_ids: string[];
  manual_fx_per_usd: Record<string, number>;
  default_assumptions: PlanningAssumptions;
  schema_version: number;
  revision: number;
  archived: boolean;
  updated_at: string;
}

export interface WealthAccountRecord {
  account_id: string;
  name: string;
  institution_label?: string | null;
  account_kind: WealthAccountKind;
  entity_scope: EntityScope;
  member_label?: string | null;
  currency: string;
  is_liability: boolean;
  is_future_commitment: boolean;
  units?: number | null;
  quote_basis: QuoteBasis;
  unit_price?: number | null;
  reported_value?: number | null;
  ticker?: string | null;
  valuation_source: string;
  valuation_as_of?: string | null;
  liquidity_tier: WealthLiquidityTier;
  risk_modeled: boolean;
  tax_wrapper?: string | null;
  tags: string[];
  notes?: string | null;
  revision: number;
  archived: boolean;
  updated_at: string;
}

export interface BalanceSheetInclusion {
  item_id: string;
  /** Unique per line; several lines can belong to one saved account. */
  canonical_key?: string;
  account_id?: string | null;
  name: string;
  account_kind: WealthAccountKind;
  entity_scope: EntityScope;
  member_label?: string | null;
  currency: string;
  is_liability: boolean;
  liquidity_tier: WealthLiquidityTier;
  quote_basis: QuoteBasis;
  units?: number | null;
  unit_price?: number | null;
  native_value?: number | null;
  reporting_value?: number | null;
  value_only: boolean;
  risk_modeled: boolean;
  source_system: string;
  valuation_as_of?: string | null;
  is_stale: boolean;
  restrictions: string[];
}

export interface BalanceSheetExclusion {
  item_id: string;
  name: string;
  currency: string;
  native_value?: number | null;
  reason_code: string;
  explanation: string;
}

export interface ControlCheckVariance {
  label: string;
  currency: string;
  control_total: number;
  itemized_total: number;
  variance: number;
  status: string;
}

export interface CurrencyLiquiditySummary {
  currency: string;
  immediate_cash_native: number;
  near_cash_native: number;
  marketable_native: number;
  restricted_native: number;
  illiquid_native: number;
  liabilities_native: number;
  protected_reserves_native: number;
  card_settlement_set_aside_native: number;
  goal_earmarks_native: number;
  free_cash_native: number;
  free_cash_reporting: number;
  fx_to_reporting?: number | null;
}

export interface HouseholdBalanceSheet {
  manifest: WealthRunManifest;
  scope_label: string;
  reporting_currency: string;
  data_complete: boolean;
  subtotal_label: string;
  gross_assets: number;
  liabilities: number;
  net_worth: number;
  liquid_assets: number;
  cash_on_hand: number;
  protected_reserves: number;
  card_obligations_set_aside: number;
  available_cash_after_commitments_base_ccy_only: number;
  available_cash_after_commitments_all_ccy_spot: number;
  investable_assets: number;
  restricted_wealth: number;
  illiquid_assets: number;
  future_commitments_total: number;
  monthly_debt_service: number;
  unknown_value_count: number;
  stale_item_count: number;
  liquidity_by_currency: CurrencyLiquiditySummary[];
  inclusions: BalanceSheetInclusion[];
  exclusions: BalanceSheetExclusion[];
  control_checks: ControlCheckVariance[];
  warnings: string[];
  disclaimer: string;
}

export interface NetWorthHistoryPoint {
  as_of_date: string;
  gross_assets: number;
  liabilities: number;
  net_worth: number;
  liquid_assets: number;
  unknown_value_count: number;
}

export interface NetWorthChangeWaterfall {
  start_date: string;
  end_date: string;
  reporting_currency: string;
  opening_net_worth: number;
  closing_net_worth: number;
  total_change: number;
  external_flows: number;
  market_moves: number;
  fx_effect: number;
  debt_principal_change: number;
  coverage_change: number;
  unexplained_residual: number;
  attribution_complete: boolean;
  insufficient_attribution_reasons: string[];
}

export interface WealthHistoryResponse {
  manifest: WealthRunManifest;
  points: NetWorthHistoryPoint[];
  latest_waterfall?: NetWorthChangeWaterfall | null;
  warnings: string[];
  disclaimer: string;
}

export interface CashflowMonthlySummary {
  month: string;
  currency: string;
  income: number;
  actual_spending: number;
  normalized_spending: number;
  essential_spending: number;
  discretionary_spending: number;
  loan_interest_expense: number;
  loan_principal_paid: number;
  closing_card_debt_delta: number;
  internal_transfers_eliminated: number;
  business_gross_revenue: number;
  business_net_profit: number;
  owner_distributions: number;
  economic_saving: number;
  liquid_cash_movement: number;
  saving_rate?: number | null;
  summary_rows_ignored_due_to_itemized: number;
  warnings: string[];
}

export interface CashflowEntryRecord {
  entry_id: string;
  date: string;
  amount: number;
  currency: string;
  kind: CashflowKind;
  category: string;
  description?: string | null;
  entity_scope: EntityScope;
  essential: boolean;
  is_summary_row: boolean;
  review_status: "confirmed" | "needs_review" | "excluded";
  revision: number;
  archived: boolean;
}

export interface CashflowAnalysisResult {
  manifest: WealthRunManifest;
  entity_view: EntityViewMode;
  reporting_currency: string;
  months: CashflowMonthlySummary[];
  average_monthly_income: number;
  average_actual_spending: number;
  average_normalized_spending: number;
  average_essential_spending: number;
  average_saving: number;
  overall_saving_rate?: number | null;
  review_queue_count: number;
  review_queue_entry_ids: string[];
  warnings: string[];
  disclaimer: string;
}

export interface ForwardCashCalendarEntry {
  date: string;
  label: string;
  currency: string;
  inflow: number;
  outflow: number;
  ending_cash_native: number;
  ending_cash_reporting: number;
  buffer_breached: boolean;
}

export interface LiquidityRunwayResult {
  manifest: WealthRunManifest;
  reporting_currency: string;
  horizon_months: number;
  available_cash_reporting: number;
  protected_reserves_reporting: number;
  monthly_essential_burn?: number | null;
  income_stop_runway_months?: number | null;
  income_stop_status: string;
  income_stop_explanation: string;
  projected_path_first_deficit_date?: string | null;
  projected_path_first_deficit_amount?: number | null;
  projected_path_first_deficit_currency?: string | null;
  projected_path_status: string;
  projected_path_explanation: string;
  forward_calendar: ForwardCashCalendarEntry[];
  warnings: string[];
  disclaimer: string;
}

export interface FinancialGoalRecord {
  goal_id: string;
  name: string;
  goal_kind: GoalKind;
  target_amount: number;
  currency: string;
  deadline_date?: string | null;
  priority: number;
  inflation_indexed: boolean;
  eligible_account_ids: string[];
  reserved_account_ids: string[];
  contribution_rule: {
    monthly_amount: number;
    source_currency: string;
    allow_fx_conversion: boolean;
    expected_annual_return?: number | null;
  };
  notes?: string | null;
  revision: number;
  archived: boolean;
}

export interface GoalFundingAssessment {
  goal_id: string;
  name: string;
  goal_kind: GoalKind;
  priority: number;
  currency: string;
  deadline_date?: string | null;
  months_to_deadline: number;
  target_amount_native: number;
  allocated_today_native: number;
  allocated_today_reporting: number;
  native_coverage_pct: number;
  projected_at_deadline_native: number;
  uncovered_gap_today_native: number;
  uncovered_gap_today_reporting?: number | null;
  uncovered_gap_at_deadline_native: number;
  required_monthly_contribution_native?: number | null;
  fx_mismatch: boolean;
  fx_mismatch_detail?: string | null;
  funding_constraints: string[];
  status: string;
}

export interface GoalPortfolioSummary {
  manifest: WealthRunManifest;
  reporting_currency: string;
  data_complete: boolean;
  assessments: GoalFundingAssessment[];
  total_allocated_reporting: number;
  total_uncovered_today_reporting: number;
  remaining_unallocated_by_currency: Record<string, number>;
  conflicts: string[];
  warnings: string[];
  disclaimer: string;
}

export interface ReservePolicyRecord {
  reserve_id: string;
  name: string;
  currency: string;
  target_amount: number;
  revision: number;
}

export interface CashflowBundle {
  entries: CashflowEntryRecord[];
  reserves: ReservePolicyRecord[];
}

export interface TimelineEvent {
  event_id: string;
  date: string;
  kind: string;
  label: string;
  amount: number;
  currency: string;
}

export interface WealthPlanRecord {
  plan_id: string;
  name: string;
  version: number;
  is_active: boolean;
  reporting_currency: string;
  assumptions: PlanningAssumptions;
  events: TimelineEvent[];
  goal_priority_overrides: Record<string, number>;
  goal_contribution_overrides: Record<string, number>;
  monthly_income_by_currency: Record<string, number>;
  monthly_essential_expense_by_currency: Record<string, number>;
  monthly_discretionary_expense_by_currency: Record<string, number>;
  monthly_business_distribution_by_currency: Record<string, number>;
  notes?: string | null;
  revision: number;
  updated_at: string;
}

export interface PlanComparisonResult {
  baseline_plan_id: string;
  baseline_name: string;
  comparison_plan_id: string;
  comparison_name: string;
  reporting_currency: string;
  terminal_net_worth_baseline: number;
  terminal_net_worth_comparison: number;
  terminal_net_worth_delta: number;
  first_deficit_baseline?: string | null;
  first_deficit_comparison?: string | null;
  assumption_diffs: string[];
}

export interface DeterministicProjectionResult {
  manifest: WealthRunManifest;
  reporting_currency: string;
  horizon_months: number;
  step_ordering: string[];
  assumptions: PlanningAssumptions;
  first_deficit_date?: string | null;
  first_deficit_amount?: number | null;
  terminal_net_worth_nominal: number;
  terminal_net_worth_real: number;
  terminal_zero_return_net_worth: number;
  warnings: string[];
  disclaimer: string;
}

export interface MonteCarloPercentileBand {
  month_index: number;
  date: string;
  net_worth_p10_nominal: number;
  net_worth_p50_nominal: number;
  net_worth_p90_nominal: number;
  net_worth_p10_real: number;
  net_worth_p50_real: number;
  net_worth_p90_real: number;
  spendable_p10_nominal: number;
  spendable_p50_nominal: number;
  spendable_p90_nominal: number;
}

export interface MonteCarloSimulationResult {
  manifest: WealthRunManifest;
  sampler_version: string;
  horizon_scope_notice: string;
  calibration_and_limitations: string[];
  seed: number;
  num_paths: number;
  batch_size: number;
  horizon_months: number;
  reporting_currency: string;
  percentile_bands: MonteCarloPercentileBand[];
  /** Empty when no goal could be tested; the joint probability means nothing then. */
  goal_outcomes: Array<{ goal_id: string }>;
  warnings: string[];
  joint_goal_success_probability: number;
  joint_success_standard_error: number;
  liquidity_breach_probability: number;
  median_first_breach_month?: number | null;
  terminal_net_worth_p10_nominal: number;
  terminal_net_worth_p50_nominal: number;
  terminal_net_worth_p90_nominal: number;
  runtime_ms: number;
  peak_batch_memory_bytes: number;
  disclaimer: string;
}

export interface StressPositionImpact {
  item_id: string;
  name: string;
  currency: string;
  baseline_reporting: number;
  stressed_reporting: number;
  price_effect_reporting: number;
  fx_effect_reporting: number;
  compounded_interaction_reporting: number;
  total_change_reporting: number;
  risk_covered: boolean;
  note: string;
}

export interface HouseholdStressResult {
  manifest: WealthRunManifest;
  scenario_name: string;
  reporting_currency: string;
  baseline_net_worth: number;
  stressed_net_worth: number;
  net_worth_change: number;
  baseline_available_cash: number;
  stressed_available_cash: number;
  reconciliation: {
    position_price_effect: number;
    fx_effect: number;
    compounded_interaction_effect: number;
    property_effect: number;
    liability_and_rate_effect: number;
    cumulative_income_and_payment_effect: number;
    total_net_worth_impact: number;
    unmodeled_exposure_reporting: number;
    unmodeled_item_ids: string[];
  };
  position_impacts: StressPositionImpact[];
  first_liquidity_breach_date?: string | null;
  first_liquidity_breach_amount?: number | null;
  first_liquidity_breach_currency?: string | null;
  affected_goals: GoalFundingAssessment[];
  what_breaks_first: string;
  warnings: string[];
  disclaimer: string;
}

export interface AllocationCandidateEvaluation {
  candidate_id: string;
  label: string;
  evaluation_kind: string;
  expected_return_annual: number;
  expected_vol_annual: number;
  worst_stress_loss_reporting: number;
  goal_shortfall_reporting: number;
  turnover_pct: number;
  estimated_cost_reporting: number;
  feasible: boolean;
  binding_constraints: string[];
}

export interface GoalAllocationProposalResult {
  manifest: WealthRunManifest;
  reporting_currency: string;
  objective_stated: string;
  ranking_methodology: string;
  certified: boolean;
  acceptance_blocked: boolean;
  blocking_reasons: string[];
  investable_surplus_reporting: number;
  baseline_candidate: AllocationCandidateEvaluation;
  proposed_candidates: AllocationCandidateEvaluation[];
  binding_constraints: string[];
  upstream_optimizer_used: boolean;
  upstream_optimizer_status: string;
  upstream_feasibility_status?: string | null;
  upstream_trade_ready?: boolean | null;
  upstream_min_required_turnover?: number | null;
  upstream_run_manifest?: {
    effective_pricing_date?: string | null;
    effective_fx_date?: string | null;
    effective_factor_date?: string | null;
    holdings_basis?: string;
    input_pin_hash?: string;
  } | null;
  warnings: string[];
  disclaimer: string;
}

export interface WealthInsightItem {
  insight_id: string;
  severity: "action_required" | "warning" | "info";
  category: string;
  title: string;
  numerical_reason: string;
  drilldown_view: string;
  target_ids: string[];
}

export interface WealthInsightsResponse {
  manifest: WealthRunManifest;
  insights: WealthInsightItem[];
  headline_issue?: WealthInsightItem | null;
  disclaimer: string;
}

export interface WealthOverviewResponse {
  manifest: WealthRunManifest;
  balance_sheet: HouseholdBalanceSheet;
  latest_waterfall?: NetWorthChangeWaterfall | null;
  runway: LiquidityRunwayResult;
  goals_summary: GoalPortfolioSummary;
  insights: WealthInsightsResponse;
  active_plan_id?: string | null;
  active_plan_name?: string | null;
  linked_portfolio_count: number;
  account_count: number;
  needs_onboarding: boolean;
  disclaimer: string;
}

export interface ImportAccountDelta {
  account_key: string;
  account_name: string;
  currency: string;
  before_value: number;
  after_value: number;
  delta_value: number;
  action: string;
}

export interface ImportPreviewRecord {
  preview_id: string;
  source_kind: ImportSourceKind;
  data_shape: ImportDataShape;
  source_label: string;
  normalized_input_digest: string;
  expected_household_revision: number;
  expires_at: string;
  status: string;
  diff: {
    additions: number;
    updates: number;
    unchanged: number;
    proposed_removals: number;
    skipped_rows: number;
    duplicate_rows_detected: number;
    account_deltas: ImportAccountDelta[];
    conflicts: Array<{ key: string; reason: string }>;
    issues: Array<{ row_number: number; severity: string; code: string; message: string }>;
    warnings: string[];
  };
  proposed_cashflows: CashflowEntryRecord[];
}

export interface ImportApplyResponse {
  applied: boolean;
  idempotent_replay: boolean;
  preview_id: string;
  audit_id: string;
  writes_performed: number;
  removals_performed: number;
  new_household_revision: number;
  summary: string;
}

export interface WealthRunRecord {
  run_id: string;
  kind: string;
  label: string;
  manifest: WealthRunManifest;
  seed?: number | null;
  created_at: string;
}
