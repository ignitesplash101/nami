//! Phase 73: Shared Interactive Portfolio Analysis service powering BOTH `/api/analysis/*`
//! HTTP routes and the 6 cohesive MCP tools (`ask_analysis`, `visualize_analysis`,
//! `review_analysis`, `rerun_analysis`, `get_analysis`, `compare_analyses`).
//!
//! Zero second pricing engine: every valuation, stress P&L, structural risk contribution,
//! two-factor sensitivity grid, and constrained optimization delegates directly to Nami's
//! single authoritative `nami-math` / `nami-data` / `nami-llm` / `wealth_service` engines.

use std::collections::HashMap;

use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use nami_analysis::nl::default_heatmap_range;
use nami_analysis::nl_shocks::describe_shocks;
use nami_core::analysis::{
    AnalysisActionKind, AnalysisChartSpec, AnalysisChartType, AnalysisComparisonResponse,
    AnalysisCostQuote, AnalysisKind, AnalysisOperationKind, AnalysisReviewRecord,
    AnalysisRunRecord, AnalysisThreadRecord, AnalysisTurn, AskAnalysisResponse, AssumptionDiffRow,
    ClarificationOption, ClarificationPrompt, ComparisonThresholdRule, FxLegMetadata,
    FxSnapshotMetadata, MultiMarketPredictedVsActualRow, PersistedComparisonView,
    PositionSizingRequest, ReplayVerificationResult, SelectionContext, SensitivityHeatmapCell,
    SensitivityHeatmapGrid, SizingAccountCashLedgerRow, SizingExecutionProvenance,
    SizingPreviewRecord, SizingVerificationReport, ThresholdRuleMutation, TraceableCalculationRow,
    TraceableFact, ANALYSIS_CHART_SPEC_VERSION,
};
use nami_core::calendar::latest_market_date;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::portfolio::{Portfolio, CASH_USD_TICKER};
use nami_core::schemas::{OptimizationBookMode, OptimizationGoal, PortfolioOptimizeRequest};
use nami_core::universe::{factor_by_name, is_relativized_equity_factor, FactorReturnUnit};
use nami_core::wealth::{
    AssetClass, PositionInputMode, PositionRecord, RiskAnalyticsResponse, RunManifest,
    ShareRoundingMode, UnifiedPortfolioSelector, ValuationMethod,
};
use nami_core::NAMI_ENGINE_VERSION;
use nami_data::fetch_fx_to_usd;
use nami_data::fx::SUPPORTED_CURRENCIES;
use nami_llm::{
    build_redacted_review_context, compute_book_risk_analytics, estimate_review_cost,
    evaluate_shocks_for_portfolio, evaluate_two_factor_grid_for_portfolio,
    execute_gemini_assumption_review, merge_review_locks, run_deterministic_diagnostics,
    ExecuteReviewRequest,
};

use crate::analysis_compare::{
    describe_change_by_account, explain_comparison_mark, explain_single_run_ranked,
    CompareRequestOptions,
};
use crate::analysis_matrix::{
    build_matched_matrix, canonical_portfolio_sig, convert_amount_via_run_fx,
    holdings_economically_equal, run_nav_in_ccy, run_net_pnl_pct_and_rep, run_total_pnl,
    shocks_economically_equal, try_run_explicit_fee_in_ccy,
};
use crate::analysis_nl::{detect_language, parse_analysis_prompt};
use crate::analysis_sizing::compute_account_plan_digest;
use crate::errors::{
    map_analysis_error, map_free_engine_error, map_run_error, map_store_error, ApiError,
};
use crate::state::AppState;
use crate::wealth_service::{
    compute_selector_performance, evaluate_selector_mtm, risk_portfolio_from_valuation,
    run_wealth_optimization_sync,
};

pub const DEFAULT_ANALYSIS_OWNER: &str = "admin";
const ANALYSIS_RUN_TTL_DAYS: i64 = 90;

pub use nami_analysis::charts::{build_chart_spec_for_run, build_chart_spec_for_run_with_baseline};
pub use nami_analysis::format::{
    build_provenance, compute_input_pin_hash, format_factor_val, format_money, format_signed_money,
    make_opaque_id, preset_stress_shocks, translate_run_amount,
};

/// Provenance of a case: the valuation that priced its holdings, with the curated snapshot that
/// its own factor model was fitted on.
fn manifest_on_factor_data(
    valuation: Option<RunManifest>,
    snapshot_as_of: Option<String>,
) -> Option<RunManifest> {
    valuation.map(|manifest| RunManifest {
        curated_snapshot_as_of: snapshot_as_of,
        ..manifest
    })
}

fn run_blocking_if_mt<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

pub(super) fn compute_comparison_set(
    runs: &[AnalysisRunRecord],
    explicit_baseline_id: Option<&str>,
    explicit_target_id: Option<&str>,
    opts: &CompareRequestOptions,
) -> Result<AnalysisComparisonResponse, ApiError> {
    run_blocking_if_mt(|| {
        nami_analysis::compare::compute_comparison_set(
            runs,
            explicit_baseline_id,
            explicit_target_id,
            opts,
        )
    })
    .map_err(map_analysis_error)
}

pub(super) fn compute_ordered_comparison(
    baseline: &AnalysisRunRecord,
    target: &AnalysisRunRecord,
    extra_runs: &[AnalysisRunRecord],
    opts: &CompareRequestOptions,
) -> Result<AnalysisComparisonResponse, ApiError> {
    run_blocking_if_mt(|| {
        nami_analysis::compare::compute_ordered_comparison(baseline, target, extra_runs, opts)
    })
    .map_err(map_analysis_error)
}

pub(super) fn apply_threshold_mutation(
    existing: &[ComparisonThresholdRule],
    previous_rules: &[ComparisonThresholdRule],
    current_version: u64,
    mutation: &ThresholdRuleMutation,
    fallback_ccy: &str,
) -> Result<
    (
        Vec<ComparisonThresholdRule>,
        Vec<nami_core::analysis::ThresholdRuleChangeSummary>,
        bool,
    ),
    ApiError,
> {
    nami_analysis::matrix::apply_threshold_mutation(
        existing,
        previous_rules,
        current_version,
        mutation,
        fallback_ccy,
    )
    .map_err(map_analysis_error)
}

mod ask;
mod comparison_view;
mod create_branch;
mod heatmap_matrix;
mod replay_review;
mod sizing_exec;
mod store_ops;

#[allow(unused_imports)]
pub use ask::*;
#[allow(unused_imports)]
pub use comparison_view::*;
#[allow(unused_imports)]
pub use create_branch::*;
#[allow(unused_imports)]
pub use heatmap_matrix::*;
#[allow(unused_imports)]
pub use replay_review::*;
#[allow(unused_imports)]
pub use sizing_exec::*;
#[allow(unused_imports)]
pub use store_ops::*;
