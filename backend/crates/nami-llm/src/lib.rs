pub mod analysis_review;
pub mod decomposition;
pub mod gemini_client;
pub mod metering;
pub mod narrative_shapley;
pub mod predictive_stress;
pub mod prompts;
pub mod scenario;

pub use analysis_review::{
    analysis_review_schema, analysis_review_system_prompt, build_redacted_review_context,
    estimate_review_cost, execute_gemini_assumption_review, format_review_user_message,
    merge_review_locks, review_dedup_key, run_deterministic_diagnostics, AnalysisReviewCache,
    ExecuteReviewRequest, RedactedReviewContext, REVIEW_MAX_COST_USD_CAP, REVIEW_MAX_OUTPUT_TOKENS,
};
pub use decomposition::{decompose_scenario, DEFAULT_DECOMPOSITION_TTL_HOURS};
pub use gemini_client::{
    build_vertex_request_body, call_shape, extract_citations, has_grounding,
    is_transient_grpc_status, is_transient_http_code, parse_vertex_sse_stream, vertex_base_url,
    vertex_stream_generate_url, GeminiService, ProposeHorizonShocksRequest, ProposeShocksRequest,
    VertexGeminiTransport, GEMINI_CALL_TIMEOUT_SECS, GEMINI_RETRY_DELAYS_MS,
};
pub use metering::{
    cost_usd, enforce_run_cap, today_key, MeteredGeminiTransport, RunTelemetry,
    RunTelemetrySnapshot, RESERVE_TOKENS_IN, RESERVE_TOKENS_OUT,
};
pub use narrative_shapley::{compute_narrative_shapley, compute_shapley_from_payoffs};
pub use predictive_stress::{
    build_deterministic_fallback_scenario_set, estimate_refresh_cost,
    format_predictive_stress_user_message, parse_and_validate_scenario_set_json,
    predictive_scenario_set_schema, refresh_predictive_scenario_set, PredictiveRefreshSingleFlight,
    RefreshScenarioSetOutcome, RefreshScenarioSetRequest,
};
pub use prompts::{
    analog_grounded_narrative_prompt, analog_selection_prompt, analog_selection_schema,
    decomposition_prompt, decomposition_schema, envelope_records,
    format_analog_grounded_narrative_user_message, format_analog_selection_user_message,
    format_decomposition_user_message, format_grounded_narrative_user_message,
    format_horizon_grounded_narrative_user_message, format_horizon_macro_user_message,
    format_shock_edit_user_message, format_shock_extraction_user_message,
    grounded_narrative_prompt, horizon_backdated_narrative_prompt, horizon_macro_proposal_prompt,
    horizon_macro_proposal_schema, language_instruction, market_context_block, rounded_holdings,
    shock_edit_prompt, shock_edit_schema, shock_extraction_prompt, shock_proposal_schema,
    EnvelopePromptRecord, HORIZON_PROMPT_VERSION, PROMPT_VERSION,
};
pub use scenario::{
    adjust_scenario_shocks, compute_book_monte_carlo, compute_book_profile,
    compute_book_profile_as_of, compute_book_reverse_stress, compute_book_risk_analytics,
    compute_deterministic_preset_cache_key, compute_events_replay, compute_events_replay_as_of,
    compute_horizon_cache_key, compute_horizon_path_free, compute_scenario_cache_key,
    compute_shock_completion, compute_stress_pack, compute_stress_pack_as_of,
    default_tactical_horizons, evaluate_shocks_for_portfolio,
    evaluate_two_factor_grid_for_portfolio, optimize_portfolio, optimize_portfolio_extended,
    resolve_benchmark, run_deterministic_preset_scenario, run_horizon_scenario, run_scenario,
    AdjustScenarioRequest, EvaluatedShockOutcome, OptimizePortfolioEngineRequest,
    RunDeterministicPresetRequest, RunHorizonScenarioRequest, RunScenarioRequest,
    ScenarioEngineDeps, ScenarioSingleFlight, SingleFlightGuard, MAX_INFLIGHT_KEYS,
    MAX_SELECTED_ANALOGS, MIN_ELIGIBLE_ANALOG_EVENTS, MIN_SELECTED_ANALOGS,
};
