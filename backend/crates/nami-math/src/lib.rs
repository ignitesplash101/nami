pub mod attribution;
pub mod completion;
pub mod diagnostics;
pub mod envelope;
pub mod regime;
pub mod regression;
pub mod shocks;
pub mod stress_pack;
pub mod validation;

pub use attribution::{
    conditional_shapley_attribution, conditional_shapley_attribution_explicit,
    conditional_shapley_attribution_grouped, grouped_attribution_from_full, naive_attribution,
    warm_full_conditional_explainer, DEFAULT_MIN_BACKGROUND_ROWS,
};
pub use completion::{
    classify_plausibility, complete_shocks, conditional_shock_tensions, fit_relative_basis,
    ledoit_wolf_shrinkage, mahalanobis_distance, shrunk_covariance, RelativeBasis, ShockCompletion,
};
pub use diagnostics::generate_risk_diagnostics;
pub use envelope::{
    compute_envelope_from_matrix, envelope_from_map, envelope_to_map, linear_quantile,
};
pub use regime::{
    build_market_regime_context, classify_vix_regime, classify_vix_term_structure,
    summarize_fred_macro_context, MACRO_BELLWETHER_FACTORS, MAX_PORTFOLIO_HOLDINGS_IN_CONTEXT,
    REGIME_INDICATOR_TICKERS,
};
pub use regression::{
    demean_factor_history, estimate_betas, estimate_betas_and_stats, estimate_betas_for_portfolio,
    select_vintage_factors,
};
pub use shocks::{
    analog_replay_pnl, apply_shocks, compute_severity_ladder, portfolio_idio_band, portfolio_pnl,
};
pub use stress_pack::{
    complete_and_score_shocks, empirical_shocks_for_tags, score_stress_pack, StressScenarioSpec,
};
pub use validation::{
    validate_factor_overrides, validate_shock_proposal, MAX_ABS_PERIPHERY_SHOCK,
    MIN_ENVELOPE_COUNT_FOR_BAND_CHECK,
};
