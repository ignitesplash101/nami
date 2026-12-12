export type AccessMode = "visitor" | "admin";
export type SupportedLanguage = "en" | "ja";

export interface Permissions {
  custom_portfolio: boolean;
  free_text_scenario: boolean;
  narrative_decomposition: boolean;
}

export interface AccessResponse {
  access_mode: AccessMode;
  admin_available: boolean;
  permissions: Permissions;
  // Latest NYSE regular-close date (YYYY-MM-DD); seeds the as-of picker default.
  latest_market_date: string;
  // Frozen sample cap-weight snapshot date (Phase 26) — backs the PIT-drift
  // disclosure on backdated runs. Optional so older test fixtures stay valid.
  sample_weights_as_of?: string;
}

export interface SamplePortfolio {
  key: string;
  name: string;
  description: string;
  holdings: Record<string, number>;
  benchmark?: string | null;
}

// ticker -> {sector, country} classification tags for exposure breakdowns.
export type TickerMetadata = Record<string, { sector: string; country: string }>;

export type FactorReturnUnit = "simple_return" | "yield_change" | "log_return";

export interface FactorMetadata {
  key: string;
  ticker: string;
  group: "market" | "sector" | "style" | "macro" | string;
  short_label: string;
  display_name: string;
  description: string;
  unit?: FactorReturnUnit;
}

export type FactorMetadataMap = Record<string, FactorMetadata>;

export interface SampleScenario {
  key: string;
  name: string;
  text: string;
}

export interface AnalogSelection {
  event_id: string;
  why_relevant: string;
}

export interface FactorShock {
  factor: string;
  shock: number;
  reasoning: string;
}

export interface PeripheryShock {
  ticker: string;
  shock: number;
  reasoning: string;
}

export interface Citation {
  url: string;
  title: string | null;
  snippet: string | null;
}

export interface PortfolioPnL {
  total_pnl: number;
  by_factor_naive: Record<string, number>;
  by_factor_conditional_shapley: Record<string, number> | null;
  by_factor_conditional_shapley_explicit: Record<string, number> | null;
  by_factor_conditional_shapley_grouped: Record<string, number> | null;
  by_ticker_factor: Record<string, number>;
  by_ticker_periphery: Record<string, number>;
  by_ticker_total: Record<string, number>;
}

export interface NarrativeContribution {
  narrative_index: number;
  narrative_text: string;
  shapley_value: number;
  relative_contribution: number;
}

export interface NarrativeShapleyResult {
  sub_narratives: string[];
  contributions: NarrativeContribution[];
  subset_pnls: Record<string, number>;
  total_pnl: number;
  n_subsets_evaluated: number;
  headline_gap?: number | null;
}

export interface ShockAdjustment {
  kind: "manual" | "prompt";
  prompt_text: string | null;
  timestamp: string;
  changed_factors: Record<string, [number, number]>;
}

export type NarrativeMode = "grounded" | "analog_only";

export interface RiskDiagnostic {
  kind:
    | "correlation_conflict"
    | "envelope_direction_conflict"
    | "conditional_cross_credit"
    | "low_regression_r2"
    | "position_loss_exceeds_100pct"
    | "periphery_magnitude"
    | "periphery_dominance"
    | "band_coverage"
    | "scenario_vs_replay"
    | "low_regression_dof"
    | "covariance_tension"
    | "index_consistency"
    | "periphery_vol_outlier"
    | "outside_analog_range";
  severity: "info" | "warning";
  message: string;
  factors: string[];
  evidence: Record<string, number | string>;
}

export interface TickerRegressionQuality {
  r2: number;
  r2_adj?: number | null;
  p_eff?: number | null;
  n_obs: number;
  idio_vol_weekly: number;
}

export interface RegressionQuality {
  estimator: string;
  lookback_weeks: number;
  alpha: number;
  min_obs: number;
  by_ticker: Record<string, TickerRegressionQuality>;
}

export interface AnalogEventReturns {
  event_id: string;
  window_calendar_days: number;
  factor_returns: Record<string, number | null>;
}

// Factor-only replay of one selected analog's realized factor moves through the
// run's betas — no periphery, no idiosyncratic term.
export interface AnalogReplayEntry {
  event_id: string;
  replay_pnl: number;
  n_factors_covered: number;
  n_factors_total: number;
}

export interface AnalogReplay {
  per_event: AnalogReplayEntry[];
  min_pnl: number;
  median_pnl: number;
  max_pnl: number;
}

// ±1σ idiosyncratic dispersion around the factor-driven point estimate —
// a dispersion floor (independence assumptions), never a confidence interval.
export interface SeverityLadder {
  worst_pnl: number;
  base_pnl: number;
  best_pnl: number;
  n_banded: number;
  n_held: number;
  mild_scale?: number | null;
  severe_scale?: number | null;
}

export interface PnLUncertainty {
  band_1sigma: number;
  portfolio_idio_vol_weekly: number;
  horizon_weeks: number;
  idio_vol_method?: string | null;
}

export interface ScenarioResult {
  scenario_text: string;
  market_date: string;  // effective NYSE trading-day as-of date (YYYY-MM-DD)
  portfolio_key: string;
  portfolio_name: string;
  portfolio_holdings: Record<string, number>;
  analogs_selected: AnalogSelection[];
  factor_shocks: FactorShock[];
  periphery_shocks: PeripheryShock[];
  narrative: string;
  citations: Citation[];
  factor_envelope: Record<string, Record<string, number>>;
  portfolio_pnl: PortfolioPnL;
  narrative_shapley: NarrativeShapleyResult | null;
  adjustment_history: ShockAdjustment[];
  risk_diagnostics?: RiskDiagnostic[];
  // Beta-regression fit quality + per-analog factor returns (Phase 18).
  // Null/absent on pre-Phase-18 payloads.
  regression_quality?: RegressionQuality | null;
  analog_event_returns?: AnalogEventReturns[] | null;
  // Per-analog replay range (Phase 20). Null/absent on older cached/saved
  // payloads — render as "not computed", never as zero.
  analog_replay?: AnalogReplay | null;
  // ±1σ idio dispersion band (Phase 21). Null/absent on older payloads.
  pnl_uncertainty?: PnLUncertainty | null;
  // Envelope-constrained worst/base/best (Phase 26). Null/absent on older payloads.
  severity_ladder?: SeverityLadder | null;
  // Conditional covariance completion & plausibility audit (Phase 58). Null on older payloads.
  shock_completion?: ShockCompletionResponse | null;
  // Backdating metadata (added Phase 11). Defaults match live runs so older
  // cached payloads deserialize cleanly.
  requested_as_of_date: string | null;
  narrative_mode: NarrativeMode;
  selected_event_ids: string[];
  // Mark-to-market metadata (null on return-only runs). Dollars are DERIVED in
  // the UI as `return_field × portfolio_nav` (the engine is linear), so no dollar
  // P&L is sent — only NAV + the marks/FX used.
  portfolio_nav?: number | null;
  reporting_currency?: string | null;
  position_quantities?: Record<string, number> | null;
  position_values?: Record<string, number> | null; // USD market value per ticker
  mark_prices?: Record<string, number> | null; // raw close, native quote unit
  price_date_by_ticker?: Record<string, string> | null;
  fx_rates?: Record<string, number> | null; // major currency -> USD per unit
  fx_date_by_currency?: Record<string, string> | null;
  // Benchmark / active-return overlay (never cached; null when no benchmark).
  // active_return = portfolio_pnl.total_pnl − benchmark_pnl.total_pnl.
  benchmark_ticker?: string | null;
  benchmark_pnl?: PortfolioPnL | null;
  active_return?: number | null;
  language?: SupportedLanguage;
}

export interface ScenarioReproducibility {
  model_id: string;
  prompt_version: string;
  factor_universe_version: string;
  events_version: string;
  requested_as_of_date: string;
  effective_as_of_date: string;
  narrative_mode: NarrativeMode;
  beta_lookback_weeks: number;
  ridge_alpha: number;
  regression_spec?: string | null;
  selected_event_ids: string[];
  portfolio_holdings: Record<string, number>;
  portfolio_key: string;
  market_data_source: "yfinance";
  nami_engine_version: string;
  portfolio_nav?: number | null;
  reporting_currency?: string | null;
  position_quantities?: Record<string, number> | null;
  position_values?: Record<string, number> | null;
  mark_prices?: Record<string, number> | null;
  price_date_by_ticker?: Record<string, string> | null;
  fx_rates?: Record<string, number> | null;
  fx_date_by_currency?: Record<string, string> | null;
}

export interface AnalogEvent {
  event_id: string;
  name: string;
  start_date: string;
  end_date: string;
  tags: string[];
  description: string;
}

export interface ScenarioRunResponse {
  result: ScenarioResult;
  analog_events: Record<string, AnalogEvent>;
  cache_key: string | null;
  reproducibility: ScenarioReproducibility | null;
}

export interface SavedScenarioListItem {
  id: string;
  name: string;
  tags: string[];
  created_at: string;
  owner_label: string | null;
  portfolio_name: string;
  portfolio_key: string;
  requested_as_of_date: string;
  effective_as_of_date: string;
  narrative_mode: NarrativeMode;
  total_pnl: number;
  portfolio_nav?: number | null;
}

export interface SavedScenarioRecord {
  id: string;
  name: string;
  tags: string[];
  notes: string;
  created_at: string;
  created_by: string;
  owner_label: string | null;
  scenario_text: string;
  portfolio_snapshot_ref: string | null;
  portfolio_holdings: Record<string, number>;
  portfolio_key: string;
  portfolio_name: string;
  analog_events_snapshot: Record<string, AnalogEvent>;
  result: ScenarioResult;
  reproducibility: ScenarioReproducibility;
}

export type PortfolioHoldingsMode = "weights" | "shares";

export interface SavedPortfolioRecord {
  id: string;
  name: string;
  description: string;
  created_at: string;
  updated_at?: string | null;
  created_by: string;
  owner_label: string | null;
  holdings_mode?: PortfolioHoldingsMode;
  holdings?: Record<string, number>;
  position_quantities?: Record<string, number> | null;
  benchmark?: string | null;
  default_nav?: number | null;
  reporting_currency?: string | null;
  tags?: string[];
  is_default?: boolean;
}

export interface SavePortfolioPayload {
  name: string;
  description?: string;
  owner_label?: string | null;
  holdings_mode?: PortfolioHoldingsMode;
  holdings?: Record<string, number>;
  position_quantities?: Record<string, number> | null;
  benchmark?: string | null;
  default_nav?: number | null;
  reporting_currency?: string | null;
  tags?: string[];
  is_default?: boolean;
}

export interface UpdatePortfolioPayload {
  name?: string;
  description?: string;
  owner_label?: string | null;
  holdings_mode?: PortfolioHoldingsMode;
  holdings?: Record<string, number>;
  position_quantities?: Record<string, number> | null;
  benchmark?: string | null;
  default_nav?: number | null;
  reporting_currency?: string | null;
  tags?: string[];
  is_default?: boolean;
}

export interface PortfolioSnapshotRecord {
  id: string;
  portfolio_id: string;
  as_of_date: string;
  holdings: Record<string, number>;
  notes: string;
  created_at: string;
  created_by: string;
  owner_label: string | null;
}

export interface ScenarioAdjustRequest {
  cache_key: string;
  overrides?: Record<string, number>;
  adjustment_text?: string;
  // Resent benchmark so the adjusted result keeps its active-return overlay
  // (benchmarks are overlay-only and not recoverable from the cached canonical).
  benchmark?: string | null;
}

export type SsePipelineStage =
  | "cache_check"
  | "cache_hit"
  | "market"
  | "analogs"
  | "envelope"
  | "narrative"
  | "betas"
  | "attribution"
  | "done"
  | "error";

export interface SseProgressEvent {
  stage: SsePipelineStage;
  status?: "start" | "done";
  result?: ScenarioRunResponse;
  message?: string;
  // Machine-readable code on `stage: "error"` events (mirrors X-Error-Code).
  // Absent/null maps to client kind "unknown".
  code?: string | null;
}

export interface PortfolioValidationResponse {
  ok: boolean;
  errors: string[];
  normalized_holdings: Record<string, number>;
  total_weight: number;
  gross_exposure?: number | null;
  net_exposure?: number | null;
}

// --- Free pre-scenario book profile — mirrors BookProfileResponse ---

export interface BookProfileName {
  ticker: string;
  weight: number;
  r2: number | null;
  r2_adj: number | null;
  n_obs: number | null;
  idio_vol_weekly: number | null;
}

export interface BookProfile {
  portfolio_name: string;
  as_of: string;
  factor_exposures: Record<string, number>;
  per_name: BookProfileName[];
  idio_band_weekly: number;
  n_factors: number;
}

// --- Free all-events replay — mirrors EventsReplayResponse ---

export interface EventReplayRow {
  event_id: string;
  name: string;
  start_date: string;
  end_date: string;
  window_calendar_days: number;
  tags: string[];
  replay_pnl: number;
  n_factors_covered: number;
}

export interface EventsReplay {
  portfolio_name: string;
  as_of: string;
  n_factors: number;
  per_event: EventReplayRow[];
}

// --- Operations console (admin) — mirrors backend/crates/nami-core/src/schemas.rs ---

export interface CuratedFactorStatus {
  status: "active" | "stale" | "unavailable";
  as_of_date: string | null;
  generated_at: string | null;
  schema_version: string | null;
  factor_count: number;
  event_count: number;
  fred_series_count: number;
  qa_passed: boolean | null;
  blocking_failures: string[];
  advisory_warnings: string[];
  shrinkage_delta: number | null;
  cov_condition_number: number | null;
  storage_bytes: number | null;
  fred_as_of_date: string | null;
  jgb_series_count?: number;
  jgb_as_of_date?: string | null;
}

export interface StatusResponse {
  service: string;
  nami_engine_version: string;
  prompt_version: string;
  model_id: string;
  environment: string;
  ready: boolean;
  disclaimer: string;
  rate_limits: Record<string, string>;
  daily_cost_cap_usd: number;
  daily_run_cap: number;
  runs_today: number;
  // Admin-only; null for visitors so spend is not exposed publicly.
  est_cost_today_usd: number | null;
  curated_factors?: CuratedFactorStatus | null;
}

export interface UsageSummary {
  day: string;
  runs: number;
  calls: number;
  tokens_in: number;
  tokens_out: number;
  spent_usd: number;
  reserved_usd: number;
  cost_cap_usd: number;
  run_cap: number;
}

export interface MetricsResponse {
  days: number;
  entries_scanned: number;
  truncated: boolean;
  synthetic_excluded: number;
  include_synthetic: boolean;
  log_retention_days: number;
  // The log read degrades on its own: a missing roles/logging.viewer dims this
  // panel while the Firestore-backed cost trend keeps rendering.
  logs_available: boolean;
  logs_error: string | null;
  daily: { day: string; requests: number; unique_visitors: number; runs: number; errors: number }[];
  top_paths: { path: string; requests: number }[];
  scenario_runs: { key: string; runs: number }[];
  portfolio_runs: { key: string; runs: number }[];
  status_counts: Record<string, number>;
  top_errors: { path: string; status: number; count: number }[];
  totals: Record<string, number | string[] | null>;
  cost_daily: {
    day: string;
    runs: number;
    calls: number;
    spent_usd: number;
    tokens_in: number;
    tokens_out: number;
  }[];
  cost_cap_usd: number;
  run_cap: number;
}

export interface AuditEntry {
  action: string;
  target_type: string;
  target_id: string | null;
  request_id: string | null;
  ip_hash: string | null;
  at: string;
}

export interface PurgeCounts {
  scenarios: number;
  portfolios: number;
  snapshots: number;
}

export type AttributionMethod =
  | "naive"
  | "conditional"
  | "conditional_explicit"
  | "conditional_grouped";

// --- Zero-LLM Coherent Shock Completion & Plausibility (Phase 49) ---

export type PlausibilityBand = "typical" | "stressed" | "extreme" | "tail";

export interface ImpliedFactorImpact {
  factor: string;
  implied_shock: number;
  exposure: number;
  pnl_impact: number;
}

export interface TensionedFactorShock {
  factor: string;
  proposed_shock: number;
  conditional_expected: number;
  conditional_std: number;
  conditional_z: number;
}

export interface ShockCompletionResponse {
  anchors: Record<string, number>;
  completed_shocks: Record<string, number>;
  implied_shocks: Record<string, number>;
  horizon_weeks: number;
  mahalanobis_distance: number;
  dof: number;
  chi2_tail_prob: number;
  student_t_tail_prob?: number | null;
  tail_model?: string | null;
  plausibility_band: PlausibilityBand;
  shrinkage_delta: number;
  anchored_pnl: number | null;
  completed_pnl: number | null;
  completion_delta: number | null;
  top_implied_impacts: ImpliedFactorImpact[];
  tensioned_shocks?: TensionedFactorShock[];
}

// --- Instant Multi-Scenario Stress Pack (Phase 49, zero LLM) ---

export interface StressPackDriver {
  factor: string;
  shock: number;
  pnl: number;
}

export interface StressPackHoldingImpact {
  ticker: string;
  weight: number;
  pnl: number;
}

export interface StressPackScenarioRow {
  key: string;
  name: string;
  text: string;
  source: "cached_macro_shocks" | "historical_median";
  total_pnl: number;
  benchmark_pnl: number | null;
  active_return: number | null;
  n_factors_shocked: number;
  analog_ids: string[];
  narrative_summary: string | null;
  top_drivers: StressPackDriver[];
  top_holdings: StressPackHoldingImpact[];
}

export interface StressPackSummary {
  worst_scenario_key: string | null;
  worst_scenario_name: string | null;
  worst_pnl: number | null;
  best_scenario_key: string | null;
  best_scenario_name: string | null;
  best_pnl: number | null;
  avg_pnl: number;
  most_fragile_factor: string | null;
  most_fragile_ticker: string | null;
  n_cached_macro: number;
  n_historical_median: number;
}

export interface StressPackResponse {
  portfolio_name: string;
  as_of: string;
  n_factors: number;
  benchmark_ticker: string | null;
  scenarios: StressPackScenarioRow[];
  summary: StressPackSummary;
}

// --- Read-Only Public Share Snapshots (Phase 49) ---

export interface CreateShareSnapshotResponse {
  share_id: string;
  expires_at: string;
}

export interface SharedSnapshotRecord {
  share_id: string;
  name: string;
  created_at: string;
  expires_at: string;
  disclaimer: string;
  result: ScenarioResult;
  analog_events_snapshot: Record<string, AnalogEvent>;
  reproducibility: ScenarioReproducibility;
}

export interface DisplayFxRatesResponse {
  base: string;
  rates: Record<string, number>;
  as_of: Record<string, string>;
  source: string;
}

export type DisplayCurrency = "USD" | "JPY" | "EUR" | "GBP" | "SGD" | "HKD";
export type DisplayUnits = "pct" | Lowercase<DisplayCurrency>;

// --- Multi-Horizon Macro Stress & Trajectory (Phase 59) ---

export type HorizonWeightMode = "buy_and_hold" | "rebalanced";

export interface HorizonSlotInput {
  label: string;
  horizon_weeks: number;
}

export interface HorizonCheckpointInput {
  label: string;
  horizon_weeks: number;
  macro_anchors: Record<string, number>;
  overrides: Record<string, number>;
  periphery_shocks: Record<string, number>;
  narrative_note?: string | null;
}

export interface RollingEnvelopeRow {
  factor: string;
  horizon_weeks: number;
  n_windows: number;
  n_valid_weeks: number;
  n_effective_blocks: number;
  banded: boolean;
  min: number;
  p05: number;
  p10: number;
  median: number;
  p90: number;
  p95: number;
  max: number;
}

export interface HorizonPlausibilitySummary {
  mahalanobis_distance: number;
  dof: number;
  chi2_tail_prob: number;
  student_t_tail_prob: number;
  plausibility_band: PlausibilityBand;
  tensioned_shocks: TensionedFactorShock[];
  variance_model: string;
}

export interface HorizonCheckpointResult {
  label: string;
  horizon_weeks: number;
  dt_weeks: number;
  macro_anchors: Record<string, number>;
  overrides: Record<string, number>;
  periphery_shocks: Record<string, number>;
  completed_shocks: Record<string, number>;
  implied_shocks: Record<string, number>;
  macro_only_completed_shocks: Record<string, number>;
  leg_shocks: Record<string, number>;
  cumulative_pnl: number;
  leg_pnl: number;
  linear_cumulative_pnl: number;
  limited_liability_floor_delta: number;
  macro_implied_cumulative_pnl: number;
  override_delta_cumulative_pnl: number;
  periphery_cumulative_pnl: number;
  macro_implied_leg_pnl: number;
  override_delta_leg_pnl: number;
  periphery_leg_pnl: number;
  benchmark_cumulative_pnl: number | null;
  active_return: number | null;
  drawdown_from_peak: number;
  idio_band_1sigma: number;
  idio_vol_method: string;
  by_factor_cumulative: Record<string, number>;
  by_factor_leg: Record<string, number>;
  by_group_cumulative: Record<string, number>;
  by_group_leg: Record<string, number>;
  by_ticker_cumulative_pnl: Record<string, number>;
  by_ticker_cumulative_return: Record<string, number>;
  by_ticker_notional: Record<string, number>;
  cumulative_plausibility: HorizonPlausibilitySummary;
  leg_plausibility: HorizonPlausibilitySummary;
  rolling_envelope_breaches: string[];
  narrative_note: string | null;
}

export interface HorizonHoldingTrajectory {
  ticker: string;
  initial_weight: number;
  cumulative_pnls: number[];
  cumulative_returns: number[];
  max_drawdown: number;
  trough_horizon: string;
  terminal_pnl: number;
  terminal_return: number;
}

export interface HorizonPathSummary {
  trough_pnl: number;
  trough_drawdown: number;
  trough_horizon: string;
  terminal_pnl: number;
  terminal_active_return: number | null;
  peak_driver_factor: string | null;
  peak_driver_pnl: number | null;
  any_limited_liability_floor: boolean;
  n_horizons: number;
}

export interface HorizonPathResponse {
  portfolio_name: string;
  portfolio_key: string;
  portfolio_holdings: Record<string, number>;
  as_of: string;
  weight_mode: HorizonWeightMode;
  is_dollar_neutral: boolean;
  benchmark_ticker: string | null;
  scenario_text: string;
  narrative: string;
  macro_assumptions: string[];
  citations: Citation[];
  checkpoints: HorizonCheckpointResult[];
  holdings_trajectory: HorizonHoldingTrajectory[];
  summary: HorizonPathSummary;
  rolling_envelopes: Record<string, RollingEnvelopeRow[]>;
  diagnostics: RiskDiagnostic[];
  shrinkage_delta: number;
  source_mode: "llm" | "sandbox" | "merged" | string;
  language: SupportedLanguage;
  cache_key: string | null;
  disclaimer: string;
}

// --- Phase 63: Admin-Only Factor-Risk & Stress-Aware Portfolio Optimizer ---

export type OptimizationGoal =
  | "min_volatility"
  | "risk_parity"
  | "stress_hardened"
  | "factor_target"
  | "max_sharpe"
  | "track_benchmark";

export type OptimizationBookMode = "long_only" | "funded_long_short" | "dollar_neutral";

export interface OptimizerBound {
  min?: number | null;
  max?: number | null;
  target?: number | null;
}

export interface OptimizerView {
  ticker: string;
  expected_return_annual: number;
  confidence?: number;
  vs_ticker?: string | null;
}

export interface PortfolioOptimizePayload {
  saved_portfolio_id?: string | null;
  portfolio_key?: string | null;
  portfolio_holdings?: Record<string, number> | null;
  portfolio_name?: string | null;
  benchmark?: string | null;
  portfolio_nav?: number | null;
  as_of_date?: string | null;
  goal: OptimizationGoal;
  book_mode: OptimizationBookMode;
  candidate_tickers?: string[];
  max_weight?: number | null;
  min_weight?: number | null;
  max_gross_exposure?: number | null;
  max_turnover?: number | null;
  min_position_weight?: number;
  transaction_cost_bps?: number;
  risk_aversion?: number | null;
  factor_bounds?: Record<string, OptimizerBound>;
  ticker_bounds?: Record<string, OptimizerBound>;
  locked_tickers?: string[];
  excluded_tickers?: string[];
  max_stress_loss?: number | null;
  stress_scenario_keys?: string[];
  custom_stress_shocks?: Record<string, number> | null;
  views?: OptimizerView[];
  include_frontier?: boolean;
}

export interface OptimizerConstraintDiagnostic {
  constraint: string;
  status: "satisfied" | "binding" | "relaxed" | string;
  target: string;
  achieved: string;
  message: string;
}

export interface OptimizerPortfolioSummary {
  holdings: Record<string, number>;
  annualized_vol: number;
  factor_vol: number;
  specific_vol: number;
  factor_risk_share: number;
  expected_return_annual: number;
  sharpe_ratio: number;
  tracking_error: number | null;
  diversification_ratio: number;
  effective_n_weights: number;
  effective_n_risk: number;
  gross_exposure: number;
  net_exposure: number;
  worst_stress_pnl: number;
  worst_stress_name: string;
  cvar_stress_pnl: number;
  factor_exposures: Record<string, number>;
  factor_risk_by_group: Record<string, number>;
  risk_contribution_by_ticker: Record<string, number>;
}

export interface OptimizerTradeRow {
  ticker: string;
  current_weight: number;
  optimized_weight: number;
  delta_weight: number;
  current_risk_share: number;
  optimized_risk_share: number;
  marginal_risk: number;
  implied_return_annual: number;
  notional_delta_usd: number | null;
  action: "buy" | "sell" | "add_hedge" | "exit" | "short" | "cover" | "hold" | string;
  is_candidate: boolean;
}

export interface OptimizerStressComparisonRow {
  key: string;
  name: string;
  current_pnl: number;
  optimized_pnl: number;
  delta_pnl: number;
  is_custom: boolean;
}

export interface OptimizerFrontierPoint {
  detail?: {
    summary: OptimizerPortfolioSummary;
    trades: OptimizerTradeRow[];
    stress_comparison: OptimizerStressComparisonRow[];
  };
  label: string;
  turnover: number;
  annualized_vol: number;
  expected_return_annual: number;
  worst_stress_pnl: number;
  tracking_error: number | null;
  holdings: Record<string, number>;
}

export interface PortfolioOptimizeResponse {
  portfolio_name: string;
  as_of: string;
  goal: OptimizationGoal;
  book_mode: OptimizationBookMode;
  benchmark_ticker: string | null;
  portfolio_nav: number | null;
  feasible: boolean;
  solver_status: string;
  solver_iterations: number;
  warnings: string[];
  constraint_diagnostics: OptimizerConstraintDiagnostic[];
  current: OptimizerPortfolioSummary;
  optimized: OptimizerPortfolioSummary;
  trades: OptimizerTradeRow[];
  turnover_one_way: number;
  estimated_cost_bps: number;
  estimated_cost_usd: number | null;
  stress_comparison: OptimizerStressComparisonRow[];
  frontier: OptimizerFrontierPoint[];
  disclaimer: string;
}
