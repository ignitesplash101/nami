pub mod attribution;
pub mod completion;
pub mod diagnostics;
pub mod envelope;
pub mod horizon;
pub(crate) mod linalg;
pub mod monte_carlo;
pub mod optimizer;
pub mod performance;
pub mod personal_wealth;
pub mod predictive_stress;
pub mod regime;
pub mod regression;
pub mod risk_analytics;
pub mod shocks;
pub mod stress_pack;
pub mod validation;

pub use attribution::{
    conditional_shapley_attribution, conditional_shapley_attribution_explicit,
    conditional_shapley_attribution_grouped, conditional_shapley_from_exposures,
    grouped_attribution_from_full, naive_attribution, warm_full_conditional_explainer,
    DEFAULT_MIN_BACKGROUND_ROWS,
};
pub use completion::{
    classify_plausibility, classify_plausibility_student_t, complete_shocks,
    complete_shocks_at_horizon, conditional_shock_tensions, factor_horizon_variance_scale,
    fit_equity_relative_basis, fit_relative_basis, ledoit_wolf_shrinkage, mahalanobis_distance,
    scale_covariance_for_horizon, shrunk_covariance, slice_covariance, RelativeBasis,
    ShockCompletion, DEFAULT_STUDENT_T_NU, VIX_WEEKLY_AR1_RHO,
};
pub use diagnostics::{
    generate_risk_diagnostics, generate_risk_diagnostics_with_cov, localize_diagnostics_ja,
};
pub use envelope::{
    compute_envelope_from_matrix, envelope_bounds, envelope_from_map, envelope_map_bounds,
    envelope_to_map, linear_quantile,
};
pub use horizon::{
    compute_horizon_path, compute_rolling_horizon_envelope, cumulative_to_leg_factor,
    cumulative_to_leg_periphery, factor_leg_transition_variance_scale,
    scale_covariance_for_leg_transition, validate_horizon_proposal, HorizonPathComputeInput,
    MAX_HORIZON_CHECKPOINTS, MAX_HORIZON_WEEKS, MIN_EFFECTIVE_BLOCKS_FOR_ROLLING_BAND,
    MIN_HORIZON_CHECKPOINTS,
};
pub use monte_carlo::{run_monte_carlo_simulation, MonteCarloInput};
pub use optimizer::{
    build_universe_fitting_portfolio, ceil_pct_2dp, compute_allocation_drift,
    default_lot_size_for_ticker, optimize_portfolio_math, optimize_portfolio_math_extended,
    revalidate_saved_optimization, scenario_inputs_from_stress_pack, AccountCashSeed,
    AccountLotQuote, ExecutablePlanInput, ExecutablePositionQuote, GroupWeightBound,
    OptimizePortfolioInput, OptimizerScenarioInput, TOL_TURNOVER,
};
pub use performance::{compute_performance_analytics, compute_xirr, PerformanceInput};
pub use predictive_stress::{
    compute_forecast_validation_summary, run_predictive_stress_simulation,
    PredictiveSimulationInput, SimulationBookInput, SimulationPositionInput, WhatIfBookVariant,
};
pub use regime::{
    build_market_regime_context, classify_vix_regime, classify_vix_term_structure,
    merge_jgb_macro_context, summarize_fred_macro_context, summarize_jgb_macro_context,
    MACRO_BELLWETHER_FACTORS, MAX_PORTFOLIO_HOLDINGS_IN_CONTEXT, REGIME_INDICATOR_TICKERS,
};
pub use regression::{
    demean_factor_history, empirical_portfolio_idio_vol_weekly, estimate_betas,
    estimate_betas_and_stats, estimate_betas_for_portfolio, estimate_betas_stats_and_residuals,
    estimate_betas_stats_and_residuals_tiered, estimate_betas_stats_and_residuals_weighted,
    select_vintage_factors, tiered_relative_alphas, TIERED_ALPHA_MULT_MACRO,
    TIERED_ALPHA_MULT_REGIONAL, TIERED_ALPHA_MULT_SECTOR_STYLE,
};
pub use risk_analytics::{compute_reverse_stress, compute_risk_analytics, RiskAnalyticsInput};
pub use shocks::{
    analog_replay_pnl, analog_replay_pnl_in_basis, apply_shocks, compute_severity_ladder,
    compute_severity_ladder_coherent, compute_severity_ladder_with_exposures,
    effective_anchor_exposures, portfolio_idio_band, portfolio_idio_band_empirical, portfolio_pnl,
    portfolio_pnl_completed, portfolio_pnl_direct_relative, CompletedScenarioPnL,
};
pub use stress_pack::{
    complete_and_score_shocks, empirical_shocks_for_tags, scenario_fallback_shocks,
    score_stress_pack, score_stress_pack_in_basis, FallbackShocks, StressScenarioSpec,
};
pub use validation::{
    validate_factor_overrides, validate_shock_proposal, MAX_ABS_PERIPHERY_SHOCK,
    MIN_ENVELOPE_COUNT_FOR_BAND_CHECK,
};
