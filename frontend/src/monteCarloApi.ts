/** Typed HTTP client for nami's $0-AI 4-model Monte Carlo simulation engine
 * (`POST /api/portfolios/monte-carlo`, `nami-mc-v2`), shared identically with MCP `run_monte_carlo`.
 * Strictly lazy-imported by MonteCarloStudio so initial JS bundle pays 0 bytes. */
import { fetchValidatedRecord } from "./httpClient";
import type { TagFilterExpr } from "./types";

export type MonteCarloModel =
  | "student_t_factor"
  | "gaussian_factor"
  | "block_bootstrap"
  | "regime_switching";

export type RebalanceFrequency = "buy_and_hold" | "periodic" | "threshold_band";

export interface RegimeSwitchingParams {
  p_calm_to_stress?: number;
  p_stress_to_calm?: number;
  stress_vol_multiplier?: number;
  stress_corr_boost?: number;
  stress_drift_annual?: number;
  start_in_stress?: boolean;
}

export interface MonteCarloCashflowSpec {
  periodic_amount: number;
  every_weeks?: number;
  annual_inflation_rate?: number;
}

export interface MonteCarloRequest {
  portfolio_id?: string;
  saved_portfolio_id?: string;
  group_id?: string;
  dynamic_group_id?: string;
  portfolio_ids?: string[];
  tag_filter?: TagFilterExpr;
  position_ids?: string[];
  snapshot_id?: string;
  portfolio_key?: string;
  portfolio_name?: string;
  portfolio_holdings?: Record<string, number>;
  position_quantities?: Record<string, number>;
  benchmark?: string;
  portfolio_nav?: number;
  reporting_currency?: string;
  as_of_date?: string;
  include_proxies?: boolean;
  privacy_mode?: boolean;
  compare_portfolio_id?: string;
  compare_portfolio_key?: string;
  compare_portfolio_holdings?: Record<string, number>;
  compare_label?: string;
  model?: MonteCarloModel;
  horizon_weeks?: number;
  horizon_days?: number;
  horizon_years?: number;
  step_weeks?: number;
  num_paths?: number;
  seed?: number;
  degrees_of_freedom?: number;
  block_weeks?: number;
  vol_multiplier?: number;
  annual_drift_override?: number;
  factor_drift_overrides?: Record<string, number>;
  conditional_factor_shocks?: Record<string, number>;
  rebalance_frequency?: RebalanceFrequency;
  rebalance_every_weeks?: number;
  rebalance_band?: number;
  transaction_cost_bps?: number;
  antithetic?: boolean;
  regime_params?: RegimeSwitchingParams;
  cashflow?: MonteCarloCashflowSpec;
  target_returns?: number[];
  target_wealth_levels?: number[];
  include_histogram?: boolean;
  include_fan_chart?: boolean;
}

export interface MonteCarloDistributionStats {
  mean_return: number;
  std_dev_return: number;
  skewness: number;
  excess_kurtosis: number;
  p01_return: number;
  p05_return: number;
  p10_return: number;
  p25_return: number;
  p50_return: number;
  p75_return: number;
  p90_return: number;
  p95_return: number;
  p99_return: number;
  cagr_p10: number;
  cagr_p50: number;
  cagr_p90: number;
  terminal_wealth_p05: number;
  terminal_wealth_p10: number;
  terminal_wealth_p50: number;
  terminal_wealth_p90: number;
  terminal_wealth_mean: number;
  var_95_pct: number;
  var_99_pct: number;
  es_95_pct: number;
  es_99_pct: number;
  var_95_reporting: number;
  var_99_reporting: number;
  es_95_reporting: number;
  es_99_reporting: number;
  var_99_mc_se: number;
  es_99_mc_se: number;
  prob_positive_return: number;
  prob_beat_inflation?: number | null;
  prob_beat_benchmark?: number | null;
  prob_depletion: number;
  median_depletion_week?: number | null;
}

export interface MonteCarloDrawdownStats {
  max_drawdown_median: number;
  max_drawdown_p90: number;
  max_drawdown_p95: number;
  max_drawdown_p99: number;
  prob_drawdown_ge_10pct: number;
  prob_drawdown_ge_20pct: number;
  prob_drawdown_ge_30pct: number;
  prob_drawdown_ge_50pct: number;
  median_max_underwater_weeks: number;
}

export interface MonteCarloGoalProbability {
  kind: string;
  target: number;
  label: string;
  prob_reach_at_horizon: number;
  prob_hit_anytime: number;
  median_first_hit_week?: number | null;
}

export interface MonteCarloFanPoint {
  week: number;
  p05_return: number;
  p10_return: number;
  p25_return: number;
  p50_return: number;
  p75_return: number;
  p90_return: number;
  p95_return: number;
  p10_wealth: number;
  p50_wealth: number;
  p90_wealth: number;
}

export interface MonteCarloTailPosition {
  ticker: string;
  initial_weight: number;
  avg_return_in_worst_5pct: number;
  avg_contrib_in_worst_5pct: number;
  share_of_worst_5pct_loss: number;
  avg_contrib_in_worst_1pct: number;
}

export interface MonteCarloHistogramBin {
  lower_return: number;
  upper_return: number;
  count: number;
  probability: number;
}

export interface MonteCarloComparisonDelta {
  compare_label: string;
  compare_distribution: MonteCarloDistributionStats;
  compare_drawdowns: MonteCarloDrawdownStats;
  delta_p50_return: number;
  delta_cagr_p50: number;
  delta_var_95_pct: number;
  delta_es_99_pct: number;
  delta_max_drawdown_p95: number;
  prob_compare_outperforms: number;
  paired_es_99_se: number;
}

export interface MonteCarloResult {
  sampler_version: string;
  model: MonteCarloModel;
  portfolio_name: string;
  reporting_currency: string;
  initial_nav: number;
  as_of_date: string;
  horizon_weeks: number;
  step_weeks: number;
  num_paths: number;
  seed: number;
  antithetic_used: boolean;
  rebalance_frequency: RebalanceFrequency;
  avg_annualized_turnover: number;
  avg_total_rebalance_cost_pct: number;
  stress_regime_occupancy?: number | null;
  initial_conditional_shock_pnl?: number | null;
  distribution: MonteCarloDistributionStats;
  drawdowns: MonteCarloDrawdownStats;
  goal_probabilities: MonteCarloGoalProbability[];
  tail_drivers: MonteCarloTailPosition[];
  systematic_variance_share: number;
  fan_chart: MonteCarloFanPoint[];
  histogram: MonteCarloHistogramBin[];
  comparison?: MonteCarloComparisonDelta | null;
  compute_ms: number;
  warnings: string[];
  disclaimer: string;
}

export function runMonteCarloSimulation(
  request: MonteCarloRequest,
  signal?: AbortSignal
): Promise<MonteCarloResult> {
  return fetchValidatedRecord<MonteCarloResult>("/api/portfolios/monte-carlo", {
    method: "POST",
    body: JSON.stringify(request),
    signal
  });
}
