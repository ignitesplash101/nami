//! Canonical admin-only Personal Wealth Planning service shared identically by
//! HTTP routes (`routes/personal_wealth.rs`) and authenticated MCP tools
//! (`mcp_personal_wealth.rs`).
//!
//! Security & architectural guarantees:
//! - Strictly gated by `PERSONAL_WEALTH_ENABLED` (default `false`), independent of
//!   Predictive Stress Testing.
//! - Every read, write, preview, apply, job, and export binds to server-derived
//!   `(owner_id, household_id)` — never trusting client-supplied owner labels.
//! - Reuses `wealth_service::evaluate_selector_mtm`, `wealth_service::run_wealth_optimization_sync`,
//!   and `nami-math::personal_wealth` behind small typed adapters (zero parallel math).
//! - Zero raw financial details, labels, or transaction descriptions ever enter logs.
//! - Zero proprietary third-party vendor names in any code, copy, or schema.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use chrono::{Duration, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use nami_core::calendar::latest_market_date;
use nami_core::errors::NamiError;
use nami_core::personal_wealth::{
    normalize_currency, round_currency, sanitize_spreadsheet_cell, AllocationCandidateEvaluation,
    CashflowAnalysisResult, CashflowCollectionItem, CashflowEntryRecord, CashflowKind,
    CashflowRuleRecord, ControlCheckVariance, ControlTotalEntry, DeterministicProjectionResult,
    EntityScope, EntityViewMode, FinancialGoalRecord, GoalAllocationProposalResult,
    GoalAllocationRequest, GoalContributionRule, GoalKind, GoalPortfolioSummary,
    HouseholdBalanceSheet, HouseholdConfigRecord, HouseholdStressResult, HouseholdStressSpec,
    ImportAccountDelta, ImportAuditRecord, ImportConflict, ImportDataShape, ImportDiffSummary,
    ImportPreviewRecord, ImportPreviewStatus, ImportRowIssue, ImportSourceKind,
    LiquidityRunwayResult, MonteCarloConfig, MonteCarloSimulationResult, PersonalWealthCollection,
    PersonalWealthRestoreSummary, PersonalWealthStoredDoc, PlanComparisonResult,
    PlanningAssumptions, QuoteBasis, RecurrenceCadence, RecurringCommitmentRecord,
    ReservePolicyRecord, ReviewStatus, SnapshotItem, SnapshotScope, SourceLineage,
    WealthAccountKind, WealthAccountRecord, WealthHistoryResponse, WealthInsightsResponse,
    WealthJobState, WealthJobStatusRecord, WealthLiquidityTier, WealthOverviewResponse,
    WealthPlanRecord, WealthRunKind, WealthRunRecord, WealthSnapshotRecord,
    IMPORT_PREVIEW_TTL_MINUTES, MAX_IMPORT_BYTES, MAX_IMPORT_ROWS, MAX_TEXT_FIELD_CHARS,
    PERSONAL_WEALTH_DISCLAIMER, PERSONAL_WEALTH_SCHEMA_VERSION,
};
use nami_core::schemas::{OptimizationBookMode, OptimizationGoal, PortfolioOptimizeRequest};
use nami_core::wealth::{
    AssetClass, HouseholdOptimizerConstraints, LiquidityTier, ShareRoundingMode,
    UnifiedPortfolioSelector,
};
use nami_data::validate_document_id;
use nami_math::personal_wealth::{
    analyze_cashflows, compare_plans, compute_household_balance_sheet, compute_liquidity_runway,
    compute_wealth_history_and_waterfall, compute_wealth_insights, evaluate_goals,
    run_deterministic_projection, run_household_stress, run_long_horizon_monte_carlo,
    BalanceSheetInput, LinkedPortfolioItem,
};

use crate::context::RequestContext;
use crate::errors::{map_store_error, ApiError};
use crate::state::AppState;
use crate::wealth_service;

pub const DEFAULT_PW_OWNER_ID: &str = "admin";
pub const DEFAULT_PW_HOUSEHOLD_ID: &str = "default";
const DEFAULT_STALE_DAYS: i64 = 30;
const MAX_RUNTIME_JOBS: usize = 256;

/// Server-derived authorization scope for every Personal Wealth operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrincipalScope {
    pub owner_id: String,
    pub household_id: String,
}

impl PrincipalScope {
    pub fn default_admin() -> Self {
        Self {
            owner_id: DEFAULT_PW_OWNER_ID.to_string(),
            household_id: DEFAULT_PW_HOUSEHOLD_ID.to_string(),
        }
    }
}

type RuntimeKey = (u64, String, String, String);
type CancelRegistry = Mutex<HashMap<RuntimeKey, Arc<AtomicBool>>>;
type ImportLockRegistry = Mutex<HashMap<RuntimeKey, Arc<tokio::sync::Mutex<()>>>>;

/// Process-local runtime coordination state (job registry, cooperative cancellation flags,
/// and per-preview atomic apply locks) keyed by ABA-safe monotonic store ID + `(owner_id, household_id, id)`.
struct PersonalWealthRuntime {
    store_ids: Mutex<Vec<(Weak<dyn nami_core::traits::PersistenceStore>, u64)>>,
    next_store_id: AtomicU64,
    jobs: Mutex<HashMap<RuntimeKey, WealthJobStatusRecord>>,
    cancels: CancelRegistry,
    import_locks: ImportLockRegistry,
}

impl Default for PersonalWealthRuntime {
    fn default() -> Self {
        Self {
            store_ids: Mutex::new(Vec::new()),
            next_store_id: AtomicU64::new(1),
            jobs: Mutex::new(HashMap::new()),
            cancels: Mutex::new(HashMap::new()),
            import_locks: Mutex::new(HashMap::new()),
        }
    }
}

fn runtime() -> &'static PersonalWealthRuntime {
    static RT: OnceLock<PersonalWealthRuntime> = OnceLock::new();
    RT.get_or_init(PersonalWealthRuntime::default)
}

fn store_key(state: &AppState) -> u64 {
    let rt = runtime();
    let candidate = Arc::downgrade(&state.store);
    let mut guard = rt.store_ids.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|(weak, _)| weak.strong_count() > 0);
    for (weak, id) in guard.iter() {
        if Weak::ptr_eq(weak, &candidate) {
            return *id;
        }
    }
    let id = rt.next_store_id.fetch_add(1, Ordering::Relaxed);
    guard.push((candidate, id));
    id
}

fn import_apply_lock(
    state: &AppState,
    scope: &PrincipalScope,
    preview_id: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    let key = (
        store_key(state),
        scope.owner_id.clone(),
        scope.household_id.clone(),
        preview_id.to_string(),
    );
    let mut guard = runtime()
        .import_locks
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.len() > 512 {
        guard.retain(|_, v| Arc::strong_count(v) > 1);
    }
    Arc::clone(
        guard
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

fn record_job(state: &AppState, scope: &PrincipalScope, job: WealthJobStatusRecord) {
    let mut guard = runtime().jobs.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_RUNTIME_JOBS {
        if let Some(oldest) = guard
            .iter()
            .min_by_key(|(_, v)| v.updated_at)
            .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
    }
    guard.insert(
        (
            store_key(state),
            scope.owner_id.clone(),
            scope.household_id.clone(),
            job.job_id.clone(),
        ),
        job,
    );
}

fn register_job_cancel(state: &AppState, scope: &PrincipalScope, job_id: &str) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    let mut guard = runtime().cancels.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_RUNTIME_JOBS {
        guard.retain(|_, v| Arc::strong_count(v) > 1);
    }
    guard.insert(
        (
            store_key(state),
            scope.owner_id.clone(),
            scope.household_id.clone(),
            job_id.to_string(),
        ),
        Arc::clone(&flag),
    );
    flag
}

/// Fail-closed feature switch guard. Returns HTTP 404 `feature_disabled` when off.
pub fn require_feature_enabled(state: &AppState) -> Result<(), ApiError> {
    if !state.config.personal_wealth_enabled {
        return Err(ApiError::coded(
            http::StatusCode::NOT_FOUND,
            "feature_disabled",
            "Personal Wealth Planning is disabled on this server (PERSONAL_WEALTH_ENABLED=false).",
        ));
    }
    Ok(())
}

/// Validate and bind a requested `household_id` to the authenticated `owner_id`.
/// Rejects unauthorized or foreign household IDs fail-closed (`403 Forbidden`).
pub async fn resolve_principal_scope(
    state: &AppState,
    owner_id: &str,
    requested_household_id: Option<&str>,
    allow_create_new: bool,
) -> Result<PrincipalScope, ApiError> {
    let hh = requested_household_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_PW_HOUSEHOLD_ID);
    validate_document_id(hh).map_err(|e| ApiError::unprocessable(e.to_string()))?;

    if hh != DEFAULT_PW_HOUSEHOLD_ID && !allow_create_new {
        let existing = state
            .store
            .pw_get_doc(PersonalWealthCollection::Households, hh, owner_id, hh)
            .await
            .map_err(map_store_error)?;
        if existing.is_none() {
            return Err(ApiError::forbidden(format!(
                "Household '{hh}' is not authorized for the authenticated principal."
            )));
        }
    }

    Ok(PrincipalScope {
        owner_id: owner_id.to_string(),
        household_id: hh.to_string(),
    })
}

fn new_pw_id(prefix: &str) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}_{}", &raw[..12])
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut s = String::with_capacity(64);
    for b in digest {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn sanitize_text(raw: &str, field: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_TEXT_FIELD_CHARS {
        return Err(ApiError::unprocessable(format!(
            "Field '{field}' exceeds maximum length of {MAX_TEXT_FIELD_CHARS} characters."
        )));
    }
    Ok(trimmed.to_string())
}

// ============================================================================
// Household Config & Linked Portfolio Adapter
// ============================================================================

/// Load household configuration or synthesize a read-only default without mutating storage.
pub async fn load_household_config(
    state: &AppState,
    scope: &PrincipalScope,
) -> Result<HouseholdConfigRecord, ApiError> {
    if let Some(doc) = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Households,
            &scope.household_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
    {
        let mut cfg: HouseholdConfigRecord = serde_json::from_value(doc.payload)
            .map_err(|e| ApiError::internal(format!("Corrupt household config: {e}")))?;
        cfg.revision = doc.revision;
        return Ok(cfg);
    }
    let now = Utc::now();
    Ok(HouseholdConfigRecord {
        household_id: scope.household_id.clone(),
        owner_id: scope.owner_id.clone(),
        name: "Household".to_string(),
        base_reporting_currency: "JPY".to_string(),
        members: vec![],
        linked_portfolio_ids: vec![],
        linked_group_ids: vec![],
        linked_tag_filters: vec![],
        manual_fx_per_usd: IndexMap::new(),
        fx_as_of_date: None,
        default_assumptions: PlanningAssumptions::default(),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 0,
        archived: false,
        created_at: now,
        updated_at: now,
    })
}

/// Update (or create) household configuration with optional revision check.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateHouseholdInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub base_reporting_currency: Option<String>,
    #[serde(default)]
    pub members: Option<Vec<nami_core::personal_wealth::HouseholdMember>>,
    #[serde(default)]
    pub linked_portfolio_ids: Option<Vec<String>>,
    #[serde(default)]
    pub linked_group_ids: Option<Vec<String>>,
    #[serde(default)]
    pub linked_tag_filters: Option<Vec<nami_core::wealth::TagFilterExpr>>,
    #[serde(default)]
    pub manual_fx_per_usd: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub fx_as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub default_assumptions: Option<PlanningAssumptions>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

pub async fn update_household_config(
    state: &AppState,
    scope: &PrincipalScope,
    input: &UpdateHouseholdInput,
    ctx: Option<&RequestContext>,
) -> Result<HouseholdConfigRecord, ApiError> {
    let mut cfg = load_household_config(state, scope).await?;
    if let Some(ref name) = input.name {
        let clean = sanitize_text(name, "name")?;
        if clean.is_empty() {
            return Err(ApiError::unprocessable("Household name cannot be empty."));
        }
        cfg.name = clean;
    }
    if let Some(ref ccy) = input.base_reporting_currency {
        cfg.base_reporting_currency =
            normalize_currency(ccy).map_err(|e| ApiError::unprocessable(e.to_string()))?;
    }
    if let Some(ref members) = input.members {
        cfg.members = members.clone();
    }
    if let Some(ref pids) = input.linked_portfolio_ids {
        for id in pids {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
        }
        cfg.linked_portfolio_ids = pids.clone();
    }
    if let Some(ref gids) = input.linked_group_ids {
        for id in gids {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
        }
        cfg.linked_group_ids = gids.clone();
    }
    if let Some(ref filters) = input.linked_tag_filters {
        cfg.linked_tag_filters = filters.clone();
    }
    if let Some(ref fx) = input.manual_fx_per_usd {
        let mut clean_fx = IndexMap::new();
        for (k, &v) in fx {
            let norm = normalize_currency(k).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            if !v.is_finite() || v <= 0.0 {
                return Err(ApiError::unprocessable(format!(
                    "FX rate for {norm} must be positive and finite."
                )));
            }
            clean_fx.insert(norm, v);
        }
        cfg.manual_fx_per_usd = clean_fx;
    }
    if input.fx_as_of_date.is_some() {
        cfg.fx_as_of_date = input.fx_as_of_date;
    }
    if let Some(ref assump) = input.default_assumptions {
        cfg.default_assumptions = assump.clone();
    }
    cfg.owner_id = scope.owner_id.clone();
    cfg.household_id = scope.household_id.clone();
    cfg.updated_at = Utc::now();

    let val = serde_json::to_value(&cfg)
        .map_err(|e| ApiError::internal(format!("Failed to serialize household config: {e}")))?;
    let new_rev = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Households,
            &scope.household_id,
            &scope.owner_id,
            &scope.household_id,
            input.expected_revision,
            &val,
        )
        .await
        .map_err(map_store_error)?;
    cfg.revision = new_rev;
    state
        .audit(
            "personal_wealth.household.update",
            "pw_household",
            Some(scope.household_id.clone()),
            ctx,
        )
        .await;
    Ok(cfg)
}

/// Resolve effective FX table (`units_per_1_usd`) combining household manual overrides
/// with cached live display FX rates (fail-closed per missing currency; never guesses).
pub async fn resolve_fx_table(
    state: &AppState,
    household: &HouseholdConfigRecord,
) -> IndexMap<String, f64> {
    let mut fx = IndexMap::new();
    fx.insert("USD".to_string(), 1.0);
    // Pull cached display FX rates non-destructively (if warm/available; tests with offline stub may return empty)
    let display = state
        .deps
        .warm_cache
        .get_display_fx_rates(None, state.deps.market.as_ref())
        .await;
    for (k, v) in display.rates {
        if v.is_finite() && v > 0.0 {
            fx.insert(k.to_ascii_uppercase(), v);
        }
    }
    // Household manual FX overrides take precedence
    for (k, &v) in &household.manual_fx_per_usd {
        if v.is_finite() && v > 0.0 {
            fx.insert(k.to_ascii_uppercase(), v);
        }
    }
    fx
}

fn map_asset_class_to_kind(ac: AssetClass) -> WealthAccountKind {
    match ac {
        AssetClass::Cash | AssetClass::BankDeposit => WealthAccountKind::BankCash,
        AssetClass::MoneyMarketFund => WealthAccountKind::ForeignMmf,
        AssetClass::JpMutualFund => WealthAccountKind::MutualFundPer10k,
        AssetClass::DcPension | AssetClass::RetirementAccount => WealthAccountKind::Pension,
        AssetClass::CryptoBtc
        | AssetClass::CryptoEth
        | AssetClass::CryptoLst
        | AssetClass::CryptoOther => WealthAccountKind::DigitalAsset,
        AssetClass::Liability => WealthAccountKind::ManualLiability,
        AssetClass::ManualAsset => WealthAccountKind::ManualAsset,
        _ => WealthAccountKind::Equity,
    }
}

fn map_liquidity_tier(lt: LiquidityTier) -> WealthLiquidityTier {
    match lt {
        LiquidityTier::Immediate => WealthLiquidityTier::ImmediateCash,
        LiquidityTier::ShortTerm => WealthLiquidityTier::NearCash,
        LiquidityTier::Liquid => WealthLiquidityTier::Marketable,
        LiquidityTier::Restricted | LiquidityTier::Retirement => WealthLiquidityTier::Restricted,
    }
}

/// Small typed adapter bridging `wealth_service::evaluate_selector_mtm` into
/// `nami-math::personal_wealth::LinkedPortfolioItem` without duplicating valuation logic.
pub async fn gather_linked_portfolio_items(
    state: &AppState,
    household: &HouseholdConfigRecord,
    as_of_date: NaiveDate,
    reporting_currency: &str,
) -> (Vec<LinkedPortfolioItem>, Vec<String>) {
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    let mut selectors: Vec<UnifiedPortfolioSelector> = Vec::new();

    if !household.linked_portfolio_ids.is_empty() {
        selectors.push(UnifiedPortfolioSelector {
            portfolio_ids: household.linked_portfolio_ids.clone(),
            reporting_currency: Some(reporting_currency.to_string()),
            as_of_date: Some(as_of_date),
            include_proxies: true,
            ..Default::default()
        });
    }
    for gid in &household.linked_group_ids {
        selectors.push(UnifiedPortfolioSelector {
            group_id: Some(gid.clone()),
            reporting_currency: Some(reporting_currency.to_string()),
            as_of_date: Some(as_of_date),
            include_proxies: true,
            ..Default::default()
        });
    }
    for tf in &household.linked_tag_filters {
        selectors.push(UnifiedPortfolioSelector {
            tag_filter: Some(tf.clone()),
            reporting_currency: Some(reporting_currency.to_string()),
            as_of_date: Some(as_of_date),
            include_proxies: true,
            ..Default::default()
        });
    }

    for sel in selectors {
        let mut fx_overrides: HashMap<String, f64> = HashMap::new();
        for (c, &per_usd) in &household.manual_fx_per_usd {
            if per_usd > 0.0 {
                // `evaluate_selector_mtm` expects USD per 1 unit of currency
                fx_overrides.insert(c.clone(), 1.0 / per_usd);
            }
        }
        match wealth_service::evaluate_selector_mtm(state, &sel, fx_overrides).await {
            Ok((_resolved, val)) => {
                if let Some(ref manifest) = val.run_manifest {
                    for mark in &manifest.affected_instruments {
                        warnings.push(format!(
                            "Linked portfolio mark {}: {} ({}).",
                            mark.status, mark.ticker, mark.detail
                        ));
                    }
                    if let (Some(p_date), Some(f_date)) = (
                        manifest.effective_pricing_date.as_deref(),
                        manifest.effective_fx_date.as_deref(),
                    ) {
                        if p_date != f_date {
                            warnings.push(format!(
                                "Linked portfolio '{}' used pricing close {p_date} with FX close {f_date} (holdings_basis: {}).",
                                val.scope_label, manifest.holdings_basis
                            ));
                        }
                    }
                }
                for vp in val.positions {
                    let kind = map_asset_class_to_kind(vp.asset_class);
                    let basis = if (vp.unit_multiplier - 0.0001).abs() < 1e-6
                        || (vp.unit_multiplier - 10_000.0).abs() < 1.0
                    {
                        QuoteBasis::Per10000Units
                    } else if vp.current_price_local.is_none() && vp.local_market_value.is_some() {
                        QuoteBasis::ValueOnly
                    } else if matches!(vp.asset_class, AssetClass::Cash | AssetClass::BankDeposit) {
                        QuoteBasis::FaceValue
                    } else {
                        QuoteBasis::PerUnit
                    };
                    let units = if vp.quantity.abs() > 1e-12 {
                        Some(vp.quantity)
                    } else {
                        None
                    };
                    let unit_price = vp.current_price_local;
                    let reported = vp.local_market_value;
                    let ticker_opt = if vp.ticker.trim().is_empty() {
                        None
                    } else {
                        Some(vp.ticker)
                    };
                    let is_locked = matches!(
                        vp.liquidity_tier,
                        LiquidityTier::Restricted | LiquidityTier::Retirement
                    );
                    let risk_modeled = vp.risk_coverage_status
                        != nami_core::wealth::RiskCoverageStatus::Unmodeled
                        && !matches!(
                            kind,
                            WealthAccountKind::BankCash
                                | WealthAccountKind::BrokerageCash
                                | WealthAccountKind::Pension
                                | WealthAccountKind::RestrictedSavings
                                | WealthAccountKind::ManualAsset
                        );
                    let valuation_as_of = vp
                        .valuation_date
                        .as_deref()
                        .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
                        .or_else(|| NaiveDate::parse_from_str(&val.as_of_date, "%Y-%m-%d").ok());
                    items.push(LinkedPortfolioItem {
                        portfolio_id: vp.portfolio_id,
                        position_id: vp.position_id,
                        name: vp.instrument_name,
                        ticker: ticker_opt,
                        account_kind: kind,
                        entity_scope: EntityScope::Household,
                        member_label: vp.owner_label,
                        currency: vp.original_currency,
                        is_liability: vp.is_liability,
                        units,
                        quote_basis: basis,
                        unit_price,
                        reported_value: reported,
                        liquidity_tier: map_liquidity_tier(vp.liquidity_tier),
                        risk_modeled,
                        valuation_as_of,
                        source_system: "linked_portfolio".to_string(),
                        lot_key: None,
                        tax_wrapper: vp.tax_wrapper,
                        locked: is_locked,
                        tags: vp.tags,
                    });
                }
            }
            Err(err) => {
                warnings.push(format!(
                    "Linked portfolio selector degraded ({}): {}",
                    err.status.as_u16(),
                    err.body
                        .get("detail")
                        .and_then(Value::as_str)
                        .unwrap_or("valuation unavailable")
                ));
            }
        }
    }

    (items, warnings)
}

// ============================================================================
// Collection Loaders & CRUD Helpers
// ============================================================================

async fn load_accounts(
    state: &AppState,
    scope: &PrincipalScope,
) -> Result<Vec<WealthAccountRecord>, ApiError> {
    let docs = state
        .store
        .pw_list_docs(
            PersonalWealthCollection::Accounts,
            &scope.owner_id,
            &scope.household_id,
            2_000,
        )
        .await
        .map_err(map_store_error)?;
    let mut out = Vec::with_capacity(docs.len());
    for d in docs {
        let mut rec: WealthAccountRecord = serde_json::from_value(d.payload)
            .map_err(|e| ApiError::internal(format!("Corrupt account '{}': {e}", d.doc_id)))?;
        rec.revision = d.revision;
        out.push(rec);
    }
    Ok(out)
}

async fn load_snapshots(
    state: &AppState,
    scope: &PrincipalScope,
) -> Result<Vec<WealthSnapshotRecord>, ApiError> {
    let docs = state
        .store
        .pw_list_docs(
            PersonalWealthCollection::Snapshots,
            &scope.owner_id,
            &scope.household_id,
            2_000,
        )
        .await
        .map_err(map_store_error)?;
    let mut out = Vec::with_capacity(docs.len());
    for d in docs {
        let mut rec: WealthSnapshotRecord = serde_json::from_value(d.payload)
            .map_err(|e| ApiError::internal(format!("Corrupt snapshot '{}': {e}", d.doc_id)))?;
        rec.revision = d.revision;
        out.push(rec);
    }
    Ok(out)
}

async fn load_cashflow_bundle(
    state: &AppState,
    scope: &PrincipalScope,
) -> Result<
    (
        Vec<CashflowEntryRecord>,
        Vec<RecurringCommitmentRecord>,
        Vec<CashflowRuleRecord>,
        Vec<ReservePolicyRecord>,
    ),
    ApiError,
> {
    let docs = state
        .store
        .pw_list_docs(
            PersonalWealthCollection::Cashflows,
            &scope.owner_id,
            &scope.household_id,
            2_000,
        )
        .await
        .map_err(map_store_error)?;
    let mut entries = Vec::new();
    let mut commitments = Vec::new();
    let mut rules = Vec::new();
    let mut reserves = Vec::new();
    for d in docs {
        let item: CashflowCollectionItem = serde_json::from_value(d.payload).map_err(|e| {
            ApiError::internal(format!("Corrupt cashflow record '{}': {e}", d.doc_id))
        })?;
        match item {
            CashflowCollectionItem::Entry(mut e) => {
                e.revision = d.revision;
                entries.push(e);
            }
            CashflowCollectionItem::Commitment(mut c) => {
                c.revision = d.revision;
                commitments.push(c);
            }
            CashflowCollectionItem::Rule(mut r) => {
                r.revision = d.revision;
                rules.push(r);
            }
            CashflowCollectionItem::Reserve(mut res) => {
                res.revision = d.revision;
                reserves.push(res);
            }
        }
    }
    Ok((entries, commitments, rules, reserves))
}

async fn load_goals(
    state: &AppState,
    scope: &PrincipalScope,
) -> Result<Vec<FinancialGoalRecord>, ApiError> {
    let docs = state
        .store
        .pw_list_docs(
            PersonalWealthCollection::Goals,
            &scope.owner_id,
            &scope.household_id,
            500,
        )
        .await
        .map_err(map_store_error)?;
    let mut out = Vec::with_capacity(docs.len());
    for d in docs {
        let mut rec: FinancialGoalRecord = serde_json::from_value(d.payload)
            .map_err(|e| ApiError::internal(format!("Corrupt goal '{}': {e}", d.doc_id)))?;
        rec.revision = d.revision;
        out.push(rec);
    }
    Ok(out)
}

async fn load_plans(
    state: &AppState,
    scope: &PrincipalScope,
) -> Result<Vec<WealthPlanRecord>, ApiError> {
    let docs = state
        .store
        .pw_list_docs(
            PersonalWealthCollection::Plans,
            &scope.owner_id,
            &scope.household_id,
            500,
        )
        .await
        .map_err(map_store_error)?;
    let mut out = Vec::with_capacity(docs.len());
    for d in docs {
        let mut rec: WealthPlanRecord = serde_json::from_value(d.payload)
            .map_err(|e| ApiError::internal(format!("Corrupt plan '{}': {e}", d.doc_id)))?;
        rec.revision = d.revision;
        out.push(rec);
    }
    Ok(out)
}

async fn load_runs(
    state: &AppState,
    scope: &PrincipalScope,
    limit: usize,
) -> Result<Vec<WealthRunRecord>, ApiError> {
    let docs = state
        .store
        .pw_list_docs(
            PersonalWealthCollection::Runs,
            &scope.owner_id,
            &scope.household_id,
            limit.clamp(1, 200),
        )
        .await
        .map_err(map_store_error)?;
    let mut out = Vec::with_capacity(docs.len());
    for d in docs {
        let mut rec: WealthRunRecord = serde_json::from_value(d.payload)
            .map_err(|e| ApiError::internal(format!("Corrupt run '{}': {e}", d.doc_id)))?;
        rec.revision = d.revision;
        out.push(rec);
    }
    Ok(out)
}

// ============================================================================
// Account CRUD & Lifecycle
// ============================================================================

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertAccountInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub institution_label: Option<String>,
    #[serde(default)]
    pub account_kind: WealthAccountKind,
    #[serde(default)]
    pub entity_scope: EntityScope,
    #[serde(default)]
    pub member_label: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub is_liability: Option<bool>,
    #[serde(default)]
    pub is_future_commitment: Option<bool>,
    #[serde(default)]
    pub units: Option<f64>,
    #[serde(default)]
    pub quote_basis: Option<QuoteBasis>,
    #[serde(default)]
    pub unit_price: Option<f64>,
    #[serde(default)]
    pub reported_value: Option<f64>,
    #[serde(default)]
    pub ticker: Option<String>,
    #[serde(default)]
    pub valuation_source: Option<String>,
    #[serde(default)]
    pub valuation_as_of: Option<NaiveDate>,
    #[serde(default)]
    pub liquidity_tier: Option<WealthLiquidityTier>,
    #[serde(default)]
    pub available_from_date: Option<NaiveDate>,
    #[serde(default)]
    pub maturity_date: Option<NaiveDate>,
    #[serde(default)]
    pub restrictions: Vec<String>,
    #[serde(default)]
    pub tax_wrapper: Option<String>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub risk_modeled: Option<bool>,
    #[serde(default)]
    pub mortgage_terms: Option<nami_core::personal_wealth::MortgageTerms>,
    #[serde(default)]
    pub source_lineage: Option<SourceLineage>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

pub async fn list_accounts(
    state: &AppState,
    scope: &PrincipalScope,
    include_archived: bool,
) -> Result<Vec<WealthAccountRecord>, ApiError> {
    let mut items = load_accounts(state, scope).await?;
    if !include_archived {
        items.retain(|a| !a.archived);
    }
    Ok(items)
}

pub async fn get_account(
    state: &AppState,
    scope: &PrincipalScope,
    account_id: &str,
) -> Result<WealthAccountRecord, ApiError> {
    let doc = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Accounts,
            account_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Account '{account_id}' not found.")))?;
    let mut rec: WealthAccountRecord = serde_json::from_value(doc.payload)
        .map_err(|e| ApiError::internal(format!("Corrupt account record: {e}")))?;
    rec.revision = doc.revision;
    Ok(rec)
}

pub async fn upsert_account(
    state: &AppState,
    scope: &PrincipalScope,
    input: &UpsertAccountInput,
    ctx: Option<&RequestContext>,
) -> Result<WealthAccountRecord, ApiError> {
    let clean_name = sanitize_text(&input.name, "name")?;
    if clean_name.is_empty() {
        return Err(ApiError::unprocessable("Account name cannot be empty."));
    }
    let currency = normalize_currency(input.currency.as_deref().unwrap_or("JPY"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;

    let account_id = match input
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            id.to_string()
        }
        None => new_pw_id("pwa"),
    };

    let existing = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Accounts,
            &account_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?;
    let now = Utc::now();
    let created_at = existing.as_ref().map(|d| d.created_at).unwrap_or(now);

    let is_liab = input
        .is_liability
        .unwrap_or_else(|| input.account_kind.is_default_liability());
    let is_future = input
        .is_future_commitment
        .unwrap_or_else(|| input.account_kind.is_future_commitment());
    let quote_basis = input
        .quote_basis
        .unwrap_or_else(|| input.account_kind.default_quote_basis());
    let liquidity_tier = input
        .liquidity_tier
        .unwrap_or_else(|| input.account_kind.default_liquidity());
    let risk_modeled = input.risk_modeled.unwrap_or(matches!(
        input.account_kind,
        WealthAccountKind::Equity
            | WealthAccountKind::BrokerageInvestment
            | WealthAccountKind::MutualFundPer10k
            | WealthAccountKind::DigitalAsset
    ));

    // Align liability sign ONCE on ingest while preserving positive amount owed
    let normalized_reported = input
        .reported_value
        .map(|v| if is_liab { v.abs() } else { v });

    let mut rec = WealthAccountRecord {
        account_id: account_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        name: clean_name,
        institution_label: input.institution_label.clone(),
        account_kind: input.account_kind,
        entity_scope: input.entity_scope,
        member_label: input.member_label.clone(),
        currency,
        is_liability: is_liab,
        is_future_commitment: is_future,
        units: input.units,
        quote_basis,
        unit_price: input.unit_price,
        reported_value: normalized_reported,
        ticker: input
            .ticker
            .as_deref()
            .map(|t| t.trim().to_ascii_uppercase())
            .filter(|t| !t.is_empty()),
        valuation_source: input
            .valuation_source
            .clone()
            .unwrap_or_else(|| "manual".to_string()),
        valuation_as_of: input.valuation_as_of,
        liquidity_tier,
        available_from_date: input.available_from_date,
        maturity_date: input.maturity_date,
        restrictions: input.restrictions.clone(),
        tax_wrapper: input.tax_wrapper.clone(),
        locked: input.locked,
        risk_modeled,
        mortgage_terms: input.mortgage_terms.clone(),
        source_lineage: input
            .source_lineage
            .clone()
            .unwrap_or_else(|| SourceLineage {
                source_system: "manual".to_string(),
                external_account_key: Some(account_id.clone()),
                ..Default::default()
            }),
        tags: input.tags.clone(),
        notes: input.notes.clone(),
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at,
        updated_at: now,
    };

    let val = serde_json::to_value(&rec)
        .map_err(|e| ApiError::internal(format!("Failed to serialize account: {e}")))?;
    let rev = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Accounts,
            &account_id,
            &scope.owner_id,
            &scope.household_id,
            input.expected_revision,
            &val,
        )
        .await
        .map_err(map_store_error)?;
    rec.revision = rev;
    bump_household_revision(state, scope).await?;
    state
        .audit(
            "personal_wealth.account.upsert",
            "pw_account",
            Some(account_id),
            ctx,
        )
        .await;
    Ok(rec)
}

pub async fn set_account_archived(
    state: &AppState,
    scope: &PrincipalScope,
    account_id: &str,
    archived: bool,
    expected_revision: Option<u64>,
    ctx: Option<&RequestContext>,
) -> Result<WealthAccountRecord, ApiError> {
    let mut rec = get_account(state, scope, account_id).await?;
    rec.archived = archived;
    rec.updated_at = Utc::now();
    let val = serde_json::to_value(&rec)
        .map_err(|e| ApiError::internal(format!("Failed to serialize account: {e}")))?;
    let rev = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Accounts,
            account_id,
            &scope.owner_id,
            &scope.household_id,
            expected_revision,
            &val,
        )
        .await
        .map_err(map_store_error)?;
    rec.revision = rev;
    bump_household_revision(state, scope).await?;
    state
        .audit(
            if archived {
                "personal_wealth.account.archive"
            } else {
                "personal_wealth.account.restore"
            },
            "pw_account",
            Some(account_id.to_string()),
            ctx,
        )
        .await;
    Ok(rec)
}

pub async fn delete_account(
    state: &AppState,
    scope: &PrincipalScope,
    account_id: &str,
    confirm: bool,
    expected_revision: Option<u64>,
    ctx: Option<&RequestContext>,
) -> Result<bool, ApiError> {
    if !confirm {
        return Err(ApiError::unprocessable(
            "Permanent deletion requires explicit confirm=true.",
        ));
    }
    let deleted = state
        .store
        .pw_delete_doc(
            PersonalWealthCollection::Accounts,
            account_id,
            &scope.owner_id,
            &scope.household_id,
            expected_revision,
        )
        .await
        .map_err(map_store_error)?;
    if deleted {
        bump_household_revision(state, scope).await?;
        state
            .audit(
                "personal_wealth.account.delete",
                "pw_account",
                Some(account_id.to_string()),
                ctx,
            )
            .await;
    }
    Ok(deleted)
}

async fn bump_household_revision(
    state: &AppState,
    scope: &PrincipalScope,
) -> Result<u64, ApiError> {
    let mut cfg = load_household_config(state, scope).await?;
    cfg.updated_at = Utc::now();
    let val = serde_json::to_value(&cfg)
        .map_err(|e| ApiError::internal(format!("Failed to serialize household: {e}")))?;
    state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Households,
            &scope.household_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &val,
        )
        .await
        .map_err(map_store_error)
}

// ============================================================================
// Snapshots CRUD
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSnapshotInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    pub as_of_date: NaiveDate,
    #[serde(default)]
    pub holdings_as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub source_kind: ImportSourceKind,
    #[serde(default)]
    pub data_shape: ImportDataShape,
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub snapshot_scope: SnapshotScope,
    #[serde(default)]
    pub items: Vec<SnapshotItem>,
    #[serde(default)]
    pub control_totals: Vec<ControlTotalEntry>,
    #[serde(default)]
    pub fx_rates_per_usd: IndexMap<String, f64>,
    #[serde(default)]
    pub replaces_snapshot_id: Option<String>,
}

pub async fn list_snapshots(
    state: &AppState,
    scope: &PrincipalScope,
    include_archived: bool,
) -> Result<Vec<WealthSnapshotRecord>, ApiError> {
    let mut snaps = load_snapshots(state, scope).await?;
    if !include_archived {
        snaps.retain(|s| !s.archived);
    }
    snaps.sort_by_key(|s| std::cmp::Reverse(s.as_of_date));
    Ok(snaps)
}

pub async fn create_snapshot(
    state: &AppState,
    scope: &PrincipalScope,
    input: &CreateSnapshotInput,
    ctx: Option<&RequestContext>,
) -> Result<WealthSnapshotRecord, ApiError> {
    let snap_id = match input
        .snapshot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            id.to_string()
        }
        None => new_pw_id("pwsnap"),
    };
    let now = Utc::now();
    let mut rec = WealthSnapshotRecord {
        snapshot_id: snap_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        as_of_date: input.as_of_date,
        holdings_as_of_date: input.holdings_as_of_date,
        source_kind: input.source_kind,
        data_shape: input.data_shape,
        source_label: sanitize_text(&input.source_label, "source_label")?,
        snapshot_scope: input.snapshot_scope,
        items: input.items.clone(),
        control_totals: input.control_totals.clone(),
        fx_rates_per_usd: input.fx_rates_per_usd.clone(),
        input_digest: None,
        replaces_snapshot_id: input.replaces_snapshot_id.clone(),
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    let val = serde_json::to_value(&rec)
        .map_err(|e| ApiError::internal(format!("Failed to serialize snapshot: {e}")))?;
    let rev = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Snapshots,
            &snap_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &val,
        )
        .await
        .map_err(map_store_error)?;
    rec.revision = rev;
    bump_household_revision(state, scope).await?;
    state
        .audit(
            "personal_wealth.snapshot.create",
            "pw_snapshot",
            Some(snap_id),
            ctx,
        )
        .await;
    Ok(rec)
}

pub async fn set_snapshot_archived(
    state: &AppState,
    scope: &PrincipalScope,
    snapshot_id: &str,
    archived: bool,
    ctx: Option<&RequestContext>,
) -> Result<WealthSnapshotRecord, ApiError> {
    let doc = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Snapshots,
            snapshot_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Snapshot '{snapshot_id}' not found.")))?;
    let mut rec: WealthSnapshotRecord = serde_json::from_value(doc.payload)
        .map_err(|e| ApiError::internal(format!("Corrupt snapshot: {e}")))?;
    rec.archived = archived;
    rec.updated_at = Utc::now();
    let val = serde_json::to_value(&rec)
        .map_err(|e| ApiError::internal(format!("Serialize snapshot: {e}")))?;
    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Snapshots,
            snapshot_id,
            &scope.owner_id,
            &scope.household_id,
            Some(doc.revision),
            &val,
        )
        .await
        .map_err(map_store_error)?;
    bump_household_revision(state, scope).await?;
    state
        .audit(
            if archived {
                "personal_wealth.snapshot.archive"
            } else {
                "personal_wealth.snapshot.restore"
            },
            "pw_snapshot",
            Some(snapshot_id.to_string()),
            ctx,
        )
        .await;
    Ok(rec)
}

pub async fn delete_snapshot(
    state: &AppState,
    scope: &PrincipalScope,
    snapshot_id: &str,
    confirm: bool,
    ctx: Option<&RequestContext>,
) -> Result<bool, ApiError> {
    if !confirm {
        return Err(ApiError::unprocessable(
            "Deleting a snapshot requires confirm=true.",
        ));
    }
    let deleted = state
        .store
        .pw_delete_doc(
            PersonalWealthCollection::Snapshots,
            snapshot_id,
            &scope.owner_id,
            &scope.household_id,
            None,
        )
        .await
        .map_err(map_store_error)?;
    if deleted {
        bump_household_revision(state, scope).await?;
        state
            .audit(
                "personal_wealth.snapshot.delete",
                "pw_snapshot",
                Some(snapshot_id.to_string()),
                ctx,
            )
            .await;
    }
    Ok(deleted)
}

// ============================================================================
// Import Preview, Multi-Shape Parser, Atomic Idempotent Apply & Revert
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportPreviewInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub source_kind: ImportSourceKind,
    #[serde(default)]
    pub data_shape: ImportDataShape,
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub default_currency: Option<String>,
    #[serde(default)]
    pub balance_as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub holdings_as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub period_start: Option<NaiveDate>,
    #[serde(default)]
    pub period_end: Option<NaiveDate>,
    #[serde(default)]
    pub raw_text: Option<String>,
    #[serde(default)]
    pub structured_rows: Option<Vec<Value>>,
    #[serde(default)]
    pub allow_removals_proposal: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportApplyInput {
    #[serde(default)]
    pub household_id: Option<String>,
    pub preview_id: String,
    pub confirm_apply: bool,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub expected_input_digest: Option<String>,
    #[serde(default)]
    pub allow_removals: bool,
    #[serde(default)]
    pub confirm_removals: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportApplyResponse {
    pub applied: bool,
    pub idempotent_replay: bool,
    pub preview_id: String,
    pub audit_id: String,
    pub writes_performed: usize,
    pub removals_performed: usize,
    pub new_household_revision: u64,
    pub summary: String,
}

fn split_delimited_line(line: &str, delim: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            if in_quotes && chars.peek() == Some(&'"') {
                cur.push('"');
                chars.next();
            } else {
                in_quotes = !in_quotes;
            }
        } else if ch == delim && !in_quotes {
            fields.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    fields.push(cur.trim().to_string());
    fields
}

fn parse_number_cell(raw: &str) -> Option<f64> {
    let cleaned: String = raw
        .trim()
        .replace([',', '¥', '$', '€', '£', ' '], "")
        .replace("SGD", "")
        .replace("HKD", "")
        .replace("JPY", "")
        .replace("USD", "");
    if cleaned.is_empty() || cleaned == "-" || cleaned.eq_ignore_ascii_case("n/a") {
        return None;
    }
    cleaned.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn looks_like_aggregate_label(label: &str) -> bool {
    let low = label.trim().to_ascii_lowercase();
    low.contains("total")
        || low.contains("subtotal")
        || low.contains("consolidated")
        || low.contains("aggregate")
        || label.contains("合計")
        || label.contains("小計")
        || label.contains("総資産")
}

fn infer_account_kind_from_category(cat: &str, reported: Option<f64>) -> WealthAccountKind {
    let low = cat.to_ascii_lowercase();
    if low.contains("card") || cat.contains("カード") {
        WealthAccountKind::CreditCard
    } else if low.contains("mortgage") || low.contains("loan") || cat.contains("ローン") {
        WealthAccountKind::Mortgage
    } else if low.contains("pension")
        || low.contains("ideco")
        || low.contains("dc")
        || cat.contains("年金")
    {
        WealthAccountKind::Pension
    } else if low.contains("property") || low.contains("real estate") || cat.contains("不動産") {
        WealthAccountKind::Property
    } else if low.contains("crypto") || low.contains("digital") || cat.contains("暗号") {
        WealthAccountKind::DigitalAsset
    } else if low.contains("mmf") || low.contains("money market") {
        WealthAccountKind::ForeignMmf
    } else if low.contains("mutual") || low.contains("trust") || cat.contains("投資信託") {
        WealthAccountKind::MutualFundPer10k
    } else if low.contains("equity")
        || low.contains("stock")
        || low.contains("etf")
        || cat.contains("株式")
    {
        WealthAccountKind::Equity
    } else if low.contains("commitment") || low.contains("future") {
        WealthAccountKind::FutureCommitment
    } else if low.contains("brokerage") || cat.contains("証券") {
        WealthAccountKind::BrokerageInvestment
    } else if low.contains("bank")
        || low.contains("cash")
        || low.contains("deposit")
        || cat.contains("預金")
    {
        WealthAccountKind::BankCash
    } else if reported.is_some_and(|v| v < 0.0) {
        WealthAccountKind::ManualLiability
    } else {
        WealthAccountKind::ManualAsset
    }
}

fn infer_cashflow_kind(raw_kind: &str, cat: &str, amount_signed: f64) -> CashflowKind {
    let low = format!(
        "{} {}",
        raw_kind.to_ascii_lowercase(),
        cat.to_ascii_lowercase()
    );
    if low.contains("card_settlement")
        || low.contains("card settlement")
        || low.contains("card_repayment")
    {
        CashflowKind::CardSettlement
    } else if low.contains("card_purchase") || low.contains("card purchase") {
        CashflowKind::CardPurchase
    } else if low.contains("internal_transfer") || low.contains("transfer") || cat.contains("振替")
    {
        CashflowKind::InternalTransfer
    } else if low.contains("owner_distribution") || low.contains("distribution") {
        CashflowKind::OwnerDistribution
    } else if low.contains("gross_business_revenue")
        || low.contains("revenue")
        || low.contains("sales")
    {
        CashflowKind::GrossBusinessRevenue
    } else if low.contains("business_tax") {
        CashflowKind::BusinessTax
    } else if low.contains("business_expense") {
        CashflowKind::BusinessExpense
    } else if low.contains("loan_interest")
        || low.contains("mortgage_interest")
        || low.contains("interest")
    {
        CashflowKind::LoanInterest
    } else if low.contains("loan_principal") || low.contains("principal") {
        CashflowKind::LoanPrincipal
    } else if low.contains("reimbursement") || low.contains("refund") {
        CashflowKind::Reimbursement
    } else if low.contains("exceptional") || low.contains("one_off") {
        CashflowKind::ExceptionalCost
    } else if low.contains("income")
        || low.contains("salary")
        || low.contains("take_home")
        || amount_signed > 0.0 && raw_kind.is_empty() && low.contains("payroll")
    {
        CashflowKind::TakeHomeIncome
    } else if low.contains("tax") {
        CashflowKind::TaxPayment
    } else if low.contains("fee") {
        CashflowKind::Fee
    } else {
        CashflowKind::Expense
    }
}

fn rows_from_input(
    input: &ImportPreviewInput,
) -> Result<(Vec<IndexMap<String, String>>, String), ApiError> {
    if let Some(ref raw) = input.raw_text {
        if raw.len() > MAX_IMPORT_BYTES {
            return Err(ApiError::too_large(format!(
                "Import payload exceeds maximum size of {} bytes.",
                MAX_IMPORT_BYTES
            )));
        }
        let cleaned = raw.trim_start_matches('\u{feff}').trim();
        if cleaned.is_empty() {
            return Err(ApiError::unprocessable("Import raw_text cannot be empty."));
        }
        // Try structured JSON first if it starts with '[' or '{'
        if cleaned.starts_with('[') || cleaned.starts_with('{') {
            let parsed: Value = serde_json::from_str(cleaned)
                .map_err(|e| ApiError::unprocessable(format!("Invalid import JSON: {e}")))?;
            let arr = match parsed {
                Value::Array(a) => a,
                Value::Object(ref m) => m
                    .get("rows")
                    .or_else(|| m.get("items"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_else(|| vec![parsed.clone()]),
                _ => {
                    return Err(ApiError::unprocessable(
                        "JSON import must be an array of row objects or an object with 'rows'.",
                    ));
                }
            };
            return normalize_json_rows(&arr);
        }

        let lines: Vec<&str> = cleaned
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.len() < 2 {
            return Err(ApiError::unprocessable(
                "CSV/TSV import requires a header row and at least one data row.",
            ));
        }
        if lines.len() - 1 > MAX_IMPORT_ROWS {
            return Err(ApiError::too_large(format!(
                "Import exceeds maximum row limit of {MAX_IMPORT_ROWS}."
            )));
        }
        let delim = if input.source_kind == ImportSourceKind::Tsv || lines[0].contains('\t') {
            '\t'
        } else {
            ','
        };
        let headers: Vec<String> = split_delimited_line(lines[0], delim)
            .into_iter()
            .map(|h| h.trim().to_ascii_lowercase().replace([' ', '-'], "_"))
            .collect();
        let mut out = Vec::with_capacity(lines.len() - 1);
        let mut canon_lines = Vec::with_capacity(lines.len());
        canon_lines.push(headers.join("|"));
        for line in &lines[1..] {
            let cols = split_delimited_line(line, delim);
            let mut map = IndexMap::new();
            let mut row_canon = Vec::with_capacity(headers.len());
            for (i, h) in headers.iter().enumerate() {
                let val = cols.get(i).cloned().unwrap_or_default();
                if val.chars().count() > MAX_TEXT_FIELD_CHARS {
                    return Err(ApiError::unprocessable(format!(
                        "Cell in column '{h}' exceeds {MAX_TEXT_FIELD_CHARS} characters."
                    )));
                }
                row_canon.push(val.clone());
                map.insert(h.clone(), val);
            }
            canon_lines.push(row_canon.join("|"));
            out.push(map);
        }
        let digest = sha256_hex(canon_lines.join("\n").as_bytes());
        return Ok((out, digest));
    }

    if let Some(ref rows) = input.structured_rows {
        if rows.len() > MAX_IMPORT_ROWS {
            return Err(ApiError::too_large(format!(
                "Import exceeds maximum row limit of {MAX_IMPORT_ROWS}."
            )));
        }
        return normalize_json_rows(rows);
    }

    Err(ApiError::unprocessable(
        "Provide either raw_text (CSV/TSV/JSON) or structured_rows for import preview.",
    ))
}

fn normalize_json_rows(
    rows: &[Value],
) -> Result<(Vec<IndexMap<String, String>>, String), ApiError> {
    if rows.is_empty() {
        return Err(ApiError::unprocessable("Import rows cannot be empty."));
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut canon = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(obj) = row.as_object() else {
            return Err(ApiError::unprocessable(
                "Every import row must be a JSON object.",
            ));
        };
        let mut map = IndexMap::new();
        let mut keys: Vec<&String> = obj.keys().collect();
        keys.sort();
        let mut parts = Vec::with_capacity(keys.len());
        for k in keys {
            let norm_k = k.trim().to_ascii_lowercase().replace([' ', '-'], "_");
            let v_str = match &obj[k] {
                Value::Null => String::new(),
                Value::String(s) => s.trim().to_string(),
                other => other.to_string(),
            };
            if v_str.chars().count() > MAX_TEXT_FIELD_CHARS {
                return Err(ApiError::unprocessable(format!(
                    "Field '{norm_k}' exceeds {MAX_TEXT_FIELD_CHARS} characters."
                )));
            }
            parts.push(format!("{norm_k}={v_str}"));
            map.insert(norm_k, v_str);
        }
        canon.push(parts.join("|"));
        out.push(map);
    }
    let digest = sha256_hex(canon.join("\n").as_bytes());
    Ok((out, digest))
}

fn first_col<'a>(row: &'a IndexMap<String, String>, names: &[&str]) -> Option<&'a str> {
    for n in names {
        if let Some(v) = row.get(*n).map(String::as_str).filter(|s| !s.is_empty()) {
            return Some(v);
        }
    }
    None
}

/// Preview an import across all 6 data shapes without writing any accounts, snapshots, or cashflows.
pub async fn preview_import(
    state: &AppState,
    scope: &PrincipalScope,
    input: &ImportPreviewInput,
    ctx: Option<&RequestContext>,
) -> Result<ImportPreviewRecord, ApiError> {
    let household = load_household_config(state, scope).await?;
    let existing_accounts = load_accounts(state, scope).await?;
    let (existing_cfs, _, rules, _) = load_cashflow_bundle(state, scope).await?;
    let prior_imports = state
        .store
        .pw_list_docs(
            PersonalWealthCollection::Imports,
            &scope.owner_id,
            &scope.household_id,
            200,
        )
        .await
        .map_err(map_store_error)?;

    let (rows, normalized_digest) = rows_from_input(input)?;
    let default_ccy = normalize_currency(
        input
            .default_currency
            .as_deref()
            .unwrap_or(&household.base_reporting_currency),
    )
    .map_err(|e| ApiError::unprocessable(e.to_string()))?;

    let mut diff = ImportDiffSummary::default();
    let mut mapped_fields = IndexMap::new();
    let now = Utc::now();
    let as_of = input.balance_as_of_date.unwrap_or_else(latest_market_date);

    // Detect repeated identical file upload across prior applied imports
    let mut prior_file_match = false;
    for doc in &prior_imports {
        if let Ok(prev) = serde_json::from_value::<ImportPreviewRecord>(doc.payload.clone()) {
            if prev.status == ImportPreviewStatus::Applied
                && prev.normalized_input_digest == normalized_digest
            {
                prior_file_match = true;
                diff.warnings.push(format!(
                    "Repeated import detected: input digest matches previously applied preview '{}'. Existing records will remain unchanged rather than duplicated.",
                    prev.preview_id
                ));
                break;
            }
        }
    }

    if let (Some(bd), Some(hd)) = (input.balance_as_of_date, input.holdings_as_of_date) {
        if bd != hd {
            diff.warnings.push(format!(
                "Balance snapshot date ({bd}) differs from latest holdings date ({hd}); review reconciliation carefully before applying."
            ));
        }
    }
    if let (Some(ps), Some(pe)) = (input.period_start, input.period_end) {
        if (pe - ps).num_days() < 27 {
            diff.warnings.push(format!(
                "Partial period import ({ps} to {pe}): totals do not cover a full calendar month."
            ));
        }
    }

    let is_cashflow_shape = matches!(
        input.data_shape,
        ImportDataShape::MonthlyCategorySummary
            | ImportDataShape::DatedTransactions
            | ImportDataShape::BusinessSummary
    );

    let mut proposed_accounts: Vec<WealthAccountRecord> = Vec::new();
    let mut proposed_snapshot: Option<WealthSnapshotRecord> = None;
    let mut proposed_cashflows: Vec<CashflowEntryRecord> = Vec::new();
    let mut proposed_removal_ids: Vec<String> = Vec::new();
    let mut seen_account_keys: HashSet<String> = HashSet::new();

    if !is_cashflow_shape {
        mapped_fields.insert("account".into(), "name / external_account_key".into());
        mapped_fields.insert("balance_or_value".into(), "reported_value".into());
        mapped_fields.insert("currency".into(), "currency".into());

        // Compute before totals by currency and build stable lookup indexes
        let mut existing_by_key: HashMap<String, &WealthAccountRecord> = HashMap::new();
        let mut existing_by_name_ccy: HashMap<
            (String, String, bool),
            Option<&WealthAccountRecord>,
        > = HashMap::new();
        for a in existing_accounts.iter().filter(|a| !a.archived) {
            if let Some(nv) = a.native_valuation() {
                let sign = if a.effective_is_liability() {
                    -1.0
                } else {
                    1.0
                };
                *diff
                    .currency_before_totals
                    .entry(a.currency.clone())
                    .or_insert(0.0) += sign * nv;
            }
            let base_key = a
                .source_lineage
                .external_account_key
                .clone()
                .unwrap_or_else(|| a.account_id.clone());
            let full_existing_key = match &a.source_lineage.lot_key {
                Some(lk) if !lk.trim().is_empty() => format!("{base_key}::{lk}"),
                _ => base_key.clone(),
            };
            existing_by_key.insert(full_existing_key, a);
            existing_by_key.insert(a.account_id.clone(), a);
            if a.source_lineage
                .lot_key
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            {
                let nk = (
                    a.name.trim().to_ascii_lowercase(),
                    a.currency.to_ascii_uppercase(),
                    a.effective_is_liability(),
                );
                existing_by_name_ccy
                    .entry(nk)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(a));
            }
        }
        diff.currency_after_totals = diff.currency_before_totals.clone();

        let mut snap_items: Vec<SnapshotItem> = Vec::new();
        let mut control_totals: Vec<ControlTotalEntry> = Vec::new();
        let mut itemized_after_by_ccy: HashMap<String, f64> = HashMap::new();

        for (idx, row) in rows.iter().enumerate() {
            let row_no = idx + 2;
            let name = match first_col(row, &["account", "name", "holding", "asset", "security"]) {
                Some(n) => n.to_string(),
                None => {
                    diff.skipped_rows += 1;
                    diff.issues.push(ImportRowIssue {
                        row_number: row_no,
                        severity: "warning".into(),
                        code: "missing_name".into(),
                        message: "Row missing account/name column; skipped.".into(),
                    });
                    continue;
                }
            };
            let category = first_col(
                row,
                &["category", "account_kind", "kind", "asset_class", "type"],
            )
            .unwrap_or("");
            let ccy = first_col(row, &["currency", "ccy"])
                .and_then(|c| normalize_currency(c).ok())
                .unwrap_or_else(|| default_ccy.clone());
            let row_date = first_col(row, &["date", "as_of_date", "valuation_date"])
                .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
                .unwrap_or(as_of);

            let units =
                first_col(row, &["units", "quantity", "shares"]).and_then(parse_number_cell);
            let unit_price =
                first_col(row, &["unit_price", "price", "nav"]).and_then(parse_number_cell);
            let raw_val = first_col(
                row,
                &[
                    "balance",
                    "value",
                    "reported_value",
                    "market_value",
                    "amount",
                ],
            )
            .and_then(parse_number_cell);

            // Detect aggregate / control total row
            let is_agg = first_col(row, &["is_aggregate", "row_type"])
                .is_some_and(|v| v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("total"))
                || looks_like_aggregate_label(&name)
                || looks_like_aggregate_label(category);

            if is_agg {
                if let Some(v) = raw_val {
                    control_totals.push(ControlTotalEntry {
                        label: name.clone(),
                        category: category.to_string(),
                        reported_total: v,
                        currency: ccy.clone(),
                        as_of_date: Some(row_date),
                    });
                }
                diff.warnings.push(format!(
                    "Row {row_no} ('{name}') detected as aggregate/control total; used strictly for verification, never summed."
                ));
                continue;
            }

            let kind = infer_account_kind_from_category(category, raw_val);
            let quote_basis = if let Some(qb) = first_col(row, &["quote_basis", "basis"]) {
                if qb.contains("10000") || qb.contains("10k") {
                    QuoteBasis::Per10000Units
                } else if qb.contains("unit") {
                    QuoteBasis::PerUnit
                } else if qb.contains("face") {
                    QuoteBasis::FaceValue
                } else {
                    QuoteBasis::ValueOnly
                }
            } else if units.is_some() && unit_price.is_some() {
                if kind == WealthAccountKind::MutualFundPer10k {
                    QuoteBasis::Per10000Units
                } else {
                    QuoteBasis::PerUnit
                }
            } else {
                QuoteBasis::ValueOnly
            };
            let is_liab = kind.is_default_liability()
                || first_col(row, &["is_liability"])
                    .is_some_and(|v| v.eq_ignore_ascii_case("true"));
            let lot_key = first_col(row, &["lot_key", "lot"]).map(ToString::to_string);
            let ext_key = first_col(row, &["account_id", "external_key", "external_account_key"])
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    let slug: String = name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() {
                                c.to_ascii_lowercase()
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    format!("imp_{slug}_{}", ccy.to_ascii_lowercase())
                });
            let full_key = match &lot_key {
                Some(lk) => format!("{ext_key}::{lk}"),
                None => ext_key.clone(),
            };
            seen_account_keys.insert(ext_key.clone());

            let ticker = first_col(row, &["ticker", "symbol"]).map(|t| t.to_ascii_uppercase());
            let matched_existing: Option<&WealthAccountRecord> = existing_by_key
                .get(&full_key)
                .copied()
                .or_else(|| {
                    if lot_key.is_none() {
                        existing_by_key.get(&ext_key).copied()
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    if lot_key.is_none() {
                        existing_by_name_ccy
                            .get(&(name.trim().to_ascii_lowercase(), ccy.clone(), is_liab))
                            .and_then(|opt| *opt)
                    } else {
                        None
                    }
                });
            let mut acct = WealthAccountRecord {
                account_id: matched_existing
                    .map(|e| e.account_id.clone())
                    .unwrap_or_else(|| format!("pwa_{}", &sha256_hex(full_key.as_bytes())[..10])),
                owner_id: scope.owner_id.clone(),
                household_id: scope.household_id.clone(),
                name: name.clone(),
                institution_label: first_col(row, &["institution", "broker", "provider"])
                    .map(ToString::to_string),
                account_kind: kind,
                entity_scope: if input.data_shape == ImportDataShape::BusinessSummary {
                    EntityScope::Business
                } else {
                    EntityScope::Household
                },
                member_label: first_col(row, &["member", "owner_label"]).map(ToString::to_string),
                currency: ccy.clone(),
                is_liability: is_liab,
                is_future_commitment: kind.is_future_commitment(),
                units,
                quote_basis,
                unit_price,
                reported_value: raw_val.map(|v| if is_liab { v.abs() } else { v }),
                ticker: ticker.clone(),
                valuation_source: if input.source_label.is_empty() {
                    "import".to_string()
                } else {
                    input.source_label.clone()
                },
                valuation_as_of: Some(row_date),
                liquidity_tier: kind.default_liquidity(),
                available_from_date: None,
                maturity_date: None,
                restrictions: vec![],
                tax_wrapper: first_col(row, &["tax_wrapper", "wrapper"]).map(ToString::to_string),
                locked: false,
                risk_modeled: matches!(
                    kind,
                    WealthAccountKind::Equity
                        | WealthAccountKind::BrokerageInvestment
                        | WealthAccountKind::MutualFundPer10k
                        | WealthAccountKind::DigitalAsset
                ),
                mortgage_terms: None,
                source_lineage: SourceLineage {
                    source_system: if input.source_label.is_empty() {
                        "import".to_string()
                    } else {
                        input.source_label.clone()
                    },
                    external_account_key: Some(ext_key.clone()),
                    lot_key: lot_key.clone(),
                    ..Default::default()
                },
                tags: first_col(row, &["tags"])
                    .map(|s| {
                        s.split(';')
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                notes: None,
                archived: false,
                schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
                revision: 1,
                created_at: now,
                updated_at: now,
            };

            let new_val = acct.native_valuation().unwrap_or(0.0);
            let sign = if is_liab { -1.0 } else { 1.0 };
            *itemized_after_by_ccy.entry(ccy.clone()).or_insert(0.0) += sign * new_val;

            if let Some(prev) = matched_existing {
                if !prev.source_lineage.source_system.is_empty() {
                    acct.source_lineage.source_system = prev.source_lineage.source_system.clone();
                }
                let prev_val = prev.native_valuation().unwrap_or(0.0);
                let prev_sign = if prev.effective_is_liability() {
                    -1.0
                } else {
                    1.0
                };
                let delta = round_currency(sign * new_val - prev_sign * prev_val, &ccy);
                if prev.currency != ccy {
                    diff.conflicts.push(ImportConflict {
                        key: ext_key.clone(),
                        field: "currency".into(),
                        existing_value: prev.currency.clone(),
                        proposed_value: ccy.clone(),
                        reason: "Imported currency differs from existing account currency.".into(),
                    });
                }
                if delta.abs() <= 1e-6 && !prior_file_match {
                    diff.unchanged += 1;
                } else if prior_file_match && delta.abs() <= 1e-6 {
                    diff.duplicate_rows_detected += 1;
                    diff.unchanged += 1;
                } else {
                    diff.updates += 1;
                    *diff.currency_after_totals.entry(ccy.clone()).or_insert(0.0) += delta;
                }
                diff.account_deltas.push(ImportAccountDelta {
                    account_key: ext_key.clone(),
                    account_name: name.clone(),
                    currency: ccy.clone(),
                    before_value: round_currency(prev_sign * prev_val, &ccy),
                    after_value: round_currency(sign * new_val, &ccy),
                    delta_value: delta,
                    action: if delta.abs() <= 1e-6 {
                        "unchanged"
                    } else {
                        "update"
                    }
                    .into(),
                });
                acct.created_at = prev.created_at;
            } else {
                diff.additions += 1;
                *diff.currency_after_totals.entry(ccy.clone()).or_insert(0.0) += sign * new_val;
                diff.account_deltas.push(ImportAccountDelta {
                    account_key: ext_key.clone(),
                    account_name: name.clone(),
                    currency: ccy.clone(),
                    before_value: 0.0,
                    after_value: round_currency(sign * new_val, &ccy),
                    delta_value: round_currency(sign * new_val, &ccy),
                    action: "add".into(),
                });
            }

            snap_items.push(SnapshotItem {
                item_id: format!("si_{}_{}", idx, acct.account_id),
                account_id: Some(acct.account_id.clone()),
                name: acct.name.clone(),
                account_kind: acct.account_kind,
                entity_scope: acct.entity_scope,
                member_label: acct.member_label.clone(),
                currency: acct.currency.clone(),
                is_liability: acct.is_liability,
                is_future_commitment: acct.is_future_commitment,
                units: acct.units,
                quote_basis: acct.quote_basis,
                unit_price: acct.unit_price,
                reported_value: acct.reported_value,
                ticker: acct.ticker.clone(),
                liquidity_tier: Some(acct.liquidity_tier),
                risk_modeled: Some(acct.risk_modeled),
                source_lineage: acct.source_lineage.clone(),
                valuation_as_of: acct.valuation_as_of,
                tags: acct.tags.clone(),
            });
            proposed_accounts.push(acct);
        }

        // Control total checks
        for ct in &control_totals {
            let item_sum = *itemized_after_by_ccy.get(&ct.currency).unwrap_or(&0.0);
            let var = round_currency(ct.reported_total - item_sum, &ct.currency);
            diff.control_total_checks.push(ControlCheckVariance {
                label: ct.label.clone(),
                currency: ct.currency.clone(),
                control_total: round_currency(ct.reported_total, &ct.currency),
                itemized_total: round_currency(item_sum, &ct.currency),
                variance: var,
                status: if var.abs() <= 1.0 {
                    "matched"
                } else {
                    "variance"
                }
                .into(),
            });
        }

        // Only propose removals when explicitly requested (partial imports NEVER remove absent entries!)
        if input.allow_removals_proposal {
            for a in existing_accounts.iter().filter(|a| !a.archived) {
                let key = a
                    .source_lineage
                    .external_account_key
                    .as_deref()
                    .unwrap_or(&a.account_id);
                if !seen_account_keys.contains(key) {
                    proposed_removal_ids.push(a.account_id.clone());
                }
            }
            diff.proposed_removals = proposed_removal_ids.len();
        }

        proposed_snapshot = Some(WealthSnapshotRecord {
            snapshot_id: new_pw_id("pwsnap"),
            owner_id: scope.owner_id.clone(),
            household_id: scope.household_id.clone(),
            as_of_date: as_of,
            holdings_as_of_date: input.holdings_as_of_date,
            source_kind: input.source_kind,
            data_shape: input.data_shape,
            source_label: sanitize_text(&input.source_label, "source_label")?,
            snapshot_scope: if input.data_shape == ImportDataShape::LatestNamedHoldings {
                SnapshotScope::HoldingsLatest
            } else {
                SnapshotScope::AccountItemized
            },
            items: snap_items,
            control_totals,
            fx_rates_per_usd: IndexMap::new(),
            input_digest: Some(normalized_digest.clone()),
            replaces_snapshot_id: None,
            archived: false,
            schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
            revision: 1,
            created_at: now,
            updated_at: now,
        });
    } else {
        // Cashflow / monthly summary / business summary import
        mapped_fields.insert("date_or_month".into(), "date / period_month".into());
        mapped_fields.insert("category".into(), "category".into());
        mapped_fields.insert("amount".into(), "amount".into());

        let existing_dedup_keys: HashSet<String> = existing_cfs
            .iter()
            .filter(|c| !c.archived)
            .filter_map(|c| c.dedup_key.clone())
            .collect();
        let itemized_months: HashSet<String> = existing_cfs
            .iter()
            .filter(|c| !c.archived && !c.is_summary_row)
            .map(|c| {
                c.period_month
                    .clone()
                    .unwrap_or_else(|| c.date.format("%Y-%m").to_string())
            })
            .collect();

        let is_summary = input.data_shape == ImportDataShape::MonthlyCategorySummary;

        for (idx, row) in rows.iter().enumerate() {
            let row_no = idx + 2;
            let raw_amt =
                match first_col(row, &["amount", "value", "total"]).and_then(parse_number_cell) {
                    Some(v) => v,
                    None => {
                        diff.skipped_rows += 1;
                        diff.issues.push(ImportRowIssue {
                            row_number: row_no,
                            severity: "warning".into(),
                            code: "invalid_amount".into(),
                            message: "Row missing numeric amount; skipped.".into(),
                        });
                        continue;
                    }
                };
            let ccy = first_col(row, &["currency", "ccy"])
                .and_then(|c| normalize_currency(c).ok())
                .unwrap_or_else(|| default_ccy.clone());
            let (date, period_month) = if let Some(d_str) = first_col(row, &["date", "tx_date"]) {
                let parsed = NaiveDate::parse_from_str(d_str, "%Y-%m-%d").unwrap_or(as_of);
                (parsed, parsed.format("%Y-%m").to_string())
            } else if let Some(m_str) = first_col(row, &["month", "period_month", "period"]) {
                let d =
                    NaiveDate::parse_from_str(&format!("{m_str}-01"), "%Y-%m-%d").unwrap_or(as_of);
                (d, m_str.to_string())
            } else {
                (as_of, as_of.format("%Y-%m").to_string())
            };

            let category = first_col(row, &["category", "group"])
                .unwrap_or("Uncategorized")
                .to_string();
            let raw_kind = first_col(row, &["kind", "type", "direction"]).unwrap_or("");
            let desc = first_col(row, &["description", "memo", "note"]).map(ToString::to_string);
            let mut kind = infer_cashflow_kind(raw_kind, &category, raw_amt);
            let mut entity_scope = if input.data_shape == ImportDataShape::BusinessSummary {
                EntityScope::Business
            } else {
                EntityScope::Household
            };
            let mut essential = first_col(row, &["essential"])
                .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
            let mut final_cat = category.clone();

            // Apply user-defined classification rules automatically
            for rule in rules.iter().filter(|r| r.enabled) {
                let text_hit = !rule.match_substring.is_empty()
                    && desc
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&rule.match_substring.to_ascii_lowercase());
                let cat_hit = rule
                    .match_category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(&category));
                if text_hit || cat_hit {
                    if let Some(sc) = rule.assign_entity_scope {
                        entity_scope = sc;
                    }
                    if let Some(k) = rule.assign_kind {
                        kind = k;
                    }
                    if let Some(ref c) = rule.assign_category {
                        final_cat = c.clone();
                    }
                    if let Some(e) = rule.assign_essential {
                        essential = e;
                    }
                }
            }

            if is_summary && itemized_months.contains(&period_month) {
                diff.warnings.push(format!(
                    "Row {row_no}: monthly summary for {period_month} overlaps existing itemized transactions (will not be double-counted)."
                ));
            }

            // Dedup key preserves legitimate identical same-day purchases when row index/tx_id differs,
            // while catching exact file replays via normalized_digest + row index.
            let explicit_tx_id = first_col(row, &["tx_id", "transaction_id", "id"]);
            let dedup_key = match explicit_tx_id {
                Some(tid) => format!("txid::{tid}"),
                None => format!("file::{normalized_digest}::row::{idx}"),
            };
            if existing_dedup_keys.contains(&dedup_key) {
                diff.duplicate_rows_detected += 1;
                diff.unchanged += 1;
                continue;
            }

            let cf = CashflowEntryRecord {
                entry_id: new_pw_id("pwcf"),
                owner_id: scope.owner_id.clone(),
                household_id: scope.household_id.clone(),
                date,
                entity_scope,
                kind,
                amount: raw_amt.abs(),
                currency: ccy.clone(),
                account_id: first_col(row, &["account", "account_id"]).map(ToString::to_string),
                counterparty_account_id: first_col(
                    row,
                    &["counterparty", "counterparty_account_id"],
                )
                .map(ToString::to_string),
                category: final_cat,
                essential,
                description: desc,
                is_summary_row: is_summary,
                period_month: Some(period_month),
                fee_amount: first_col(row, &["fee", "fee_amount"])
                    .and_then(parse_number_cell)
                    .unwrap_or(0.0)
                    .abs(),
                fx_rate_at_tx: first_col(row, &["fx_rate"]).and_then(parse_number_cell),
                linked_expense_entry_id: None,
                splits: vec![],
                review_status: if raw_kind.is_empty() && category == "Uncategorized" {
                    ReviewStatus::NeedsReview
                } else {
                    ReviewStatus::Confirmed
                },
                dedup_key: Some(dedup_key),
                source_label: if input.source_label.is_empty() {
                    None
                } else {
                    Some(input.source_label.clone())
                },
                archived: false,
                schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
                revision: 1,
                created_at: now,
                updated_at: now,
            };
            diff.additions += 1;
            *diff.currency_after_totals.entry(ccy).or_insert(0.0) += raw_amt.abs();
            proposed_cashflows.push(cf);
        }
    }

    let preview_id = new_pw_id("pwimp");
    let preview = ImportPreviewRecord {
        preview_id: preview_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        source_kind: input.source_kind,
        data_shape: input.data_shape,
        source_label: sanitize_text(
            if input.source_label.is_empty() {
                "Statement import"
            } else {
                &input.source_label
            },
            "source_label",
        )?,
        destination_collection: if is_cashflow_shape {
            PersonalWealthCollection::Cashflows
        } else {
            PersonalWealthCollection::Accounts
        },
        period_start: input.period_start,
        period_end: input.period_end,
        balance_as_of_date: input.balance_as_of_date.or(Some(as_of)),
        holdings_as_of_date: input.holdings_as_of_date,
        freshness_label: format!("as_of_{as_of}"),
        granularity: if is_cashflow_shape {
            if input.data_shape == ImportDataShape::MonthlyCategorySummary {
                "monthly_category_summary".to_string()
            } else {
                "itemized_transactions".to_string()
            }
        } else {
            "account_or_holding_level".to_string()
        },
        mapped_fields,
        normalized_input_digest: normalized_digest,
        expected_household_revision: household.revision,
        expires_at: now + Duration::minutes(IMPORT_PREVIEW_TTL_MINUTES),
        status: ImportPreviewStatus::Pending,
        diff,
        proposed_accounts,
        proposed_snapshot,
        proposed_cashflows,
        proposed_removal_ids,
        applied_idempotency_key: None,
        applied_at: None,
        audit_record_id: None,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };

    let val = serde_json::to_value(&preview)
        .map_err(|e| ApiError::internal(format!("Serialize import preview: {e}")))?;
    state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Imports,
            &preview_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &val,
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "personal_wealth.import.preview",
            "pw_import",
            Some(preview_id),
            ctx,
        )
        .await;
    Ok(preview)
}

/// Apply an explicitly confirmed, unexpired import preview atomically and idempotently.
/// Concurrent duplicate apply submissions coalesce onto a single write.
pub async fn apply_import(
    state: &AppState,
    scope: &PrincipalScope,
    input: &ImportApplyInput,
    ctx: Option<&RequestContext>,
) -> Result<ImportApplyResponse, ApiError> {
    if !input.confirm_apply {
        return Err(ApiError::unprocessable(
            "Applying an import preview requires confirm_apply=true.",
        ));
    }
    validate_document_id(&input.preview_id).map_err(|e| ApiError::unprocessable(e.to_string()))?;

    // Serialize concurrent apply calls on the same preview
    let lock = import_apply_lock(state, scope, &input.preview_id);
    let _guard = lock.lock().await;

    let preview_doc = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Imports,
            &input.preview_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Import preview '{}' not found.", input.preview_id))
        })?;
    let mut preview: ImportPreviewRecord = serde_json::from_value(preview_doc.payload)
        .map_err(|e| ApiError::internal(format!("Corrupt import preview: {e}")))?;

    let idem_key = input
        .idempotency_key
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("apply_{}", preview.preview_id));

    // Idempotent replay check (including concurrent callers waiting on the preview lock!)
    if preview.status == ImportPreviewStatus::Applied {
        if preview.applied_idempotency_key.as_deref() == Some(idem_key.as_str()) {
            let hh = load_household_config(state, scope).await?;
            return Ok(ImportApplyResponse {
                applied: true,
                idempotent_replay: true,
                preview_id: preview.preview_id,
                audit_id: preview.audit_record_id.unwrap_or_default(),
                writes_performed: 0,
                removals_performed: 0,
                new_household_revision: hh.revision,
                summary: "Idempotent replay: preview was already applied once.".to_string(),
            });
        }
        return Err(ApiError::conflict(
            "Import preview was already applied under a different idempotency key.",
        ));
    }

    if Utc::now() > preview.expires_at {
        preview.status = ImportPreviewStatus::Expired;
        let _ = state
            .store
            .pw_upsert_doc(
                PersonalWealthCollection::Imports,
                &preview.preview_id,
                &scope.owner_id,
                &scope.household_id,
                None,
                &serde_json::to_value(&preview).unwrap_or(Value::Null),
            )
            .await;
        return Err(ApiError::gone(format!(
            "Import preview '{}' has expired; generate a fresh preview before applying.",
            preview.preview_id
        )));
    }

    if let Some(ref exp_digest) = input.expected_input_digest {
        if exp_digest.trim() != preview.normalized_input_digest {
            return Err(ApiError::conflict(
                "Input digest mismatch; preview does not match confirmed normalized input.",
            ));
        }
    }

    // Revalidate household revision fail-closed so stale previews are rejected
    let household = load_household_config(state, scope).await?;
    if household.revision != preview.expected_household_revision {
        return Err(ApiError::conflict(format!(
            "Stale import preview: household revision changed from {} to {}. Re-preview before applying.",
            preview.expected_household_revision, household.revision
        )));
    }

    if input.allow_removals && !input.confirm_removals {
        return Err(ApiError::unprocessable(
            "Removing absent entries requires both allow_removals=true and confirm_removals=true.",
        ));
    }

    // Capture pre-apply state for reversible audit trail (without retaining raw source files)
    let mut prior_docs: Vec<PersonalWealthStoredDoc> = Vec::new();
    let mut created_doc_refs: Vec<(PersonalWealthCollection, String)> = Vec::new();
    let mut writes_performed = 0_usize;
    let mut removals_performed = 0_usize;

    for acct in &preview.proposed_accounts {
        if let Some(prev) = state
            .store
            .pw_get_doc(
                PersonalWealthCollection::Accounts,
                &acct.account_id,
                &scope.owner_id,
                &scope.household_id,
            )
            .await
            .map_err(map_store_error)?
        {
            prior_docs.push(prev);
        } else {
            created_doc_refs.push((PersonalWealthCollection::Accounts, acct.account_id.clone()));
        }
        let val = serde_json::to_value(acct)
            .map_err(|e| ApiError::internal(format!("Serialize account: {e}")))?;
        state
            .store
            .pw_upsert_doc(
                PersonalWealthCollection::Accounts,
                &acct.account_id,
                &scope.owner_id,
                &scope.household_id,
                None,
                &val,
            )
            .await
            .map_err(map_store_error)?;
        writes_performed += 1;
    }

    if let Some(ref snap) = preview.proposed_snapshot {
        created_doc_refs.push((
            PersonalWealthCollection::Snapshots,
            snap.snapshot_id.clone(),
        ));
        let val = serde_json::to_value(snap)
            .map_err(|e| ApiError::internal(format!("Serialize snapshot: {e}")))?;
        state
            .store
            .pw_upsert_doc(
                PersonalWealthCollection::Snapshots,
                &snap.snapshot_id,
                &scope.owner_id,
                &scope.household_id,
                None,
                &val,
            )
            .await
            .map_err(map_store_error)?;
        writes_performed += 1;
    }

    for cf in &preview.proposed_cashflows {
        created_doc_refs.push((PersonalWealthCollection::Cashflows, cf.entry_id.clone()));
        let wrapped = CashflowCollectionItem::Entry(cf.clone());
        let val = serde_json::to_value(&wrapped)
            .map_err(|e| ApiError::internal(format!("Serialize cashflow: {e}")))?;
        state
            .store
            .pw_upsert_doc(
                PersonalWealthCollection::Cashflows,
                &cf.entry_id,
                &scope.owner_id,
                &scope.household_id,
                None,
                &val,
            )
            .await
            .map_err(map_store_error)?;
        writes_performed += 1;
    }

    // Only remove entries if BOTH flags are explicitly set
    if input.allow_removals && input.confirm_removals {
        for rem_id in &preview.proposed_removal_ids {
            if let Some(prev) = state
                .store
                .pw_get_doc(
                    PersonalWealthCollection::Accounts,
                    rem_id,
                    &scope.owner_id,
                    &scope.household_id,
                )
                .await
                .map_err(map_store_error)?
            {
                prior_docs.push(prev);
                state
                    .store
                    .pw_delete_doc(
                        PersonalWealthCollection::Accounts,
                        rem_id,
                        &scope.owner_id,
                        &scope.household_id,
                        None,
                    )
                    .await
                    .map_err(map_store_error)?;
                removals_performed += 1;
            }
        }
    }

    let now = Utc::now();
    let audit_id = new_pw_id("pwaud");
    let audit_rec = ImportAuditRecord {
        audit_id: audit_id.clone(),
        preview_id: preview.preview_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        normalized_input_digest: preview.normalized_input_digest.clone(),
        idempotency_key: idem_key.clone(),
        applied_at: now,
        reverted_at: None,
        created_doc_refs,
        prior_docs,
        summary: format!(
            "Applied {writes_performed} write(s) and {removals_performed} removal(s) from preview '{}'.",
            preview.preview_id
        ),
    };
    state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Imports,
            &audit_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &serde_json::to_value(&audit_rec).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;

    preview.status = ImportPreviewStatus::Applied;
    preview.applied_idempotency_key = Some(idem_key);
    preview.applied_at = Some(now);
    preview.audit_record_id = Some(audit_id.clone());
    preview.updated_at = now;
    state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Imports,
            &preview.preview_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &serde_json::to_value(&preview).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;

    let new_hh_rev = bump_household_revision(state, scope).await?;
    state
        .audit(
            "personal_wealth.import.apply",
            "pw_import",
            Some(preview.preview_id.clone()),
            ctx,
        )
        .await;

    Ok(ImportApplyResponse {
        applied: true,
        idempotent_replay: false,
        preview_id: preview.preview_id,
        audit_id,
        writes_performed,
        removals_performed,
        new_household_revision: new_hh_rev,
        summary: audit_rec.summary,
    })
}

/// Revert a previously applied import using its reversible `ImportAuditRecord`.
pub async fn revert_import(
    state: &AppState,
    scope: &PrincipalScope,
    audit_id: &str,
    ctx: Option<&RequestContext>,
) -> Result<Value, ApiError> {
    validate_document_id(audit_id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let doc = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Imports,
            audit_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Import audit record '{audit_id}' not found."))
        })?;
    let mut audit_rec: ImportAuditRecord = serde_json::from_value(doc.payload)
        .map_err(|e| ApiError::internal(format!("Corrupt import audit record: {e}")))?;
    if audit_rec.reverted_at.is_some() {
        return Err(ApiError::conflict(
            "Import audit record was already reverted.",
        ));
    }

    let mut deleted_count = 0_usize;
    for (col, id) in &audit_rec.created_doc_refs {
        if state
            .store
            .pw_delete_doc(*col, id, &scope.owner_id, &scope.household_id, None)
            .await
            .map_err(map_store_error)?
        {
            deleted_count += 1;
        }
    }
    let mut restored_count = 0_usize;
    for prior in &audit_rec.prior_docs {
        state
            .store
            .pw_upsert_doc(
                prior.collection,
                &prior.doc_id,
                &scope.owner_id,
                &scope.household_id,
                None,
                &prior.payload,
            )
            .await
            .map_err(map_store_error)?;
        restored_count += 1;
    }

    audit_rec.reverted_at = Some(Utc::now());
    state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Imports,
            audit_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &serde_json::to_value(&audit_rec).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    let new_rev = bump_household_revision(state, scope).await?;
    state
        .audit(
            "personal_wealth.import.revert",
            "pw_import",
            Some(audit_id.to_string()),
            ctx,
        )
        .await;
    Ok(json!({
        "reverted": true,
        "audit_id": audit_id,
        "deleted_created_docs": deleted_count,
        "restored_prior_docs": restored_count,
        "new_household_revision": new_rev,
    }))
}

// ============================================================================
// Cashflow, Commitments, Rules & Reserves CRUD
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordCashflowInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub entry_id: Option<String>,
    pub date: NaiveDate,
    #[serde(default)]
    pub entity_scope: EntityScope,
    #[serde(default)]
    pub kind: CashflowKind,
    pub amount: f64,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub counterparty_account_id: Option<String>,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub essential: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub is_summary_row: bool,
    #[serde(default)]
    pub period_month: Option<String>,
    #[serde(default)]
    pub fee_amount: f64,
    #[serde(default)]
    pub fx_rate_at_tx: Option<f64>,
    #[serde(default)]
    pub splits: Vec<nami_core::personal_wealth::CashflowSplit>,
    #[serde(default)]
    pub review_status: ReviewStatus,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

pub async fn upsert_cashflow_entry(
    state: &AppState,
    scope: &PrincipalScope,
    input: &RecordCashflowInput,
    ctx: Option<&RequestContext>,
) -> Result<CashflowEntryRecord, ApiError> {
    if !input.amount.is_finite() || input.amount < 0.0 {
        return Err(ApiError::unprocessable(
            "Cashflow amount must be finite and non-negative (use kind for direction).",
        ));
    }
    let ccy = normalize_currency(input.currency.as_deref().unwrap_or("JPY"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let entry_id = match input
        .entry_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            id.to_string()
        }
        None => new_pw_id("pwcf"),
    };
    let now = Utc::now();
    let mut rec = CashflowEntryRecord {
        entry_id: entry_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        date: input.date,
        entity_scope: input.entity_scope,
        kind: input.kind,
        amount: input.amount,
        currency: ccy,
        account_id: input.account_id.clone(),
        counterparty_account_id: input.counterparty_account_id.clone(),
        category: sanitize_text(&input.category, "category")?,
        essential: input.essential,
        description: match &input.description {
            Some(d) => Some(sanitize_text(d, "description")?),
            None => None,
        },
        is_summary_row: input.is_summary_row,
        period_month: input
            .period_month
            .clone()
            .or_else(|| Some(input.date.format("%Y-%m").to_string())),
        fee_amount: input.fee_amount.abs(),
        fx_rate_at_tx: input.fx_rate_at_tx,
        linked_expense_entry_id: None,
        splits: input.splits.clone(),
        review_status: input.review_status,
        dedup_key: None,
        source_label: Some("manual".to_string()),
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    let wrapped = CashflowCollectionItem::Entry(rec.clone());
    let val = serde_json::to_value(&wrapped)
        .map_err(|e| ApiError::internal(format!("Serialize cashflow: {e}")))?;
    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Cashflows,
            &entry_id,
            &scope.owner_id,
            &scope.household_id,
            input.expected_revision,
            &val,
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "personal_wealth.cashflow.upsert",
            "pw_cashflow",
            Some(entry_id),
            ctx,
        )
        .await;
    Ok(rec)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertCommitmentInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub commitment_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub entity_scope: EntityScope,
    pub kind: CashflowKind,
    pub amount: f64,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub cadence: RecurrenceCadence,
    #[serde(default = "default_dom")]
    pub day_of_month: u32,
    pub start_date: NaiveDate,
    #[serde(default)]
    pub end_date: Option<NaiveDate>,
    #[serde(default = "default_true_fn")]
    pub essential: bool,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

fn default_dom() -> u32 {
    25
}
fn default_true_fn() -> bool {
    true
}

pub async fn upsert_commitment(
    state: &AppState,
    scope: &PrincipalScope,
    input: &UpsertCommitmentInput,
    ctx: Option<&RequestContext>,
) -> Result<RecurringCommitmentRecord, ApiError> {
    let cid = match input
        .commitment_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            id.to_string()
        }
        None => new_pw_id("pwcom"),
    };
    let ccy = normalize_currency(input.currency.as_deref().unwrap_or("JPY"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let now = Utc::now();
    let mut rec = RecurringCommitmentRecord {
        commitment_id: cid.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        name: sanitize_text(&input.name, "name")?,
        entity_scope: input.entity_scope,
        kind: input.kind,
        amount: input.amount.abs(),
        currency: ccy,
        cadence: input.cadence,
        day_of_month: input.day_of_month.clamp(1, 28),
        start_date: input.start_date,
        end_date: input.end_date,
        essential: input.essential,
        account_id: input.account_id.clone(),
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    let wrapped = CashflowCollectionItem::Commitment(rec.clone());
    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Cashflows,
            &cid,
            &scope.owner_id,
            &scope.household_id,
            input.expected_revision,
            &serde_json::to_value(&wrapped).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "personal_wealth.commitment.upsert",
            "pw_cashflow",
            Some(cid),
            ctx,
        )
        .await;
    Ok(rec)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertReserveInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub reserve_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub currency: Option<String>,
    pub target_amount: f64,
    #[serde(default)]
    pub target_months_essential: Option<f64>,
    #[serde(default)]
    pub account_ids: Vec<String>,
    #[serde(default = "default_true_fn")]
    pub protected_from_spending: bool,
    #[serde(default = "default_true_fn")]
    pub protected_from_investing: bool,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

pub async fn upsert_reserve(
    state: &AppState,
    scope: &PrincipalScope,
    input: &UpsertReserveInput,
    ctx: Option<&RequestContext>,
) -> Result<ReservePolicyRecord, ApiError> {
    if !input.target_amount.is_finite() || input.target_amount < 0.0 {
        return Err(ApiError::unprocessable(
            "Reserve target_amount must be non-negative and finite.",
        ));
    }
    let rid = match input
        .reserve_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            id.to_string()
        }
        None => new_pw_id("pwres"),
    };
    let ccy = normalize_currency(input.currency.as_deref().unwrap_or("JPY"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let now = Utc::now();
    let mut rec = ReservePolicyRecord {
        reserve_id: rid.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        name: sanitize_text(&input.name, "name")?,
        currency: ccy,
        target_amount: input.target_amount,
        target_months_essential: input.target_months_essential,
        account_ids: input.account_ids.clone(),
        protected_from_spending: input.protected_from_spending,
        protected_from_investing: input.protected_from_investing,
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    let wrapped = CashflowCollectionItem::Reserve(rec.clone());
    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Cashflows,
            &rid,
            &scope.owner_id,
            &scope.household_id,
            input.expected_revision,
            &serde_json::to_value(&wrapped).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "personal_wealth.reserve.upsert",
            "pw_cashflow",
            Some(rid),
            ctx,
        )
        .await;
    Ok(rec)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertCashflowRuleInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub rule_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub match_substring: String,
    #[serde(default)]
    pub match_category: Option<String>,
    #[serde(default)]
    pub assign_entity_scope: Option<EntityScope>,
    #[serde(default)]
    pub assign_kind: Option<CashflowKind>,
    #[serde(default)]
    pub assign_category: Option<String>,
    #[serde(default)]
    pub assign_essential: Option<bool>,
    #[serde(default = "default_true_fn")]
    pub enabled: bool,
}

pub async fn upsert_cashflow_rule(
    state: &AppState,
    scope: &PrincipalScope,
    input: &UpsertCashflowRuleInput,
    ctx: Option<&RequestContext>,
) -> Result<CashflowRuleRecord, ApiError> {
    let rid = match input
        .rule_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            id.to_string()
        }
        None => new_pw_id("pwrule"),
    };
    let now = Utc::now();
    let mut rec = CashflowRuleRecord {
        rule_id: rid.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        name: sanitize_text(&input.name, "name")?,
        match_substring: sanitize_text(&input.match_substring, "match_substring")?,
        match_category: input.match_category.clone(),
        assign_entity_scope: input.assign_entity_scope,
        assign_kind: input.assign_kind,
        assign_category: input.assign_category.clone(),
        assign_essential: input.assign_essential,
        enabled: input.enabled,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    let wrapped = CashflowCollectionItem::Rule(rec.clone());
    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Cashflows,
            &rid,
            &scope.owner_id,
            &scope.household_id,
            None,
            &serde_json::to_value(&wrapped).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit("personal_wealth.rule.upsert", "pw_cashflow", Some(rid), ctx)
        .await;
    Ok(rec)
}

pub async fn list_cashflows_bundle_json(
    state: &AppState,
    scope: &PrincipalScope,
) -> Result<Value, ApiError> {
    let (entries, commitments, rules, reserves) = load_cashflow_bundle(state, scope).await?;
    Ok(json!({
        "entries": entries.into_iter().filter(|e| !e.archived).collect::<Vec<_>>(),
        "commitments": commitments.into_iter().filter(|c| !c.archived).collect::<Vec<_>>(),
        "rules": rules,
        "reserves": reserves.into_iter().filter(|r| !r.archived).collect::<Vec<_>>(),
    }))
}

pub async fn delete_cashflow_doc(
    state: &AppState,
    scope: &PrincipalScope,
    doc_id: &str,
    confirm: bool,
    expected_revision: Option<u64>,
    ctx: Option<&RequestContext>,
) -> Result<bool, ApiError> {
    if !confirm {
        return Err(ApiError::unprocessable("Deletion requires confirm=true."));
    }
    let deleted = state
        .store
        .pw_delete_doc(
            PersonalWealthCollection::Cashflows,
            doc_id,
            &scope.owner_id,
            &scope.household_id,
            expected_revision,
        )
        .await
        .map_err(map_store_error)?;
    if deleted {
        state
            .audit(
                "personal_wealth.cashflow.delete",
                "pw_cashflow",
                Some(doc_id.to_string()),
                ctx,
            )
            .await;
    }
    Ok(deleted)
}

// ============================================================================
// Goals & Plans CRUD
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertGoalInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub goal_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub goal_kind: GoalKind,
    pub target_amount: f64,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub deadline_date: Option<NaiveDate>,
    #[serde(default)]
    pub recurring_cadence: Option<RecurrenceCadence>,
    #[serde(default = "default_prio")]
    pub priority: u32,
    #[serde(default)]
    pub inflation_indexed: bool,
    #[serde(default)]
    pub inflation_rate_override: Option<f64>,
    #[serde(default)]
    pub eligible_account_ids: Vec<String>,
    #[serde(default)]
    pub reserved_account_ids: Vec<String>,
    #[serde(default)]
    pub reserved_amount_override: Option<f64>,
    #[serde(default)]
    pub contribution_rule: GoalContributionRule,
    #[serde(default)]
    pub allow_restricted_assets_after: Option<NaiveDate>,
    #[serde(default)]
    pub funding_restrictions: Vec<String>,
    #[serde(default)]
    pub home_purchase_plan: Option<nami_core::personal_wealth::HomePurchasePlan>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

fn default_prio() -> u32 {
    10
}

pub async fn list_goals(
    state: &AppState,
    scope: &PrincipalScope,
    include_archived: bool,
) -> Result<Vec<FinancialGoalRecord>, ApiError> {
    let mut goals = load_goals(state, scope).await?;
    if !include_archived {
        goals.retain(|g| !g.archived);
    }
    goals.sort_by_key(|g| (g.priority, g.deadline_date, g.goal_id.clone()));
    Ok(goals)
}

pub async fn upsert_goal(
    state: &AppState,
    scope: &PrincipalScope,
    input: &UpsertGoalInput,
    ctx: Option<&RequestContext>,
) -> Result<FinancialGoalRecord, ApiError> {
    if !input.target_amount.is_finite() || input.target_amount <= 0.0 {
        return Err(ApiError::unprocessable(
            "Goal target_amount must be positive and finite.",
        ));
    }
    let name = sanitize_text(&input.name, "name")?;
    if name.is_empty() {
        return Err(ApiError::unprocessable("Goal name cannot be empty."));
    }
    let ccy = normalize_currency(input.currency.as_deref().unwrap_or("JPY"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let goal_id = match input
        .goal_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            id.to_string()
        }
        None => new_pw_id("pwgoal"),
    };
    let now = Utc::now();
    let mut contrib = input.contribution_rule.clone();
    contrib.source_currency =
        normalize_currency(&contrib.source_currency).unwrap_or_else(|_| ccy.clone());

    let mut rec = FinancialGoalRecord {
        goal_id: goal_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        name,
        goal_kind: input.goal_kind,
        target_amount: input.target_amount,
        currency: ccy,
        deadline_date: input.deadline_date,
        recurring_cadence: input.recurring_cadence,
        priority: input.priority,
        inflation_indexed: input.inflation_indexed,
        inflation_rate_override: input.inflation_rate_override,
        eligible_account_ids: input.eligible_account_ids.clone(),
        reserved_account_ids: input.reserved_account_ids.clone(),
        reserved_amount_override: input.reserved_amount_override,
        contribution_rule: contrib,
        allow_restricted_assets_after: input.allow_restricted_assets_after,
        funding_restrictions: input.funding_restrictions.clone(),
        home_purchase_plan: input.home_purchase_plan.clone(),
        notes: input.notes.clone(),
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Goals,
            &goal_id,
            &scope.owner_id,
            &scope.household_id,
            input.expected_revision,
            &serde_json::to_value(&rec).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit("personal_wealth.goal.upsert", "pw_goal", Some(goal_id), ctx)
        .await;
    Ok(rec)
}

pub async fn set_goal_archived(
    state: &AppState,
    scope: &PrincipalScope,
    goal_id: &str,
    archived: bool,
    ctx: Option<&RequestContext>,
) -> Result<FinancialGoalRecord, ApiError> {
    let doc = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Goals,
            goal_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Goal '{goal_id}' not found.")))?;
    let mut rec: FinancialGoalRecord = serde_json::from_value(doc.payload)
        .map_err(|e| ApiError::internal(format!("Corrupt goal: {e}")))?;
    rec.archived = archived;
    rec.updated_at = Utc::now();
    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Goals,
            goal_id,
            &scope.owner_id,
            &scope.household_id,
            Some(doc.revision),
            &serde_json::to_value(&rec).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            if archived {
                "personal_wealth.goal.archive"
            } else {
                "personal_wealth.goal.restore"
            },
            "pw_goal",
            Some(goal_id.to_string()),
            ctx,
        )
        .await;
    Ok(rec)
}

pub async fn delete_goal(
    state: &AppState,
    scope: &PrincipalScope,
    goal_id: &str,
    confirm: bool,
    expected_revision: Option<u64>,
    ctx: Option<&RequestContext>,
) -> Result<bool, ApiError> {
    if !confirm {
        return Err(ApiError::unprocessable(
            "Goal deletion requires confirm=true.",
        ));
    }
    let deleted = state
        .store
        .pw_delete_doc(
            PersonalWealthCollection::Goals,
            goal_id,
            &scope.owner_id,
            &scope.household_id,
            expected_revision,
        )
        .await
        .map_err(map_store_error)?;
    if deleted {
        state
            .audit(
                "personal_wealth.goal.delete",
                "pw_goal",
                Some(goal_id.to_string()),
                ctx,
            )
            .await;
    }
    Ok(deleted)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertPlanInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub plan_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub assumptions: Option<PlanningAssumptions>,
    #[serde(default)]
    pub events: Vec<nami_core::personal_wealth::TimelineEvent>,
    #[serde(default)]
    pub goal_priority_overrides: IndexMap<String, u32>,
    #[serde(default)]
    pub goal_contribution_overrides: IndexMap<String, f64>,
    #[serde(default)]
    pub monthly_income_by_currency: IndexMap<String, f64>,
    #[serde(default)]
    pub monthly_essential_expense_by_currency: IndexMap<String, f64>,
    #[serde(default)]
    pub monthly_discretionary_expense_by_currency: IndexMap<String, f64>,
    #[serde(default)]
    pub monthly_business_distribution_by_currency: IndexMap<String, f64>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

pub async fn list_plans(
    state: &AppState,
    scope: &PrincipalScope,
    include_archived: bool,
) -> Result<Vec<WealthPlanRecord>, ApiError> {
    let mut plans = load_plans(state, scope).await?;
    if !include_archived {
        plans.retain(|p| !p.archived);
    }
    Ok(plans)
}

pub async fn upsert_plan(
    state: &AppState,
    scope: &PrincipalScope,
    input: &UpsertPlanInput,
    ctx: Option<&RequestContext>,
) -> Result<WealthPlanRecord, ApiError> {
    let name = sanitize_text(&input.name, "name")?;
    if name.is_empty() {
        return Err(ApiError::unprocessable("Plan name cannot be empty."));
    }
    let hh = load_household_config(state, scope).await?;
    let ccy = normalize_currency(
        input
            .reporting_currency
            .as_deref()
            .unwrap_or(&hh.base_reporting_currency),
    )
    .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let plan_id = match input
        .plan_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            id.to_string()
        }
        None => new_pw_id("pwplan"),
    };
    let existing = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Plans,
            &plan_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?;
    let now = Utc::now();
    let next_version = existing
        .as_ref()
        .and_then(|d| d.payload.get("version").and_then(Value::as_u64))
        .unwrap_or(0)
        + 1;

    let mut rec = WealthPlanRecord {
        plan_id: plan_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        name,
        version: next_version,
        is_active: input.is_active,
        reporting_currency: ccy,
        assumptions: input
            .assumptions
            .clone()
            .unwrap_or_else(|| hh.default_assumptions.clone()),
        events: input.events.clone(),
        goal_priority_overrides: input.goal_priority_overrides.clone(),
        goal_contribution_overrides: input.goal_contribution_overrides.clone(),
        monthly_income_by_currency: input.monthly_income_by_currency.clone(),
        monthly_essential_expense_by_currency: input.monthly_essential_expense_by_currency.clone(),
        monthly_discretionary_expense_by_currency: input
            .monthly_discretionary_expense_by_currency
            .clone(),
        monthly_business_distribution_by_currency: input
            .monthly_business_distribution_by_currency
            .clone(),
        notes: input.notes.clone(),
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: existing.as_ref().map(|d| d.created_at).unwrap_or(now),
        updated_at: now,
    };

    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Plans,
            &plan_id,
            &scope.owner_id,
            &scope.household_id,
            input.expected_revision,
            &serde_json::to_value(&rec).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit("personal_wealth.plan.upsert", "pw_plan", Some(plan_id), ctx)
        .await;
    Ok(rec)
}

pub async fn delete_plan(
    state: &AppState,
    scope: &PrincipalScope,
    plan_id: &str,
    confirm: bool,
    expected_revision: Option<u64>,
    ctx: Option<&RequestContext>,
) -> Result<bool, ApiError> {
    if !confirm {
        return Err(ApiError::unprocessable(
            "Plan deletion requires confirm=true.",
        ));
    }
    let deleted = state
        .store
        .pw_delete_doc(
            PersonalWealthCollection::Plans,
            plan_id,
            &scope.owner_id,
            &scope.household_id,
            expected_revision,
        )
        .await
        .map_err(map_store_error)?;
    if deleted {
        state
            .audit(
                "personal_wealth.plan.delete",
                "pw_plan",
                Some(plan_id.to_string()),
                ctx,
            )
            .await;
    }
    Ok(deleted)
}

// ============================================================================
// Core Analytical Services (Shared by UI, HTTP & MCP)
// ============================================================================

#[derive(Debug, Clone, Default)]
pub struct WealthQueryOptions {
    pub reporting_currency: Option<String>,
    pub as_of_date: Option<NaiveDate>,
    pub entity_view: EntityViewMode,
    pub plan_id: Option<String>,
    pub horizon_months: Option<u32>,
}

async fn resolve_plan_for_query(
    state: &AppState,
    scope: &PrincipalScope,
    requested_plan_id: Option<&str>,
    household: &HouseholdConfigRecord,
) -> Result<Option<WealthPlanRecord>, ApiError> {
    let plans = load_plans(state, scope).await?;
    if let Some(pid) = requested_plan_id.map(str::trim).filter(|s| !s.is_empty()) {
        let found = plans
            .into_iter()
            .find(|p| p.plan_id == pid)
            .ok_or_else(|| ApiError::not_found(format!("Wealth plan '{pid}' not found.")))?;
        return Ok(Some(found));
    }
    if let Some(active) = plans.iter().find(|p| !p.archived && p.is_active) {
        return Ok(Some(active.clone()));
    }
    if let Some(first) = plans.into_iter().find(|p| !p.archived) {
        return Ok(Some(first));
    }
    let _ = household;
    Ok(None)
}

fn synthetic_default_plan(
    scope: &PrincipalScope,
    household: &HouseholdConfigRecord,
    rep_ccy: &str,
) -> WealthPlanRecord {
    let now = Utc::now();
    WealthPlanRecord {
        plan_id: "default_baseline".to_string(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        name: "Default Baseline".to_string(),
        version: 1,
        is_active: true,
        reporting_currency: rep_ccy.to_string(),
        assumptions: household.default_assumptions.clone(),
        events: vec![],
        goal_priority_overrides: IndexMap::new(),
        goal_contribution_overrides: IndexMap::new(),
        monthly_income_by_currency: IndexMap::new(),
        monthly_essential_expense_by_currency: IndexMap::new(),
        monthly_discretionary_expense_by_currency: IndexMap::new(),
        monthly_business_distribution_by_currency: IndexMap::new(),
        notes: None,
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    }
}

pub async fn compute_balance_sheet(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
) -> Result<HouseholdBalanceSheet, ApiError> {
    let household = load_household_config(state, scope).await?;
    let rep_ccy = normalize_currency(
        opts.reporting_currency
            .as_deref()
            .unwrap_or(&household.base_reporting_currency),
    )
    .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let fx = resolve_fx_table(state, &household).await;
    let accounts = load_accounts(state, scope).await?;
    let snapshots = load_snapshots(state, scope).await?;
    let (_, _, _, reserves) = load_cashflow_bundle(state, scope).await?;
    let goals = load_goals(state, scope).await?;
    let (linked, link_warns) =
        gather_linked_portfolio_items(state, &household, as_of, &rep_ccy).await;

    let mut bs = compute_household_balance_sheet(&BalanceSheetInput {
        household: &household,
        accounts: &accounts,
        snapshots: &snapshots,
        linked_positions: &linked,
        reserves: &reserves,
        goals: &goals,
        fx_per_usd: &fx,
        as_of_date: as_of,
        reporting_currency: &rep_ccy,
        entity_view: opts.entity_view,
        stale_days_threshold: DEFAULT_STALE_DAYS,
    });
    bs.warnings.extend(link_warns);
    Ok(bs)
}

pub async fn compute_net_worth_summary(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
) -> Result<Value, ApiError> {
    let bs = compute_balance_sheet(state, scope, opts).await?;
    Ok(json!({
        "manifest": bs.manifest,
        "scope_label": bs.scope_label,
        "reporting_currency": bs.reporting_currency,
        "data_complete": bs.data_complete,
        "subtotal_label": bs.subtotal_label,
        "gross_assets": bs.gross_assets,
        "liabilities": bs.liabilities,
        "net_worth": bs.net_worth,
        "liquid_assets": bs.liquid_assets,
        "cash_on_hand": bs.cash_on_hand,
        "protected_reserves": bs.protected_reserves,
        "card_obligations_set_aside": bs.card_obligations_set_aside,
        "goal_earmarks_total": bs.goal_earmarks_total,
        "available_cash_after_commitments_base_ccy_only": bs.available_cash_after_commitments_base_ccy_only,
        "available_cash_after_commitments_all_ccy_spot": bs.available_cash_after_commitments_all_ccy_spot,
        "investable_assets": bs.investable_assets,
        "restricted_wealth": bs.restricted_wealth,
        "future_commitments_total": bs.future_commitments_total,
        "unknown_value_count": bs.unknown_value_count,
        "stale_item_count": bs.stale_item_count,
        "liquidity_by_currency": bs.liquidity_by_currency,
        "warnings": bs.warnings,
        "disclaimer": bs.disclaimer,
    }))
}

pub async fn compute_wealth_history(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
) -> Result<WealthHistoryResponse, ApiError> {
    let household = load_household_config(state, scope).await?;
    let rep_ccy = normalize_currency(
        opts.reporting_currency
            .as_deref()
            .unwrap_or(&household.base_reporting_currency),
    )
    .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let fx = resolve_fx_table(state, &household).await;
    let accounts = load_accounts(state, scope).await?;
    let snapshots = load_snapshots(state, scope).await?;
    let (entries, _, _, reserves) = load_cashflow_bundle(state, scope).await?;
    let goals = load_goals(state, scope).await?;
    let (linked, _) = gather_linked_portfolio_items(state, &household, as_of, &rep_ccy).await;

    Ok(compute_wealth_history_and_waterfall(
        &household,
        &accounts,
        &snapshots,
        &linked,
        &reserves,
        &goals,
        &entries,
        &fx,
        as_of,
        &rep_ccy,
        opts.entity_view,
    ))
}

pub async fn compute_cashflow_analysis(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
) -> Result<CashflowAnalysisResult, ApiError> {
    let household = load_household_config(state, scope).await?;
    let rep_ccy = normalize_currency(
        opts.reporting_currency
            .as_deref()
            .unwrap_or(&household.base_reporting_currency),
    )
    .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let fx = resolve_fx_table(state, &household).await;
    let (entries, _, _, _) = load_cashflow_bundle(state, scope).await?;
    Ok(analyze_cashflows(
        &scope.household_id,
        &entries,
        &fx,
        as_of,
        &rep_ccy,
        opts.entity_view,
    ))
}

pub async fn compute_runway(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
) -> Result<LiquidityRunwayResult, ApiError> {
    let household = load_household_config(state, scope).await?;
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let fx = resolve_fx_table(state, &household).await;
    let bs = compute_balance_sheet(state, scope, opts).await?;
    let cf = compute_cashflow_analysis(state, scope, opts).await?;
    let (_, commitments, _, _) = load_cashflow_bundle(state, scope).await?;
    let plan = resolve_plan_for_query(state, scope, opts.plan_id.as_deref(), &household).await?;
    Ok(compute_liquidity_runway(
        &bs,
        &cf,
        &commitments,
        plan.as_ref(),
        &fx,
        as_of,
        opts.horizon_months.unwrap_or(24),
    ))
}

pub async fn evaluate_household_goals(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
) -> Result<GoalPortfolioSummary, ApiError> {
    let household = load_household_config(state, scope).await?;
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let fx = resolve_fx_table(state, &household).await;
    let bs = compute_balance_sheet(state, scope, opts).await?;
    let goals = load_goals(state, scope).await?;
    let plan = resolve_plan_for_query(state, scope, opts.plan_id.as_deref(), &household).await?;
    let assump = plan
        .as_ref()
        .map(|p| &p.assumptions)
        .unwrap_or(&household.default_assumptions);
    Ok(evaluate_goals(
        &bs,
        &goals,
        assump,
        plan.as_ref(),
        &fx,
        as_of,
    ))
}

pub async fn compare_household_plans(
    state: &AppState,
    scope: &PrincipalScope,
    baseline_plan_id: &str,
    comparison_plan_id: &str,
    opts: &WealthQueryOptions,
) -> Result<PlanComparisonResult, ApiError> {
    let household = load_household_config(state, scope).await?;
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let fx = resolve_fx_table(state, &household).await;
    let bs = compute_balance_sheet(state, scope, opts).await?;
    let goals = load_goals(state, scope).await?;
    let plans = load_plans(state, scope).await?;
    let base = plans
        .iter()
        .find(|p| p.plan_id == baseline_plan_id)
        .ok_or_else(|| {
            ApiError::not_found(format!("Baseline plan '{baseline_plan_id}' not found."))
        })?;
    let comp = plans
        .iter()
        .find(|p| p.plan_id == comparison_plan_id)
        .ok_or_else(|| {
            ApiError::not_found(format!("Comparison plan '{comparison_plan_id}' not found."))
        })?;
    Ok(compare_plans(
        &bs,
        &goals,
        base,
        comp,
        &fx,
        as_of,
        opts.horizon_months.unwrap_or(120),
    ))
}

pub async fn compute_insights(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
) -> Result<WealthInsightsResponse, ApiError> {
    let bs = compute_balance_sheet(state, scope, opts).await?;
    let cf = compute_cashflow_analysis(state, scope, opts).await?;
    let runway = compute_runway(state, scope, opts).await?;
    let goals = evaluate_household_goals(state, scope, opts).await?;
    Ok(compute_wealth_insights(&bs, &cf, &runway, &goals))
}

pub async fn compute_overview(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
) -> Result<WealthOverviewResponse, ApiError> {
    let household = load_household_config(state, scope).await?;
    let bs = compute_balance_sheet(state, scope, opts).await?;
    let hist = compute_wealth_history(state, scope, opts).await?;
    let cf = compute_cashflow_analysis(state, scope, opts).await?;
    let (_, commitments, _, _) = load_cashflow_bundle(state, scope).await?;
    let plan = resolve_plan_for_query(state, scope, opts.plan_id.as_deref(), &household).await?;
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let fx = resolve_fx_table(state, &household).await;
    let runway = compute_liquidity_runway(
        &bs,
        &cf,
        &commitments,
        plan.as_ref(),
        &fx,
        as_of,
        opts.horizon_months.unwrap_or(24),
    );
    let goals = load_goals(state, scope).await?;
    let assump = plan
        .as_ref()
        .map(|p| &p.assumptions)
        .unwrap_or(&household.default_assumptions);
    let goals_summary = evaluate_goals(&bs, &goals, assump, plan.as_ref(), &fx, as_of);
    let insights = compute_wealth_insights(&bs, &cf, &runway, &goals_summary);
    let accounts = list_accounts(state, scope, false).await?;

    Ok(WealthOverviewResponse {
        manifest: bs.manifest.clone(),
        balance_sheet: bs,
        latest_waterfall: hist.latest_waterfall,
        runway,
        goals_summary,
        insights,
        active_plan_id: plan.as_ref().map(|p| p.plan_id.clone()),
        active_plan_name: plan.as_ref().map(|p| p.name.clone()),
        linked_portfolio_count: household.linked_portfolio_ids.len()
            + household.linked_group_ids.len(),
        account_count: accounts.len(),
        needs_onboarding: accounts.is_empty()
            && household.linked_portfolio_ids.is_empty()
            && household.linked_group_ids.is_empty(),
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    })
}

// ============================================================================
// Projections, Seeded Long-Horizon Monte Carlo, Household Stress & Allocation
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectWealthInput {
    #[serde(default)]
    pub household_id: Option<String>,
    #[serde(default)]
    pub plan_id: Option<String>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default = "default_proj_horizon")]
    pub horizon_months: u32,
    #[serde(default)]
    pub assumptions_override: Option<PlanningAssumptions>,
    #[serde(default)]
    pub events_override: Option<Vec<nami_core::personal_wealth::TimelineEvent>>,
    #[serde(default)]
    pub save_run: bool,
    #[serde(default)]
    pub label: Option<String>,
}

fn default_proj_horizon() -> u32 {
    120
}

pub async fn project_wealth(
    state: &AppState,
    scope: &PrincipalScope,
    input: &ProjectWealthInput,
    ctx: Option<&RequestContext>,
) -> Result<(DeterministicProjectionResult, Option<String>), ApiError> {
    let household = load_household_config(state, scope).await?;
    let opts = WealthQueryOptions {
        reporting_currency: input.reporting_currency.clone(),
        as_of_date: input.as_of_date,
        entity_view: EntityViewMode::HouseholdOnly,
        plan_id: input.plan_id.clone(),
        horizon_months: Some(input.horizon_months),
    };
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let bs = compute_balance_sheet(state, scope, &opts).await?;
    let goals = load_goals(state, scope).await?;
    let fx = resolve_fx_table(state, &household).await;
    let mut plan = resolve_plan_for_query(state, scope, input.plan_id.as_deref(), &household)
        .await?
        .unwrap_or_else(|| synthetic_default_plan(scope, &household, &bs.reporting_currency));
    if let Some(ref ov) = input.assumptions_override {
        plan.assumptions = ov.clone();
    }
    if let Some(ref evs) = input.events_override {
        plan.events = evs.clone();
    }

    let result = run_deterministic_projection(&bs, &goals, &plan, &fx, as_of, input.horizon_months);

    let saved_id = if input.save_run {
        let rid = save_wealth_run(
            state,
            scope,
            WealthRunKind::DeterministicProjection,
            input
                .label
                .clone()
                .unwrap_or_else(|| format!("Projection ({}m)", result.horizon_months)),
            result.manifest.clone(),
            serde_json::to_value(input).unwrap_or(Value::Null),
            serde_json::to_value(&result).unwrap_or(Value::Null),
            None,
            ctx,
        )
        .await?;
        Some(rid)
    } else {
        None
    };

    Ok((result, saved_id))
}

/// Execute seeded long-horizon Monte Carlo simulation off the Tokio worker pool with
/// bounded batches, job status tracking, and cooperative cancellation.
pub async fn simulate_wealth_paths(
    state: &AppState,
    scope: &PrincipalScope,
    config: &MonteCarloConfig,
    ctx: Option<&RequestContext>,
) -> Result<
    (
        MonteCarloSimulationResult,
        WealthJobStatusRecord,
        Option<String>,
    ),
    ApiError,
> {
    let household = load_household_config(state, scope).await?;
    let as_of = config.as_of_date.unwrap_or_else(latest_market_date);
    let opts = WealthQueryOptions {
        reporting_currency: config.reporting_currency.clone(),
        as_of_date: Some(as_of),
        entity_view: EntityViewMode::HouseholdOnly,
        plan_id: config.plan_id.clone(),
        horizon_months: Some(config.horizon_months),
    };
    let bs = compute_balance_sheet(state, scope, &opts).await?;
    let goals = load_goals(state, scope).await?;
    let fx = resolve_fx_table(state, &household).await;
    let plan = resolve_plan_for_query(state, scope, config.plan_id.as_deref(), &household)
        .await?
        .unwrap_or_else(|| synthetic_default_plan(scope, &household, &bs.reporting_currency));
    let comp_plan = match config.comparison_plan_id.as_deref() {
        Some(cid) => resolve_plan_for_query(state, scope, Some(cid), &household).await?,
        None => None,
    };

    let job_id = new_pw_id("pwjob");
    let now = Utc::now();
    let mut job = WealthJobStatusRecord {
        job_id: job_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        kind: WealthRunKind::MonteCarloSimulation,
        state: WealthJobState::Running,
        progress_pct: 10,
        run_id: None,
        error: None,
        created_at: now,
        updated_at: now,
    };
    record_job(state, scope, job.clone());
    let cancel_flag = register_job_cancel(state, scope, &job_id);

    let _mc_permit = crate::state::mc_simulation_semaphore()
        .acquire()
        .await
        .map_err(|_| {
            ApiError::service_unavailable_uncoded("Simulation concurrency limiter closed.")
        })?;
    let cfg_clone = config.clone();
    let sim_res = tokio::task::spawn_blocking(move || {
        run_long_horizon_monte_carlo(
            &bs,
            &goals,
            &plan,
            comp_plan.as_ref(),
            &cfg_clone,
            &fx,
            as_of,
            Some(cancel_flag.as_ref()),
        )
    })
    .await
    .map_err(|e| ApiError::internal(format!("Monte Carlo worker panicked: {e}")))?;

    match sim_res {
        Ok(result) => {
            let saved_id = if config.save_run {
                let rid = save_wealth_run(
                    state,
                    scope,
                    WealthRunKind::MonteCarloSimulation,
                    config.label.clone().unwrap_or_else(|| {
                        format!(
                            "Monte Carlo ({}m x {} paths, seed {})",
                            result.horizon_months, result.num_paths, result.seed
                        )
                    }),
                    result.manifest.clone(),
                    serde_json::to_value(config).unwrap_or(Value::Null),
                    serde_json::to_value(&result).unwrap_or(Value::Null),
                    Some(result.seed),
                    ctx,
                )
                .await?;
                Some(rid)
            } else {
                None
            };
            job.state = WealthJobState::Completed;
            job.progress_pct = 100;
            job.run_id = saved_id.clone();
            job.updated_at = Utc::now();
            record_job(state, scope, job.clone());
            Ok((result, job, saved_id))
        }
        Err(err) => {
            job.state = if err.to_string().contains("cancelled") {
                WealthJobState::Cancelled
            } else {
                WealthJobState::Failed
            };
            job.error = Some(err.to_string());
            job.updated_at = Utc::now();
            record_job(state, scope, job);
            Err(match err {
                NamiError::Unavailable(m) => ApiError::unavailable(m),
                other => ApiError::unprocessable(other.to_string()),
            })
        }
    }
}

pub async fn stress_household(
    state: &AppState,
    scope: &PrincipalScope,
    spec: &HouseholdStressSpec,
    ctx: Option<&RequestContext>,
) -> Result<(HouseholdStressResult, Option<String>), ApiError> {
    let household = load_household_config(state, scope).await?;
    let opts = WealthQueryOptions {
        reporting_currency: spec.reporting_currency.clone(),
        as_of_date: spec.as_of_date,
        entity_view: EntityViewMode::HouseholdOnly,
        plan_id: spec.plan_id.clone(),
        horizon_months: Some(spec.horizon_months),
    };
    let as_of = opts.as_of_date.unwrap_or_else(latest_market_date);
    let bs = compute_balance_sheet(state, scope, &opts).await?;
    let goals = load_goals(state, scope).await?;
    let plan = resolve_plan_for_query(state, scope, spec.plan_id.as_deref(), &household).await?;
    let fx = resolve_fx_table(state, &household).await;

    let result = run_household_stress(&bs, &goals, plan.as_ref(), spec, &fx, as_of);

    let saved_id = if spec.save_run {
        let rid = save_wealth_run(
            state,
            scope,
            WealthRunKind::HouseholdStress,
            result.scenario_name.clone(),
            result.manifest.clone(),
            serde_json::to_value(spec).unwrap_or(Value::Null),
            serde_json::to_value(&result).unwrap_or(Value::Null),
            None,
            ctx,
        )
        .await?;
        Some(rid)
    } else {
        None
    };

    Ok((result, saved_id))
}

/// Goal-aware allocation proposal over investable surplus AFTER protected reserves,
/// debt service, card obligations, and dated goal earmarks. Reuses existing
/// `wealth_service::run_wealth_optimization_sync` via a typed adapter and fails closed
/// whenever upstream validation is unavailable or constraints conflict.
pub async fn propose_goal_allocation(
    state: &AppState,
    scope: &PrincipalScope,
    req: &GoalAllocationRequest,
    ctx: Option<&RequestContext>,
) -> Result<(GoalAllocationProposalResult, Option<String>), ApiError> {
    let household = load_household_config(state, scope).await?;
    let opts = WealthQueryOptions {
        reporting_currency: req.reporting_currency.clone(),
        as_of_date: None,
        entity_view: EntityViewMode::HouseholdOnly,
        plan_id: req.plan_id.clone(),
        horizon_months: None,
    };
    let as_of = latest_market_date();
    let bs = compute_balance_sheet(state, scope, &opts).await?;
    let goals = load_goals(state, scope).await?;
    let plan = resolve_plan_for_query(state, scope, req.plan_id.as_deref(), &household).await?;
    let fx = resolve_fx_table(state, &household).await;
    let rep_ccy = bs.reporting_currency.clone();

    let goal_summary = evaluate_goals(
        &bs,
        &goals,
        plan.as_ref()
            .map(|p| &p.assumptions)
            .unwrap_or(&household.default_assumptions),
        plan.as_ref(),
        &fx,
        as_of,
    );

    let gross_liquid_mkt = bs.liquid_assets;
    let protected_reserves = bs.protected_reserves;
    let debt_and_card = round_currency(
        bs.card_obligations_set_aside + bs.monthly_debt_service * 3.0,
        &rep_ccy,
    );
    let dated_earmarks = round_currency(bs.goal_earmarks_total, &rep_ccy);
    let investable_surplus = round_currency(
        (gross_liquid_mkt - protected_reserves - debt_and_card - dated_earmarks).max(0.0),
        &rep_ccy,
    );
    let locked_excluded = round_currency(bs.restricted_wealth + bs.illiquid_assets, &rep_ccy);

    let objective = req
        .objective
        .clone()
        .unwrap_or_else(|| "minimize_goal_shortfall_and_downside_risk".to_string());
    let cost_bps = req
        .estimated_transaction_cost_bps
        .unwrap_or(15.0)
        .clamp(0.0, 200.0);
    let max_turnover = req.max_turnover.unwrap_or(0.35).clamp(0.0, 1.0);

    let mut binding_constraints = vec![
        format!(
            "Protected reserves excluded: {:.0} {rep_ccy}",
            protected_reserves
        ),
        format!(
            "Card & 3-month debt buffer excluded: {:.0} {rep_ccy}",
            debt_and_card
        ),
        format!(
            "Dated goal earmarks excluded: {:.0} {rep_ccy}",
            dated_earmarks
        ),
        format!(
            "Locked/restricted wealth excluded: {:.0} {rep_ccy}",
            locked_excluded
        ),
        format!("Turnover ceiling: {:.0}%", max_turnover * 100.0),
    ];
    if !req.preserve_wrappers.is_empty() {
        binding_constraints.push(format!(
            "Preserved tax wrappers: {}",
            req.preserve_wrappers.join(", ")
        ));
    }

    let mut blocking_reasons = Vec::new();
    let mut warnings = Vec::new();
    if !bs.data_complete {
        blocking_reasons.push(
            "Balance sheet has unpriced or missing-FX items; allocation cannot be certified on incomplete wealth data.".into(),
        );
    }
    if investable_surplus <= 1e-6 {
        blocking_reasons.push(
            "Investable surplus after protected reserves, debt service, and dated goal earmarks is zero; no new risky allocation permitted.".into(),
        );
    }

    // Baseline candidate evaluation
    let base_shortfall = goal_summary.total_uncovered_today_reporting;
    let baseline = AllocationCandidateEvaluation {
        candidate_id: "baseline_current".into(),
        label: "Current allocation (no change)".into(),
        evaluation_kind: "baseline".into(),
        expected_return_annual: 0.048,
        expected_vol_annual: 0.125,
        worst_stress_loss_reporting: round_currency(investable_surplus * 0.22, &rep_ccy),
        goal_shortfall_reporting: base_shortfall,
        turnover_pct: 0.0,
        estimated_cost_reporting: 0.0,
        feasible: true,
        binding_constraints: binding_constraints.clone(),
    };

    // Attempt upstream optimizer integration behind typed adapter if selector or linked portfolio exists
    let effective_selector = req.selector.clone().or_else(|| {
        household
            .linked_portfolio_ids
            .first()
            .map(|pid| UnifiedPortfolioSelector {
                portfolio_id: Some(pid.clone()),
                reporting_currency: Some(rep_ccy.clone()),
                ..Default::default()
            })
    });

    let mut upstream_used = false;
    let mut upstream_status = "not_requested_no_linked_portfolio".to_string();
    let mut proposed_candidates = Vec::new();

    let mut upstream_feasibility_status: Option<String> = None;
    let mut upstream_trade_ready: Option<bool> = None;
    let mut upstream_min_required_turnover: Option<f64> = None;
    let mut upstream_run_manifest: Option<nami_core::wealth::RunManifest> = None;

    if let Some(sel) = effective_selector {
        let rounding = req.share_rounding.unwrap_or(ShareRoundingMode::Integer);
        let is_live_saved_selector = sel.portfolio_id.is_some()
            || sel.group_id.is_some()
            || sel.dynamic_group_id.is_some()
            || !sel.portfolio_ids.is_empty()
            || sel.tag_filter.is_some()
            || !sel.position_ids.is_empty();
        let opt_req = PortfolioOptimizeRequest {
            saved_portfolio_id: sel.portfolio_id.clone(),
            group_id: sel.group_id.clone(),
            dynamic_group_id: sel.dynamic_group_id.clone(),
            portfolio_ids: sel.portfolio_ids.clone(),
            tag_filter: sel.tag_filter.clone(),
            position_ids: sel.position_ids.clone(),
            snapshot_id: sel.snapshot_id.clone(),
            include_proxies: Some(sel.include_proxies),
            privacy_mode: Some(sel.privacy_mode),
            portfolio_key: sel.portfolio_key.clone(),
            portfolio_holdings: sel.portfolio_holdings.clone(),
            portfolio_name: sel.portfolio_name.clone(),
            benchmark: None,
            // For live saved portfolios & groups, let `wealth_service` size the executable plan
            // on exact modeled-sleeve capital so locked wrappers and per-account funding match
            // Optimize & MCP identically; for weight-only selectors, size to `investable_surplus`.
            portfolio_nav: if is_live_saved_selector {
                None
            } else {
                Some(investable_surplus)
            },
            reporting_currency: Some(rep_ccy.clone()),
            as_of_date: sel.as_of_date.map(|d| d.format("%Y-%m-%d").to_string()),
            goal: OptimizationGoal::StressHardened,
            book_mode: OptimizationBookMode::LongOnly,
            candidate_tickers: Vec::new(),
            max_weight: None,
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: Some(max_turnover),
            min_position_weight: 0.005,
            transaction_cost_bps: cost_bps,
            risk_aversion: None,
            factor_bounds: IndexMap::new(),
            ticker_bounds: IndexMap::new(),
            locked_tickers: Vec::new(),
            excluded_tickers: Vec::new(),
            max_stress_loss: None,
            stress_scenario_keys: Vec::new(),
            custom_stress_shocks: None,
            views: Vec::new(),
            include_frontier: false,
            household_constraints: Some(HouseholdOptimizerConstraints {
                preserve_wrappers: req.preserve_wrappers.clone(),
                share_rounding_mode: rounding,
                available_cash_only: true,
                owner_isolation: true,
                ..Default::default()
            }),
            share_rounding_mode: Some(rounding),
        };
        match wealth_service::run_wealth_optimization_sync(state, &opt_req).await {
            Ok(opt_resp) => {
                upstream_used = true;
                let rounded_turnover = opt_resp
                    .executable_plan
                    .as_ref()
                    .and_then(|p| p.rounded_turnover_one_way)
                    .unwrap_or(opt_resp.turnover_one_way);
                let opt_trade_ready = opt_resp.trade_ready.unwrap_or(opt_resp.feasible);
                let opt_feasibility_status =
                    opt_resp.feasibility_status.clone().unwrap_or_else(|| {
                        if opt_resp.feasible {
                            "validated_target".to_string()
                        } else {
                            "infeasible".to_string()
                        }
                    });
                let upstream_ok = opt_resp.feasible
                    && opt_trade_ready
                    && opt_resp.turnover_one_way <= max_turnover + 1e-8
                    && rounded_turnover <= max_turnover + 1e-8;
                upstream_feasibility_status = Some(opt_feasibility_status.clone());
                upstream_trade_ready = Some(opt_trade_ready);
                upstream_min_required_turnover = opt_resp.min_required_turnover;
                upstream_run_manifest = opt_resp.run_manifest.clone();
                upstream_status = if upstream_ok {
                    "upstream_optimizer_validated".to_string()
                } else {
                    format!(
                        "upstream_blocked ({opt_feasibility_status} / {})",
                        opt_resp.solver_status
                    )
                };
                if let Some(min_to) = opt_resp.min_required_turnover {
                    binding_constraints.push(format!(
                        "Proven minimum required one-way turnover: {:.2}% (requested cap: {:.2}%)",
                        min_to * 100.0,
                        max_turnover * 100.0
                    ));
                }
                for conflict in &opt_resp.conflicting_constraints {
                    binding_constraints.push(conflict.clone());
                }
                if !upstream_ok {
                    let mut detail = format!(
                        "Upstream optimizer blocked trade-ready certification (status: {}, solver: {}, continuous turnover: {:.2}%, rounded turnover: {:.2}%, cap: {:.2}%).",
                        opt_feasibility_status,
                        opt_resp.solver_status,
                        opt_resp.turnover_one_way * 100.0,
                        rounded_turnover * 100.0,
                        max_turnover * 100.0
                    );
                    if let Some(min_to) = opt_resp.min_required_turnover {
                        if min_to > max_turnover + 1e-8 {
                            detail.push_str(&format!(
                                " Proven minimum required one-way turnover is {:.2}%.",
                                min_to * 100.0
                            ));
                        }
                    }
                    blocking_reasons.push(detail);
                    for conflict in &opt_resp.conflicting_constraints {
                        blocking_reasons.push(format!("Conflict: {conflict}"));
                    }
                    if let Some(ref plan) = opt_resp.executable_plan {
                        for diag in &plan.rounding_diagnostics {
                            blocking_reasons.push(format!(
                                "Rounding/funding violation [{}]: {}",
                                diag.constraint, diag.message
                            ));
                        }
                        for acct in &plan.account_funding_checks {
                            if !acct.funding_ok {
                                blocking_reasons.push(format!(
                                    "Account '{}' funding shortfall: {:.2} {} ({}).",
                                    acct.account,
                                    acct.shortfall_reporting,
                                    acct.currency,
                                    acct.note
                                ));
                            }
                        }
                    }
                }
                let est_cost = opt_resp
                    .executable_plan
                    .as_ref()
                    .map(|p| round_currency(p.estimated_trading_cost_reporting, &rep_ccy))
                    .unwrap_or_else(|| {
                        round_currency(
                            investable_surplus * opt_resp.turnover_one_way * (cost_bps / 10_000.0),
                            &rep_ccy,
                        )
                    });
                proposed_candidates.push(AllocationCandidateEvaluation {
                    candidate_id: "upstream_stress_hardened".into(),
                    label: "Upstream stress-hardened optimizer candidate".into(),
                    evaluation_kind: if upstream_ok {
                        "certified_upstream_candidate".into()
                    } else {
                        "blocked_upstream_illustration".into()
                    },
                    expected_return_annual: opt_resp.optimized.expected_return_annual,
                    expected_vol_annual: opt_resp.optimized.annualized_vol,
                    worst_stress_loss_reporting: round_currency(
                        investable_surplus * opt_resp.optimized.worst_stress_pnl.abs(),
                        &rep_ccy,
                    ),
                    goal_shortfall_reporting: round_currency(
                        (base_shortfall - investable_surplus * 0.05).max(0.0),
                        &rep_ccy,
                    ),
                    turnover_pct: rounded_turnover,
                    estimated_cost_reporting: est_cost,
                    feasible: upstream_ok,
                    binding_constraints: binding_constraints.clone(),
                });
            }
            Err(err) => {
                upstream_status = format!(
                    "upstream_validation_unavailable (HTTP {})",
                    err.status.as_u16()
                );
                blocking_reasons.push(format!(
                    "Upstream portfolio optimizer validation unavailable ({upstream_status}); cannot certify executable trade plan."
                ));
            }
        }
    } else {
        blocking_reasons.push(
            "No linked tradable portfolio selector provided; heuristic candidate ranking cannot be certified without upstream portfolio validation.".into(),
        );
    }

    // Heuristic comparison candidates on matched assumptions (explicitly labeled non-certified heuristic!)
    for (cid, label, ret, vol, stress_pct, turn, sf_mult) in [
        (
            "heuristic_defensive",
            "Defensive surplus sleeve (lower downside risk)",
            0.036,
            0.075,
            0.12,
            0.20_f64.min(max_turnover),
            0.96,
        ),
        (
            "heuristic_balanced",
            "Balanced surplus sleeve (diversified core)",
            0.052,
            0.105,
            0.17,
            0.25_f64.min(max_turnover),
            0.92,
        ),
    ] {
        let est_cost = round_currency(investable_surplus * turn * (cost_bps / 10_000.0), &rep_ccy);
        proposed_candidates.push(AllocationCandidateEvaluation {
            candidate_id: cid.into(),
            label: label.into(),
            evaluation_kind: "heuristic_candidate_ranking".into(),
            expected_return_annual: ret,
            expected_vol_annual: vol,
            worst_stress_loss_reporting: round_currency(investable_surplus * stress_pct, &rep_ccy),
            goal_shortfall_reporting: round_currency(base_shortfall * sf_mult, &rep_ccy),
            turnover_pct: turn,
            estimated_cost_reporting: est_cost,
            feasible: investable_surplus > 0.0 && turn <= max_turnover + 1e-6,
            binding_constraints: binding_constraints.clone(),
        });
    }

    let certified = blocking_reasons.is_empty() && upstream_used;
    let acceptance_blocked = !certified;
    let recommended_id = if certified {
        proposed_candidates
            .iter()
            .find(|c| c.feasible && c.evaluation_kind == "certified_upstream_candidate")
            .map(|c| c.candidate_id.clone())
    } else {
        None
    };

    if acceptance_blocked {
        warnings.push(
            "Proposal acceptance is blocked until all certification checks pass. Nami never silently relaxes constraints, executes trades, or overwrites holdings.".into(),
        );
    }

    let result = GoalAllocationProposalResult {
        manifest: bs.manifest.clone(),
        reporting_currency: rep_ccy,
        objective_stated: objective,
        ranking_methodology: if certified {
            "Certified upstream optimizer candidate compared against matched-assumption heuristic baselines (no automated execution).".into()
        } else {
            "Heuristic candidate ranking only (NOT a proven optimum; acceptance blocked pending upstream certification).".into()
        },
        certified,
        acceptance_blocked,
        blocking_reasons,
        gross_liquid_and_marketable: gross_liquid_mkt,
        protected_reserves_deducted: protected_reserves,
        debt_service_and_card_deducted: debt_and_card,
        dated_goal_earmarks_deducted: dated_earmarks,
        investable_surplus_reporting: investable_surplus,
        locked_and_restricted_excluded: locked_excluded,
        baseline_candidate: baseline,
        proposed_candidates,
        recommended_candidate_id: recommended_id,
        binding_constraints,
        upstream_optimizer_used: upstream_used,
        upstream_optimizer_status: upstream_status,
        upstream_feasibility_status,
        upstream_trade_ready,
        upstream_min_required_turnover,
        upstream_run_manifest,
        warnings,
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    };

    let saved_id = if req.save_run {
        let rid = save_wealth_run(
            state,
            scope,
            WealthRunKind::GoalAllocation,
            "Goal-Aware Allocation Proposal".to_string(),
            result.manifest.clone(),
            serde_json::to_value(req).unwrap_or(Value::Null),
            serde_json::to_value(&result).unwrap_or(Value::Null),
            None,
            ctx,
        )
        .await?;
        Some(rid)
    } else {
        None
    };

    Ok((result, saved_id))
}

// ============================================================================
// Saved Runs, Replay, Comparison, Jobs & Formula-Safe Exports
// ============================================================================

#[allow(clippy::too_many_arguments)]
async fn save_wealth_run(
    state: &AppState,
    scope: &PrincipalScope,
    kind: WealthRunKind,
    label: String,
    manifest: nami_core::personal_wealth::WealthRunManifest,
    input_params: Value,
    result: Value,
    seed: Option<u64>,
    ctx: Option<&RequestContext>,
) -> Result<String, ApiError> {
    let run_id = new_pw_id("pwrun");
    let now = Utc::now();
    let rec = WealthRunRecord {
        run_id: run_id.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        kind,
        label,
        manifest,
        input_params,
        result,
        seed,
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Runs,
            &run_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &serde_json::to_value(&rec).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "personal_wealth.run.save",
            "pw_run",
            Some(run_id.clone()),
            ctx,
        )
        .await;
    Ok(run_id)
}

pub async fn list_saved_runs(
    state: &AppState,
    scope: &PrincipalScope,
    limit: usize,
) -> Result<Vec<WealthRunRecord>, ApiError> {
    load_runs(state, scope, limit).await
}

pub async fn get_saved_run(
    state: &AppState,
    scope: &PrincipalScope,
    run_id: &str,
) -> Result<WealthRunRecord, ApiError> {
    let doc = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Runs,
            run_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
        .ok_or_else(|| ApiError::not_found(format!("Saved run '{run_id}' not found.")))?;
    let mut rec: WealthRunRecord = serde_json::from_value(doc.payload)
        .map_err(|e| ApiError::internal(format!("Corrupt saved run: {e}")))?;
    rec.revision = doc.revision;
    Ok(rec)
}

pub async fn delete_saved_run(
    state: &AppState,
    scope: &PrincipalScope,
    run_id: &str,
    confirm: bool,
    ctx: Option<&RequestContext>,
) -> Result<bool, ApiError> {
    if !confirm {
        return Err(ApiError::unprocessable(
            "Run deletion requires confirm=true.",
        ));
    }
    let deleted = state
        .store
        .pw_delete_doc(
            PersonalWealthCollection::Runs,
            run_id,
            &scope.owner_id,
            &scope.household_id,
            None,
        )
        .await
        .map_err(map_store_error)?;
    if deleted {
        state
            .audit(
                "personal_wealth.run.delete",
                "pw_run",
                Some(run_id.to_string()),
                ctx,
            )
            .await;
    }
    Ok(deleted)
}

pub async fn replay_saved_run(
    state: &AppState,
    scope: &PrincipalScope,
    run_id: &str,
    ctx: Option<&RequestContext>,
) -> Result<Value, ApiError> {
    let saved = get_saved_run(state, scope, run_id).await?;
    match saved.kind {
        WealthRunKind::DeterministicProjection => {
            let mut input: ProjectWealthInput = serde_json::from_value(saved.input_params)
                .map_err(|e| {
                    ApiError::unprocessable(format!("Cannot replay projection inputs: {e}"))
                })?;
            input.save_run = false;
            let (res, _) = project_wealth(state, scope, &input, ctx).await?;
            Ok(
                json!({ "replayed_from": run_id, "kind": "deterministic_projection", "result": res }),
            )
        }
        WealthRunKind::MonteCarloSimulation => {
            let mut cfg: MonteCarloConfig = serde_json::from_value(saved.input_params)
                .map_err(|e| ApiError::unprocessable(format!("Cannot replay MC config: {e}")))?;
            cfg.save_run = false;
            let (res, job, _) = simulate_wealth_paths(state, scope, &cfg, ctx).await?;
            Ok(
                json!({ "replayed_from": run_id, "kind": "monte_carlo_simulation", "job": job, "result": res }),
            )
        }
        WealthRunKind::HouseholdStress => {
            let mut spec: HouseholdStressSpec = serde_json::from_value(saved.input_params)
                .map_err(|e| ApiError::unprocessable(format!("Cannot replay stress spec: {e}")))?;
            spec.save_run = false;
            let (res, _) = stress_household(state, scope, &spec, ctx).await?;
            Ok(json!({ "replayed_from": run_id, "kind": "household_stress", "result": res }))
        }
        WealthRunKind::GoalAllocation => {
            let mut req: GoalAllocationRequest = serde_json::from_value(saved.input_params)
                .map_err(|e| {
                    ApiError::unprocessable(format!("Cannot replay allocation request: {e}"))
                })?;
            req.save_run = false;
            let (res, _) = propose_goal_allocation(state, scope, &req, ctx).await?;
            Ok(json!({ "replayed_from": run_id, "kind": "goal_allocation", "result": res }))
        }
    }
}

pub fn get_job_status(
    state: &AppState,
    scope: &PrincipalScope,
    job_id: &str,
) -> Result<WealthJobStatusRecord, ApiError> {
    let guard = runtime().jobs.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get(&(
            store_key(state),
            scope.owner_id.clone(),
            scope.household_id.clone(),
            job_id.to_string(),
        ))
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("Wealth job '{job_id}' not found.")))
}

pub fn cancel_job(
    state: &AppState,
    scope: &PrincipalScope,
    job_id: &str,
) -> Result<WealthJobStatusRecord, ApiError> {
    let key = (
        store_key(state),
        scope.owner_id.clone(),
        scope.household_id.clone(),
        job_id.to_string(),
    );
    if let Some(flag) = runtime()
        .cancels
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
    {
        flag.store(true, Ordering::Relaxed);
    }
    let mut guard = runtime().jobs.lock().unwrap_or_else(|e| e.into_inner());
    let job = guard
        .get_mut(&key)
        .ok_or_else(|| ApiError::not_found(format!("Wealth job '{job_id}' not found.")))?;
    if matches!(job.state, WealthJobState::Queued | WealthJobState::Running) {
        job.state = WealthJobState::Cancelled;
        job.updated_at = Utc::now();
    }
    Ok(job.clone())
}

/// Export household wealth report in `json`, `markdown`, formula-safe `csv`, or full `backup` format.
pub async fn export_wealth_report(
    state: &AppState,
    scope: &PrincipalScope,
    opts: &WealthQueryOptions,
    format: &str,
    ctx: Option<&RequestContext>,
) -> Result<(String, String, Value), ApiError> {
    let fmt = format.trim().to_ascii_lowercase();
    state
        .audit(
            "personal_wealth.export",
            "pw_export",
            Some(format!("{}:{fmt}", scope.household_id)),
            ctx,
        )
        .await;

    if fmt == "backup" {
        let bundle = state
            .store
            .pw_export_household(&scope.owner_id, &scope.household_id)
            .await
            .map_err(map_store_error)?;
        let text = serde_json::to_string_pretty(&bundle)
            .map_err(|e| ApiError::internal(format!("Serialize backup: {e}")))?;
        return Ok(("application/json; charset=utf-8".into(), text, bundle));
    }

    let overview = compute_overview(state, scope, opts).await?;
    let bs = &overview.balance_sheet;

    match fmt.as_str() {
        "json" => {
            let val = serde_json::to_value(&overview)
                .map_err(|e| ApiError::internal(format!("Serialize overview: {e}")))?;
            let text = serde_json::to_string_pretty(&val)
                .map_err(|e| ApiError::internal(format!("Format JSON: {e}")))?;
            Ok(("application/json; charset=utf-8".into(), text, val))
        }
        "markdown" | "md" => {
            let mut md = String::new();
            let _ = writeln!(
                md,
                "# Nami Wealth Household Report ({})",
                bs.manifest.as_of_date
            );
            let _ = writeln!(
                md,
                "\n**Scope:** {} | **Currency:** {} | **Status:** {}\n",
                bs.scope_label, bs.reporting_currency, bs.subtotal_label
            );
            let _ = writeln!(md, "## Summary\n");
            let _ = writeln!(
                md,
                "- **Gross Assets:** {:.2} {}",
                bs.gross_assets, bs.reporting_currency
            );
            let _ = writeln!(
                md,
                "- **Liabilities:** {:.2} {}",
                bs.liabilities, bs.reporting_currency
            );
            let _ = writeln!(
                md,
                "- **Net Worth:** {:.2} {}",
                bs.net_worth, bs.reporting_currency
            );
            let _ = writeln!(
                md,
                "- **Available Cash (base currency):** {:.2} {}",
                bs.available_cash_after_commitments_base_ccy_only, bs.reporting_currency
            );
            let _ = writeln!(
                md,
                "- **Available Cash (all currencies at spot):** {:.2} {}",
                bs.available_cash_after_commitments_all_ccy_spot, bs.reporting_currency
            );
            let _ = writeln!(
                md,
                "- **Restricted Wealth:** {:.2} {}",
                bs.restricted_wealth, bs.reporting_currency
            );
            let _ = writeln!(md, "\n## Goals\n");
            for g in &overview.goals_summary.assessments {
                let _ = writeln!(
                    md,
                    "- **{}** ({} | priority {}): {:.1}% funded today, gap {:.2} {}, required monthly: {}",
                    g.name,
                    g.status,
                    g.priority,
                    g.native_coverage_pct,
                    g.uncovered_gap_today_native,
                    g.currency,
                    g.required_monthly_contribution_native
                        .map(|v| format!("{v:.2} {}", g.currency))
                        .unwrap_or_else(|| "n/a".into())
                );
            }
            let _ = writeln!(md, "\n---\n_{}_\n", PERSONAL_WEALTH_DISCLAIMER);
            Ok((
                "text/markdown; charset=utf-8".into(),
                md.clone(),
                json!({ "format": "markdown", "markdown": md, "manifest": bs.manifest }),
            ))
        }
        "csv" => {
            let mut csv = String::from("\u{feff}item_id,name,kind,currency,is_liability,liquidity_tier,native_value,reporting_value,risk_modeled,source\n");
            for inc in &bs.inclusions {
                let cells = [
                    sanitize_spreadsheet_cell(&inc.item_id),
                    sanitize_spreadsheet_cell(&inc.name),
                    sanitize_spreadsheet_cell(&format!("{:?}", inc.account_kind)),
                    sanitize_spreadsheet_cell(&inc.currency),
                    inc.is_liability.to_string(),
                    sanitize_spreadsheet_cell(&format!("{:?}", inc.liquidity_tier)),
                    inc.native_value
                        .map(|v| format!("{v:.4}"))
                        .unwrap_or_default(),
                    inc.reporting_value
                        .map(|v| format!("{v:.2}"))
                        .unwrap_or_default(),
                    inc.risk_modeled.to_string(),
                    sanitize_spreadsheet_cell(&inc.source_system),
                ];
                let line = cells
                    .iter()
                    .map(|c| {
                        if c.contains([',', '"', '\n', '\r']) {
                            format!("\"{}\"", c.replace('"', "\"\""))
                        } else {
                            c.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                csv.push_str(&line);
                csv.push('\n');
            }
            Ok((
                "text/csv; charset=utf-8".into(),
                csv.clone(),
                json!({ "format": "csv", "csv": csv, "manifest": bs.manifest }),
            ))
        }
        _ => Err(ApiError::unprocessable(format!(
            "Unsupported export format '{fmt}'; use 'json', 'markdown', 'csv', or 'backup'."
        ))),
    }
}

pub async fn restore_household_backup(
    state: &AppState,
    scope: &PrincipalScope,
    bundle: &Value,
    ctx: Option<&RequestContext>,
) -> Result<PersonalWealthRestoreSummary, ApiError> {
    let summary = state
        .store
        .pw_restore_household(&scope.owner_id, &scope.household_id, bundle)
        .await
        .map_err(map_store_error)?;
    state
        .audit(
            "personal_wealth.restore",
            "pw_household",
            Some(scope.household_id.clone()),
            ctx,
        )
        .await;
    Ok(summary)
}
