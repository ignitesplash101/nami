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

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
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
use nami_data::personal_wealth_store::parse_and_validate_restore_bundle;
use nami_data::validate_document_id;
use nami_math::personal_wealth::{
    analyze_cashflows, compare_plans, compute_household_balance_sheet, compute_liquidity_runway,
    compute_wealth_history_and_waterfall, compute_wealth_insights, evaluate_goals,
    mark_unresolved_sources, run_deterministic_projection, run_household_stress,
    run_long_horizon_monte_carlo, BalanceSheetInput, LinkedPortfolioItem,
};

use crate::context::RequestContext;
use crate::errors::{map_store_error, ApiError};
use crate::personal_wealth_import::{
    classify_account_kind, classify_cashflow, detect_delimiter, infer_day_order,
    infer_decimal_mark, parse_amount, parse_currency_cell, parse_date_cell, parse_delimited,
    parse_month_cell, CurrencyHint, DayOrder, DecimalMark, ParsedAmount,
};
use crate::state::AppState;
use crate::wealth_service;

pub const DEFAULT_PW_OWNER_ID: &str = "admin";
pub const DEFAULT_PW_HOUSEHOLD_ID: &str = "default";
const DEFAULT_STALE_DAYS: i64 = 30;
const MAX_RUNTIME_JOBS: usize = 256;
/// List limit for records that feed a calculation: a silent cut-off would make every total wrong.
const ALL_RECORDS: usize = usize::MAX;
/// Largest preview that still fits one stored document once it is encrypted and encoded.
const MAX_IMPORT_PREVIEW_BYTES: usize = 670_000;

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

const HOUSEHOLD_WRITE_ATTEMPTS: u32 = 5;

/// Read, change and write the household settings. The write only succeeds on the revision that
/// was read; without a caller-supplied revision a lost race is repeated on the fresh record, so
/// two simultaneous changes never overwrite each other.
async fn change_household_config(
    state: &AppState,
    scope: &PrincipalScope,
    expected_revision: Option<u64>,
    change: impl Fn(&mut HouseholdConfigRecord) -> Result<(), ApiError>,
) -> Result<HouseholdConfigRecord, ApiError> {
    let mut attempt = 1;
    loop {
        let mut cfg = load_household_config(state, scope).await?;
        change(&mut cfg)?;
        cfg.owner_id = scope.owner_id.clone();
        cfg.household_id = scope.household_id.clone();
        cfg.updated_at = Utc::now();
        let val = serde_json::to_value(&cfg)
            .map_err(|e| ApiError::internal(format!("Failed to serialize household: {e}")))?;
        let written = state
            .store
            .pw_upsert_doc(
                PersonalWealthCollection::Households,
                &scope.household_id,
                &scope.owner_id,
                &scope.household_id,
                Some(expected_revision.unwrap_or(cfg.revision)),
                &val,
            )
            .await;
        match written {
            Ok(revision) => {
                cfg.revision = revision;
                return Ok(cfg);
            }
            Err(NamiError::Conflict(_))
                if expected_revision.is_none() && attempt < HOUSEHOLD_WRITE_ATTEMPTS =>
            {
                attempt += 1;
            }
            Err(e) => return Err(map_store_error(e)),
        }
    }
}

pub async fn update_household_config(
    state: &AppState,
    scope: &PrincipalScope,
    input: &UpdateHouseholdInput,
    ctx: Option<&RequestContext>,
) -> Result<HouseholdConfigRecord, ApiError> {
    let cfg = change_household_config(state, scope, input.expected_revision, |cfg| {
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
                let norm =
                    normalize_currency(k).map_err(|e| ApiError::unprocessable(e.to_string()))?;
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
        Ok(())
    })
    .await?;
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

/// Positions of the linked portfolios. `unresolved` counts links that could not be read; their
/// value is missing from every total.
#[derive(Debug, Default)]
pub struct LinkedHoldings {
    pub items: Vec<LinkedPortfolioItem>,
    pub warnings: Vec<String>,
    pub unresolved: usize,
}

/// Small typed adapter bridging `wealth_service::evaluate_selector_mtm` into
/// `nami-math::personal_wealth::LinkedPortfolioItem` without duplicating valuation logic.
pub async fn gather_linked_portfolio_items(
    state: &AppState,
    household: &HouseholdConfigRecord,
    as_of_date: NaiveDate,
    reporting_currency: &str,
) -> LinkedHoldings {
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    let mut unresolved = 0_usize;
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

    // `evaluate_selector_mtm` expects USD per 1 unit of currency
    let fx_overrides: HashMap<String, f64> = household
        .manual_fx_per_usd
        .iter()
        .filter(|(_, per_usd)| **per_usd > 0.0)
        .map(|(c, per_usd)| (c.clone(), 1.0 / per_usd))
        .collect();
    let mut queue: VecDeque<UnifiedPortfolioSelector> = selectors.into();
    while let Some(sel) = queue.pop_front() {
        match wealth_service::evaluate_selector_mtm(state, &sel, fx_overrides.clone()).await {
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
            // One unreadable portfolio must not hide the others. Those are valued together again,
            // because holdings they share count once only within one valuation.
            Err(_) if sel.portfolio_ids.len() > 1 => {
                let mut readable = Vec::new();
                let mut unreadable = Vec::new();
                for id in &sel.portfolio_ids {
                    let alone = UnifiedPortfolioSelector {
                        portfolio_ids: vec![id.clone()],
                        ..sel.clone()
                    };
                    let value =
                        wealth_service::evaluate_selector_mtm(state, &alone, fx_overrides.clone());
                    if value.await.is_ok() {
                        readable.push(id.clone());
                    } else {
                        unreadable.push(alone);
                    }
                }
                if unreadable.is_empty() {
                    queue.extend(readable.into_iter().map(|id| UnifiedPortfolioSelector {
                        portfolio_ids: vec![id],
                        ..sel.clone()
                    }));
                } else {
                    queue.extend(unreadable);
                    if !readable.is_empty() {
                        queue.push_back(UnifiedPortfolioSelector {
                            portfolio_ids: readable,
                            ..sel
                        });
                    }
                }
            }
            Err(err) => {
                unresolved += 1;
                let link = match (&sel.group_id, sel.portfolio_ids.first()) {
                    (Some(group), _) => format!("group '{group}'"),
                    (None, Some(id)) => format!("portfolio '{id}'"),
                    (None, None) => "tag filter".to_string(),
                };
                warnings.push(format!(
                    "Linked {link} could not be read, so its value is missing from these totals: {}",
                    err.body
                        .get("detail")
                        .and_then(Value::as_str)
                        .unwrap_or("valuation unavailable")
                ));
            }
        }
    }

    LinkedHoldings {
        items,
        warnings,
        unresolved,
    }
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
            ALL_RECORDS,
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
            ALL_RECORDS,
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
            ALL_RECORDS,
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
            ALL_RECORDS,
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
            ALL_RECORDS,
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
// Create-or-update requests
// ============================================================================

/// Fields of a saved record that only the server sets; all others are also input fields.
const SERVER_MANAGED_FIELDS: [&str; 12] = [
    "record_type",
    "owner_id",
    "household_id",
    "version",
    "linked_expense_entry_id",
    "dedup_key",
    "source_label",
    "archived",
    "schema_version",
    "revision",
    "created_at",
    "updated_at",
];

struct UpsertRequest<I, R> {
    doc_id: String,
    input: I,
    saved: Option<R>,
    revision: u64,
    created_at: DateTime<Utc>,
}

/// Which record an upsert addresses: collection, id field, id prefix for new records, and the
/// `record_type` tag where several kinds share one collection.
struct UpsertTarget {
    collection: PersonalWealthCollection,
    id_field: &'static str,
    id_prefix: &'static str,
    record_type: Option<&'static str>,
}

/// Read a create-or-update request. When the record already exists, fields the caller left out
/// keep their saved value and an explicit null clears them. `refresh` drops saved fields that
/// the supplied ones make outdated.
async fn read_upsert<I: DeserializeOwned, R: DeserializeOwned>(
    state: &AppState,
    scope: &PrincipalScope,
    target: UpsertTarget,
    payload: &Value,
    refresh: fn(&mut Map<String, Value>, &Map<String, Value>),
) -> Result<UpsertRequest<I, R>, ApiError> {
    let supplied = payload
        .as_object()
        .ok_or_else(|| ApiError::unprocessable("Expected a JSON object."))?;
    let requested_id = supplied
        .get(target.id_field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let saved_doc = match requested_id {
        Some(id) => {
            validate_document_id(id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
            state
                .store
                .pw_get_doc(target.collection, id, &scope.owner_id, &scope.household_id)
                .await
                .map_err(map_store_error)?
        }
        None => None,
    };
    let doc_id = requested_id.map_or_else(|| new_pw_id(target.id_prefix), str::to_string);

    let mut fields = Map::new();
    if let Some(ref doc) = saved_doc {
        let saved = doc.payload.as_object().cloned().unwrap_or_default();
        if saved.get("record_type").and_then(Value::as_str) != target.record_type {
            return Err(ApiError::conflict(format!(
                "'{doc_id}' is already used by another kind of record."
            )));
        }
        fields = saved;
        for managed in SERVER_MANAGED_FIELDS {
            fields.remove(managed);
        }
        refresh(&mut fields, supplied);
    }
    fields.extend(supplied.clone());
    let input = serde_json::from_value(Value::Object(fields))
        .map_err(|e| ApiError::unprocessable(format!("Invalid request: {e}")))?;
    let revision = saved_doc.as_ref().map_or(0, |d| d.revision);
    let created_at = saved_doc.as_ref().map_or_else(Utc::now, |d| {
        serde_json::from_value(d.payload["created_at"].clone()).unwrap_or(d.created_at)
    });
    let saved = saved_doc
        .map(|d| serde_json::from_value(d.payload))
        .transpose()
        .map_err(|e| ApiError::internal(format!("Corrupt record '{doc_id}': {e}")))?;
    Ok(UpsertRequest {
        doc_id,
        input,
        saved,
        revision,
        created_at,
    })
}

fn keep_saved_fields(_saved: &mut Map<String, Value>, _supplied: &Map<String, Value>) {}

/// A changed account kind re-derives the settings that follow from it, and a newly stated value
/// replaces the previous one as a whole instead of being mixed with the old price or date.
fn refresh_account_fields(saved: &mut Map<String, Value>, supplied: &Map<String, Value>) {
    let given = |field: &str| supplied.get(field).is_some_and(|v| !v.is_null());
    if given("account_kind") && supplied.get("account_kind") != saved.get("account_kind") {
        for derived in [
            "is_liability",
            "is_future_commitment",
            "quote_basis",
            "liquidity_tier",
            "risk_modeled",
        ] {
            saved.remove(derived);
        }
    }
    let (value, units, price) = (given("reported_value"), given("units"), given("unit_price"));
    if value && !units && !price {
        saved.remove("unit_price");
    }
    let has = |field: &str| {
        supplied
            .get(field)
            .or(saved.get(field))
            .is_some_and(|v| !v.is_null())
    };
    if !value && (units || price) && has("units") && has("unit_price") {
        saved.remove("reported_value");
    }
    if value || units || price {
        let dated = saved
            .get("valuation_as_of")
            .and_then(Value::as_str)
            .and_then(|d| d.parse::<NaiveDate>().ok());
        if let Some(date) = dated {
            saved.insert(
                "valuation_as_of".to_string(),
                json!(date.max(latest_market_date())),
            );
        }
    }
}

fn refresh_entry_fields(saved: &mut Map<String, Value>, supplied: &Map<String, Value>) {
    if supplied.contains_key("date") {
        saved.remove("period_month");
    }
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
    payload: &Value,
    ctx: Option<&RequestContext>,
) -> Result<WealthAccountRecord, ApiError> {
    let request = read_upsert::<UpsertAccountInput, WealthAccountRecord>(
        state,
        scope,
        UpsertTarget {
            collection: PersonalWealthCollection::Accounts,
            id_field: "account_id",
            id_prefix: "pwa",
            record_type: None,
        },
        payload,
        refresh_account_fields,
    )
    .await?;
    let input = &request.input;
    let clean_name = sanitize_text(&input.name, "name")?;
    if clean_name.is_empty() {
        return Err(ApiError::unprocessable("Account name cannot be empty."));
    }
    let currency = normalize_currency(input.currency.as_deref().unwrap_or("JPY"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;

    let account_id = request.doc_id.clone();
    let now = Utc::now();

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
        archived: request.saved.as_ref().is_some_and(|a| a.archived),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: request.created_at,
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
            Some(input.expected_revision.unwrap_or(request.revision)),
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
            Some(expected_revision.unwrap_or(rec.revision)),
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
    // Dated balances outlive the account record and would keep counting in every total.
    let dated_balances = load_snapshots(state, scope)
        .await?
        .iter()
        .filter(|s| !s.archived)
        .flat_map(|s| &s.items)
        .filter(|i| i.account_id.as_deref() == Some(account_id))
        .count();
    if dated_balances > 0 {
        return Err(ApiError::conflict(format!(
            "This account has {dated_balances} dated balance(s) in imported snapshots, which would stay in your totals. Archive the account instead: that removes them too."
        )));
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
    change_household_config(state, scope, None, |_| Ok(()))
        .await
        .map(|cfg| cfg.revision)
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
    /// Import rows that look like transactions already saved from another statement.
    #[serde(default)]
    pub include_probable_duplicates: bool,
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

/// One import row and the 1-based line (or array position) it came from.
struct ImportRow {
    line: usize,
    cells: IndexMap<String, String>,
    /// The row has more filled cells than the header has columns.
    overflow: bool,
}

/// A row that cannot be imported: the issue code and the explanation shown to the user.
type RowError = (&'static str, String);

fn row_issue(
    line: usize,
    severity: &str,
    code: &str,
    message: impl Into<String>,
) -> ImportRowIssue {
    ImportRowIssue {
        row_number: line,
        severity: severity.into(),
        code: code.into(),
        message: message.into(),
    }
}

fn too_many_rows() -> ApiError {
    ApiError::too_large(format!(
        "One import can hold at most {MAX_IMPORT_ROWS} rows. Split the file, for example by month, and import the parts one after another."
    ))
}

fn normalize_header(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace([' ', '-'], "_")
}

fn rows_from_input(input: &ImportPreviewInput) -> Result<(Vec<ImportRow>, String), ApiError> {
    if let Some(ref raw) = input.raw_text {
        if raw.len() > MAX_IMPORT_BYTES {
            return Err(ApiError::too_large(format!(
                "Import payload exceeds maximum size of {} bytes.",
                MAX_IMPORT_BYTES
            )));
        }
        let cleaned = raw
            .trim_start_matches('\u{feff}')
            .trim_start_matches(['\r', '\n'])
            .trim_end();
        if cleaned.trim().is_empty() {
            return Err(ApiError::unprocessable("Import raw_text cannot be empty."));
        }
        // Try structured JSON first if it starts with '[' or '{'
        if cleaned.trim_start().starts_with(['[', '{']) {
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

        let delim = detect_delimiter(cleaned.lines().next().unwrap_or_default());
        let mut records = parse_delimited(cleaned, delim)
            .map_err(ApiError::unprocessable)?
            .into_iter();
        let headers: Vec<String> = records
            .next()
            .map(|r| r.cells.iter().map(|h| normalize_header(h)).collect())
            .unwrap_or_default();
        if records.len() == 0 {
            return Err(ApiError::unprocessable(
                "CSV/TSV import requires a header row and at least one data row.",
            ));
        }
        if records.len() > MAX_IMPORT_ROWS {
            return Err(too_many_rows());
        }
        let mut out = Vec::with_capacity(records.len());
        let mut canon_lines = Vec::with_capacity(records.len() + 1);
        canon_lines.push(headers.join("|"));
        for record in records {
            let mut map = IndexMap::new();
            let mut row_canon = Vec::with_capacity(headers.len());
            for (i, h) in headers.iter().enumerate() {
                let val = record.cells.get(i).cloned().unwrap_or_default();
                if val.chars().count() > MAX_TEXT_FIELD_CHARS {
                    return Err(ApiError::unprocessable(format!(
                        "Cell in column '{h}' exceeds {MAX_TEXT_FIELD_CHARS} characters."
                    )));
                }
                row_canon.push(val.clone());
                map.insert(h.clone(), val);
            }
            canon_lines.push(row_canon.join("|"));
            out.push(ImportRow {
                line: record.line,
                cells: map,
                overflow: record
                    .cells
                    .iter()
                    .skip(headers.len())
                    .any(|c| !c.is_empty()),
            });
        }
        let digest = sha256_hex(canon_lines.join("\n").as_bytes());
        return Ok((out, digest));
    }

    if let Some(ref rows) = input.structured_rows {
        return normalize_json_rows(rows);
    }

    Err(ApiError::unprocessable(
        "Provide either raw_text (CSV/TSV/JSON) or structured_rows for import preview.",
    ))
}

fn normalize_json_rows(rows: &[Value]) -> Result<(Vec<ImportRow>, String), ApiError> {
    if rows.is_empty() {
        return Err(ApiError::unprocessable("Import rows cannot be empty."));
    }
    if rows.len() > MAX_IMPORT_ROWS {
        return Err(too_many_rows());
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut canon = Vec::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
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
            let norm_k = normalize_header(k);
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
        out.push(ImportRow {
            line: idx + 1,
            cells: map,
            overflow: false,
        });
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

const VALUE_COLUMNS: [&str; 5] = [
    "balance",
    "value",
    "reported_value",
    "market_value",
    "amount",
];
const UNIT_COLUMNS: [&str; 3] = ["units", "quantity", "shares"];
const PRICE_COLUMNS: [&str; 3] = ["unit_price", "price", "nav"];
const CASHFLOW_AMOUNT_COLUMNS: [&str; 3] = ["amount", "value", "total"];
const ACCOUNT_ID_COLUMNS: [&str; 3] = ["account_id", "external_key", "external_account_key"];
const BALANCE_DATE_COLUMNS: [&str; 3] = ["date", "as_of_date", "valuation_date"];
const CASHFLOW_DATE_COLUMNS: [&str; 2] = ["date", "tx_date"];
const MONTH_COLUMNS: [&str; 3] = ["month", "period_month", "period"];

/// File-wide conventions that a single cell cannot settle on its own.
struct FileConventions {
    decimal_mark: DecimalMark,
    day_order: DayOrder,
    default_currency: String,
}

impl FileConventions {
    fn infer(rows: &[ImportRow], default_currency: String) -> Self {
        let cells = |columns: &'static [&'static str]| {
            rows.iter().flat_map(move |r| {
                columns
                    .iter()
                    .filter_map(|c| r.cells.get(*c).map(String::as_str))
            })
        };
        Self {
            decimal_mark: infer_decimal_mark(
                cells(&VALUE_COLUMNS)
                    .chain(cells(&UNIT_COLUMNS))
                    .chain(cells(&PRICE_COLUMNS))
                    .chain(cells(&["total", "fee", "fee_amount", "fx_rate"])),
            ),
            day_order: infer_day_order(
                cells(&BALANCE_DATE_COLUMNS)
                    .chain(cells(&["tx_date"]))
                    .chain(cells(&MONTH_COLUMNS)),
            ),
            default_currency,
        }
    }

    fn amount(&self, row: &ImportRow, columns: &[&str]) -> Result<Option<ParsedAmount>, RowError> {
        first_col(&row.cells, columns)
            .map(|cell| parse_amount(cell, self.decimal_mark))
            .transpose()
            .map(Option::flatten)
            .map_err(|e| ("unreadable_amount", e))
    }

    /// The currency the row states, from its currency column or from inside its amounts.
    fn stated_currency(
        &self,
        row: &ImportRow,
        amounts: &[&Option<ParsedAmount>],
    ) -> Result<Option<String>, RowError> {
        let mut stated = first_col(&row.cells, &["currency", "ccy"])
            .map(parse_currency_cell)
            .transpose()
            .map_err(|e| ("unsupported_currency", e))?;
        for hint in amounts
            .iter()
            .filter_map(|a| a.as_ref().and_then(|a| a.currency.as_ref()))
        {
            match (hint, &stated) {
                (CurrencyHint::Code(code), Some(current)) if code != current => {
                    return Err((
                        "currency_mismatch",
                        format!("the amount is written in {code} but the row says {current}"),
                    ));
                }
                (CurrencyHint::Code(code), _) => stated = Some(code.clone()),
                (CurrencyHint::Dollar, current) => {
                    let currency = current.as_ref().unwrap_or(&self.default_currency);
                    if !matches!(currency.as_str(), "USD" | "SGD" | "HKD" | "CAD" | "AUD") {
                        return Err((
                            "currency_mismatch",
                            format!("the amount is written with '$' but its currency would be {currency}; add a currency column"),
                        ));
                    }
                }
            }
        }
        Ok(stated)
    }
}

/// Which side of the balance sheet a row states, when it does.
fn stated_liability(row: &ImportRow, kind: Option<WealthAccountKind>) -> Option<bool> {
    let flag = first_col(&row.cells, &["is_liability"]).map(|v| v.eq_ignore_ascii_case("true"));
    match (flag, kind) {
        (Some(true), _) => Some(true),
        (_, Some(k)) => Some(k.is_default_liability()),
        (flag, None) => flag,
    }
}

fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Lower-case letters and digits of any script; everything else becomes `_`.
fn slug(text: &str) -> String {
    text.trim()
        .chars()
        .flat_map(|c| {
            let keep = c.is_alphanumeric();
            c.to_lowercase().map(move |l| if keep { l } else { '_' })
        })
        .collect()
}

fn has_lot_key(a: &WealthAccountRecord) -> bool {
    a.source_lineage
        .lot_key
        .as_deref()
        .is_some_and(|k| !k.trim().is_empty())
}

fn base_key_of(a: &WealthAccountRecord) -> &str {
    a.source_lineage
        .external_account_key
        .as_deref()
        .unwrap_or(&a.account_id)
}

/// One readable balance row, before it is matched to a saved account.
struct BalanceRow<'a> {
    source: &'a ImportRow,
    index: usize,
    /// Label of the account the row belongs to.
    account_label: &'a str,
    /// Position inside that account, when the row names one.
    holding: Option<&'a str>,
    ticker: Option<&'a str>,
    explicit_id: Option<&'a str>,
    currency: Option<String>,
    category: &'a str,
    kind: Option<WealthAccountKind>,
    liability: Option<bool>,
    date: Option<NaiveDate>,
    units: Option<f64>,
    unit_price: Option<f64>,
    value: Option<f64>,
    base_key: String,
    lot_key: Option<String>,
    /// The lot key was derived from the position's name, not given by the file.
    derived_lot: bool,
}

impl<'a> BalanceRow<'a> {
    fn parse(
        source: &'a ImportRow,
        index: usize,
        conventions: &FileConventions,
    ) -> Result<Self, RowError> {
        let row = &source.cells;
        if source.overflow {
            return Err((
                "column_mismatch",
                "the row has more cells than the header; put quotes around amounts such as \"1,200,000\"".into(),
            ));
        }
        let account_label = first_col(row, &["account", "name", "holding", "asset", "security"])
            .ok_or(("missing_name", "the row has no account or name".to_string()))?;
        let units = conventions.amount(source, &UNIT_COLUMNS)?;
        let unit_price = conventions.amount(source, &PRICE_COLUMNS)?;
        let value = conventions.amount(source, &VALUE_COLUMNS)?;
        let currency = conventions.stated_currency(source, &[&unit_price, &value])?;
        let date = first_col(row, &BALANCE_DATE_COLUMNS)
            .map(|d| parse_date_cell(d, conventions.day_order))
            .transpose()
            .map_err(|e| ("unrecognized_date", e))?;
        let category = first_col(
            row,
            &["category", "account_kind", "kind", "asset_class", "type"],
        )
        .unwrap_or("");
        let kind = classify_account_kind(category);
        let explicit_id = first_col(row, &ACCOUNT_ID_COLUMNS);
        let holding = ["holding", "security", "asset", "name"]
            .iter()
            .filter_map(|c| first_col(row, &[c]))
            .find(|h| explicit_id.is_some() || name_key(h) != name_key(account_label));
        Ok(Self {
            source,
            index,
            account_label,
            holding,
            ticker: first_col(row, &["ticker", "symbol"]),
            explicit_id,
            currency,
            category,
            kind,
            liability: stated_liability(source, kind),
            date,
            units: units.map(|a| a.value),
            unit_price: unit_price.map(|a| a.value),
            value: value.map(|a| a.value),
            base_key: String::new(),
            lot_key: first_col(row, &["lot_key", "lot"]).map(ToString::to_string),
            derived_lot: false,
        })
    }

    fn is_aggregate(&self) -> bool {
        first_col(&self.source.cells, &["is_aggregate", "row_type"])
            .is_some_and(|v| v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("total"))
            || looks_like_aggregate_label(self.account_label)
            || looks_like_aggregate_label(self.category)
    }

    fn full_key(&self) -> String {
        match &self.lot_key {
            Some(lot) => format!("{}::{lot}", self.base_key),
            None => self.base_key.clone(),
        }
    }

    fn position_label(&self) -> Option<&'a str> {
        self.holding.or(self.ticker)
    }

    fn display_name(&self) -> String {
        let position = if self.derived_lot {
            self.position_label()
        } else {
            self.holding.filter(|_| self.lot_key.is_some())
        };
        match position {
            Some(p) if name_key(p) != name_key(self.account_label) => {
                format!("{} - {p}", self.account_label)
            }
            _ => self.account_label.to_string(),
        }
    }

    fn is_position(&self, a: &WealthAccountRecord) -> bool {
        self.ticker
            .zip(a.ticker.as_deref())
            .is_some_and(|(mine, theirs)| mine.eq_ignore_ascii_case(theirs))
            || self
                .holding
                .is_some_and(|h| name_key(h) == name_key(&a.name))
            || name_key(&self.display_name()) == name_key(&a.name)
    }
}

/// Saved accounts indexed the ways an import row can refer to them.
struct SavedAccounts<'a> {
    by_key: HashMap<String, &'a WealthAccountRecord>,
    lots_by_base: HashMap<&'a str, Vec<&'a WealthAccountRecord>>,
    by_name: HashMap<String, Vec<&'a WealthAccountRecord>>,
    archived_by_id: HashMap<&'a str, &'a WealthAccountRecord>,
}

impl<'a> SavedAccounts<'a> {
    fn new(accounts: &'a [WealthAccountRecord]) -> Self {
        let mut saved = Self {
            by_key: HashMap::new(),
            lots_by_base: HashMap::new(),
            by_name: HashMap::new(),
            archived_by_id: HashMap::new(),
        };
        for a in accounts {
            if a.archived {
                saved.archived_by_id.insert(a.account_id.as_str(), a);
                continue;
            }
            let base = base_key_of(a);
            match &a.source_lineage.lot_key {
                Some(lot) if has_lot_key(a) => {
                    saved.by_key.insert(format!("{base}::{lot}"), a);
                    saved.lots_by_base.entry(base).or_default().push(a);
                }
                _ => {
                    saved.by_key.insert(base.to_string(), a);
                    saved.by_name.entry(name_key(&a.name)).or_default().push(a);
                }
            }
            saved.by_key.insert(a.account_id.clone(), a);
        }
        saved
    }

    /// Match by name, for rows whose key is not already saved.
    fn find_by_name(
        &self,
        row: &BalanceRow<'_>,
        default_currency: &str,
    ) -> Result<Option<&'a WealthAccountRecord>, RowError> {
        let currency = row.currency.as_deref().unwrap_or(default_currency);
        let mut candidates: Vec<&WealthAccountRecord> = self
            .by_name
            .get(&name_key(row.account_label))
            .into_iter()
            .flatten()
            .copied()
            .filter(|a| a.currency == currency)
            .filter(|a| {
                row.liability
                    .is_none_or(|side| side == a.effective_is_liability())
            })
            // An account that already carries another provider id is a different account.
            .filter(|a| {
                let key = base_key_of(a);
                row.explicit_id.is_none() || key == a.account_id || key.starts_with("imp_")
            })
            .collect();
        match candidates.len() {
            0 | 1 => Ok(candidates.pop()),
            _ => Err((
                "ambiguous_account",
                format!(
                    "{} saved accounts are named '{}'; add an account_id column to say which one this is",
                    candidates.len(),
                    row.account_label
                ),
            )),
        }
    }

    fn find(
        &self,
        row: &BalanceRow<'_>,
        default_currency: &str,
    ) -> Result<Option<&'a WealthAccountRecord>, RowError> {
        let by_key = self.by_key.get(&row.full_key()).copied();
        if row.lot_key.is_some() {
            let lots = self.lots_by_base.get(row.base_key.as_str());
            return Ok(by_key.or_else(|| {
                let mut same = lots?
                    .iter()
                    .filter(|a| row.derived_lot && row.is_position(a));
                same.next().copied().filter(|_| same.next().is_none())
            }));
        }
        if row.explicit_id.is_some() {
            return match by_key {
                Some(found) => Ok(Some(found)),
                None => self.find_by_name(row, default_currency),
            };
        }
        // Names come first: a saved account may have been renamed onto another row's old key.
        Ok(self.find_by_name(row, default_currency)?.or(by_key))
    }

    fn same_name_on_other_side(&self, row: &BalanceRow<'_>, currency: &str) -> bool {
        row.liability.is_some_and(|side| {
            self.by_name
                .get(&name_key(row.account_label))
                .into_iter()
                .flatten()
                .any(|a| a.currency == currency && a.effective_is_liability() != side)
        })
    }
}

/// Give every row its account key and, where one account holds several positions, a lot key.
fn assign_keys(rows: &mut [BalanceRow<'_>], saved: &SavedAccounts<'_>, default_currency: &str) {
    for row in rows.iter_mut() {
        row.base_key = match row.explicit_id {
            Some(id) => id.to_string(),
            None => {
                let currency = row.currency.as_deref().unwrap_or(default_currency);
                let key = format!(
                    "imp_{}_{}",
                    slug(row.account_label),
                    currency.to_ascii_lowercase()
                );
                // An asset and a debt with the same name must not share a key.
                let saved_side = saved.by_key.get(&key).map(|a| a.effective_is_liability());
                match (row.liability, saved_side) {
                    (Some(true), None | Some(false)) => format!("{key}_liability"),
                    (Some(false), Some(true)) => format!("{key}_asset"),
                    _ => key,
                }
            }
        };
    }
    let mut labels: HashMap<String, HashSet<Option<String>>> = HashMap::new();
    for row in rows.iter() {
        labels
            .entry(row.base_key.clone())
            .or_default()
            .insert(row.position_label().map(name_key));
    }
    for row in rows.iter_mut().filter(|r| r.lot_key.is_none()) {
        let several_positions = labels[&row.base_key].len() > 1;
        if several_positions || saved.lots_by_base.contains_key(row.base_key.as_str()) {
            let currency = row.currency.as_deref().unwrap_or(default_currency);
            row.lot_key = row
                .position_label()
                .map(|p| format!("{}_{}", slug(p), currency.to_ascii_lowercase()));
            row.derived_lot = row.lot_key.is_some();
        }
    }
}

/// An account saved as one balance becomes one of its holdings once a file lists several,
/// so the old total is not counted on top of the new positions.
fn adopt_undivided_account<'a>(
    rows: &[BalanceRow<'_>],
    saved: &SavedAccounts<'a>,
    default_currency: &str,
) -> HashMap<usize, &'a WealthAccountRecord> {
    let mut adopted = HashMap::new();
    let mut bases: Vec<&str> = rows.iter().map(|r| r.base_key.as_str()).collect();
    bases.sort_unstable();
    bases.dedup();
    for base in bases {
        let group: Vec<&BalanceRow<'_>> = rows.iter().filter(|r| r.base_key == base).collect();
        if group
            .iter()
            .any(|r| !r.derived_lot || saved.by_key.contains_key(&r.full_key()))
        {
            continue;
        }
        let undivided = saved
            .by_key
            .get(base)
            .copied()
            .or_else(|| saved.find_by_name(group[0], default_currency).ok()?)
            .filter(|a| !has_lot_key(a));
        let Some(undivided) = undivided else {
            continue;
        };
        let same_position = group.iter().find(|r| r.is_position(undivided));
        if let Some(row) = same_position.or(group.first()) {
            adopted.insert(row.index, undivided);
        }
    }
    adopted
}

struct ImportContext<'a> {
    scope: &'a PrincipalScope,
    source_label: &'a str,
    as_of: NaiveDate,
    now: DateTime<Utc>,
}

/// Build the account a row proposes: the saved record with only the supplied cells replaced,
/// or a new record.
fn merge_balance_row(
    row: &BalanceRow<'_>,
    saved: Option<&WealthAccountRecord>,
    currency: &str,
    ctx: &ImportContext<'_>,
    diff: &mut ImportDiffSummary,
) -> WealthAccountRecord {
    let ImportContext {
        scope,
        source_label,
        as_of,
        now,
    } = *ctx;
    let cells = &row.source.cells;
    let line = row.source.line;
    let mut acct = match saved {
        Some(prev) => prev.clone(),
        None => {
            let negative = row.value.is_some_and(|v| v < 0.0);
            let kind = row.kind.unwrap_or(match row.liability {
                Some(true) => WealthAccountKind::ManualLiability,
                None if negative => WealthAccountKind::ManualLiability,
                _ => WealthAccountKind::ManualAsset,
            });
            WealthAccountRecord {
                account_id: format!("pwa_{}", &sha256_hex(row.full_key().as_bytes())[..10]),
                owner_id: scope.owner_id.clone(),
                household_id: scope.household_id.clone(),
                name: row.display_name(),
                institution_label: None,
                account_kind: kind,
                entity_scope: EntityScope::Household,
                member_label: None,
                currency: currency.to_string(),
                is_liability: row.liability.unwrap_or(kind.is_default_liability()),
                is_future_commitment: kind.is_future_commitment(),
                units: None,
                quote_basis: QuoteBasis::ValueOnly,
                unit_price: None,
                reported_value: None,
                ticker: None,
                valuation_source: source_label.to_string(),
                valuation_as_of: Some(row.date.unwrap_or(as_of)),
                liquidity_tier: kind.default_liquidity(),
                available_from_date: None,
                maturity_date: None,
                restrictions: vec![],
                tax_wrapper: None,
                locked: false,
                risk_modeled: import_kind_is_risk_modeled(kind),
                mortgage_terms: None,
                source_lineage: SourceLineage {
                    source_system: source_label.to_string(),
                    ..Default::default()
                },
                tags: vec![],
                notes: None,
                archived: false,
                schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
                revision: 1,
                created_at: now,
                updated_at: now,
            }
        }
    };

    if let Some(prev) = saved {
        let was_liability = prev.effective_is_liability();
        if row.liability.is_some_and(|side| side != was_liability) {
            diff.conflicts.push(ImportConflict {
                key: row.base_key.clone(),
                field: "is_liability".into(),
                existing_value: was_liability.to_string(),
                proposed_value: (!was_liability).to_string(),
                reason: "The file lists this account on the other side of the balance sheet. The saved kind was kept; edit the account if the file is right.".into(),
            });
        } else if let Some(kind) = row.kind.filter(|k| *k != prev.account_kind) {
            if prev.liquidity_tier == prev.account_kind.default_liquidity() {
                acct.liquidity_tier = kind.default_liquidity();
            }
            if prev.risk_modeled == import_kind_is_risk_modeled(prev.account_kind) {
                acct.risk_modeled = import_kind_is_risk_modeled(kind);
            }
            acct.account_kind = kind;
            acct.is_future_commitment = kind.is_future_commitment();
        }
        let base = base_key_of(prev);
        if base == prev.account_id || base.starts_with("imp_") || row.explicit_id == Some(base) {
            acct.source_lineage.external_account_key = Some(row.base_key.clone());
        }
        if row.lot_key.is_some() && !has_lot_key(prev) {
            acct.name = row.display_name();
        }
        if prev.archived {
            acct.archived = false;
            diff.issues.push(row_issue(
                line,
                "warning",
                "restores_archived_account",
                format!(
                    "'{}' is archived; importing this row restores it.",
                    prev.name
                ),
            ));
        }
    } else {
        acct.source_lineage.external_account_key = Some(row.base_key.clone());
    }
    if row.lot_key.is_some() && !(saved.is_some_and(has_lot_key)) {
        acct.source_lineage.lot_key = row.lot_key.clone();
    }

    let text = |names: &[&str]| first_col(cells, names).map(ToString::to_string);
    if let Some(v) = text(&["institution", "broker", "provider"]) {
        acct.institution_label = Some(v);
    }
    if let Some(v) = text(&["member", "owner_label"]) {
        acct.member_label = Some(v);
    }
    if let Some(v) = text(&["tax_wrapper", "wrapper"]) {
        acct.tax_wrapper = Some(v);
    }
    if let Some(v) = text(&["ticker", "symbol"]) {
        acct.ticker = Some(v.to_ascii_uppercase());
    }
    if let Some(v) = text(&["tags"]) {
        acct.tags = v
            .split(';')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToString::to_string)
            .collect();
    }
    let stated_basis = first_col(cells, &["quote_basis", "basis"]).map(|qb| {
        if qb.contains("10000") || qb.contains("10k") {
            QuoteBasis::Per10000Units
        } else if qb.contains("unit") {
            QuoteBasis::PerUnit
        } else if qb.contains("face") {
            QuoteBasis::FaceValue
        } else {
            QuoteBasis::ValueOnly
        }
    });

    let units = row.units.or(acct.units);
    let unit_price = row.unit_price.or(acct.unit_price);
    let priced = (row.units.is_some() || row.unit_price.is_some())
        && units.is_some()
        && unit_price.is_some();
    if row.value.is_some() || priced {
        let saved_basis = acct.quote_basis;
        if priced && row.unit_price.is_none() && row.value.is_none() {
            diff.issues.push(row_issue(
                line,
                "warning",
                "saved_price_reused",
                "The row has units but no price; the price saved earlier is used.",
            ));
        }
        // A saved price or unit count must not outvote the value the file reports.
        let restated = row.value.is_none() || row.units.is_some() && row.unit_price.is_some();
        acct.units = if restated { units } else { row.units };
        acct.unit_price = if restated { unit_price } else { row.unit_price };
        acct.reported_value = row.value;
        acct.quote_basis = stated_basis.unwrap_or(match saved_basis {
            _ if !restated => match saved_basis {
                QuoteBasis::FaceValue => QuoteBasis::FaceValue,
                _ => QuoteBasis::ValueOnly,
            },
            QuoteBasis::PerUnit | QuoteBasis::Per10000Units if saved.is_some() => saved_basis,
            _ if acct.account_kind == WealthAccountKind::MutualFundPer10k => {
                QuoteBasis::Per10000Units
            }
            _ => QuoteBasis::PerUnit,
        });
        if acct.effective_is_liability() {
            acct.reported_value = acct.reported_value.map(f64::abs);
        }
        acct.valuation_source = source_label.to_string();
        acct.valuation_as_of = Some(row.date.unwrap_or(as_of));
    } else {
        if saved.is_none() {
            acct.units = row.units;
            acct.unit_price = row.unit_price;
        }
        diff.issues.push(row_issue(
            line,
            "warning",
            "no_value",
            if saved.is_some() {
                "The row has no value; the saved value and its date were kept."
            } else {
                "The row has no value; the account is added with an unknown value."
            },
        ));
    }
    acct.updated_at = now;
    acct
}

fn import_kind_is_risk_modeled(kind: WealthAccountKind) -> bool {
    matches!(
        kind,
        WealthAccountKind::Equity
            | WealthAccountKind::BrokerageInvestment
            | WealthAccountKind::MutualFundPer10k
            | WealthAccountKind::DigitalAsset
    )
}

fn signed_native_value(a: &WealthAccountRecord) -> f64 {
    let value = a.native_valuation().unwrap_or(0.0);
    if a.effective_is_liability() {
        -value
    } else {
        value
    }
}

/// What an account or holdings file would change.
struct BalanceImport {
    accounts: Vec<WealthAccountRecord>,
    items: Vec<SnapshotItem>,
    control_totals: Vec<ControlTotalEntry>,
    removal_ids: Vec<String>,
    as_of: NaiveDate,
}

fn preview_balance_rows(
    input: &ImportPreviewInput,
    rows: &[ImportRow],
    conventions: &FileConventions,
    saved_accounts: &[WealthAccountRecord],
    scope: &PrincipalScope,
    now: DateTime<Utc>,
    diff: &mut ImportDiffSummary,
) -> BalanceImport {
    let source_label = if input.source_label.is_empty() {
        "import"
    } else {
        input.source_label.as_str()
    };
    let saved = SavedAccounts::new(saved_accounts);
    for a in saved_accounts.iter().filter(|a| !a.archived) {
        if a.native_valuation().is_some() {
            *diff
                .currency_before_totals
                .entry(a.currency.clone())
                .or_insert(0.0) += signed_native_value(a);
        }
    }
    diff.currency_after_totals = diff.currency_before_totals.clone();

    let refuse = |diff: &mut ImportDiffSummary, line: usize, (code, message): RowError| {
        diff.skipped_rows += 1;
        diff.issues.push(row_issue(
            line,
            "error",
            code,
            format!("Not imported: {message}."),
        ));
    };

    let mut parsed: Vec<BalanceRow<'_>> = Vec::with_capacity(rows.len());
    for (index, source) in rows.iter().enumerate() {
        match BalanceRow::parse(source, index, conventions) {
            Ok(row) => parsed.push(row),
            Err(e) => refuse(diff, source.line, e),
        }
    }
    let (totals, mut parsed): (Vec<_>, Vec<_>) =
        parsed.into_iter().partition(BalanceRow::is_aggregate);
    let as_of = input
        .balance_as_of_date
        .or_else(|| parsed.iter().filter_map(|r| r.date).max())
        .unwrap_or_else(latest_market_date);
    let currency_or_default = |stated: &Option<String>| {
        stated
            .clone()
            .unwrap_or_else(|| conventions.default_currency.clone())
    };

    let mut control_totals = Vec::new();
    for row in &totals {
        if let Some(v) = row.value {
            control_totals.push(ControlTotalEntry {
                label: row.account_label.to_string(),
                category: row.category.to_string(),
                reported_total: v,
                currency: currency_or_default(&row.currency),
                as_of_date: Some(row.date.unwrap_or(as_of)),
            });
        }
        diff.warnings.push(format!(
            "Row {} ('{}') detected as aggregate/control total; used strictly for verification, never summed.",
            row.source.line, row.account_label
        ));
    }

    assign_keys(&mut parsed, &saved, &conventions.default_currency);
    let mut newest: HashMap<String, (NaiveDate, usize)> = HashMap::new();
    for row in &parsed {
        let date = row.date.unwrap_or(as_of);
        let slot = newest.entry(row.full_key()).or_insert((date, 0));
        match date.cmp(&slot.0) {
            std::cmp::Ordering::Greater => *slot = (date, 1),
            std::cmp::Ordering::Equal => slot.1 += 1,
            std::cmp::Ordering::Less => {}
        }
    }
    parsed.retain(|row| {
        let (date, count) = newest[&row.full_key()];
        if row.date.unwrap_or(as_of) < date {
            diff.skipped_rows += 1;
            diff.issues.push(row_issue(
                row.source.line,
                "info",
                "older_row_in_file",
                format!("Not used: the file also has a newer balance for this account, dated {date}."),
            ));
            return false;
        }
        if count > 1 {
            refuse(
                diff,
                row.source.line,
                (
                    "duplicate_account_row",
                    format!(
                        "{count} rows describe '{}' and nothing tells them apart; add an account_id, holding, or lot_key column",
                        row.display_name()
                    ),
                ),
            );
            return false;
        }
        true
    });
    let adopted = adopt_undivided_account(&parsed, &saved, &conventions.default_currency);

    let ctx = ImportContext {
        scope,
        source_label,
        as_of,
        now,
    };
    let mut accounts = Vec::new();
    let mut items = Vec::new();
    let mut itemized_by_currency: HashMap<String, f64> = HashMap::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut general_assets = 0_usize;
    for row in &parsed {
        let line = row.source.line;
        let found = match adopted.get(&row.index) {
            Some(prev) => Some(*prev),
            None => match saved.find(row, &conventions.default_currency) {
                Ok(found) => found,
                Err(e) => {
                    refuse(diff, line, e);
                    continue;
                }
            },
        };
        if let Some(prev) = found {
            if !seen_ids.insert(prev.account_id.clone()) {
                refuse(
                    diff,
                    line,
                    (
                        "duplicate_account_row",
                        format!("another row already updates '{}'", prev.name),
                    ),
                );
                continue;
            }
            if let Some(ccy) = row.currency.as_ref().filter(|c| **c != prev.currency) {
                diff.conflicts.push(ImportConflict {
                    key: row.base_key.clone(),
                    field: "currency".into(),
                    existing_value: prev.currency.clone(),
                    proposed_value: ccy.clone(),
                    reason: "Imported currency differs from existing account currency.".into(),
                });
                refuse(
                    diff,
                    line,
                    (
                        "currency_mismatch",
                        format!(
                            "the row is in {ccy} but '{}' is kept in {}",
                            prev.name, prev.currency
                        ),
                    ),
                );
                continue;
            }
        }
        let currency = match found {
            Some(prev) => {
                if row.currency.is_none() && prev.currency != conventions.default_currency {
                    diff.issues.push(row_issue(
                        line,
                        "warning",
                        "currency_from_saved_account",
                        format!(
                            "The row has no currency; read as {}, the currency of the saved account.",
                            prev.currency
                        ),
                    ));
                }
                prev.currency.clone()
            }
            None => currency_or_default(&row.currency),
        };
        let archived = match found {
            Some(_) => None,
            None => {
                let id = format!("pwa_{}", &sha256_hex(row.full_key().as_bytes())[..10]);
                saved
                    .archived_by_id
                    .get(id.as_str())
                    .copied()
                    .filter(|a| a.currency == currency)
            }
        };
        if !row.category.is_empty() && row.kind.is_none() {
            diff.issues.push(row_issue(
                line,
                "warning",
                "unrecognized_category",
                format!(
                    "Category '{}' was not recognised; {}.",
                    row.category,
                    if found.is_some() {
                        "the saved account kind was kept"
                    } else {
                        "the account is added as a general asset or liability"
                    }
                ),
            ));
        }
        if found.is_none() && saved.same_name_on_other_side(row, &currency) {
            diff.issues.push(row_issue(
                line,
                "warning",
                "same_name_other_side",
                format!(
                    "A saved account with the same name is {}; this row is added as a separate {}.",
                    if row.liability == Some(true) {
                        "an asset"
                    } else {
                        "a debt"
                    },
                    if row.liability == Some(true) {
                        "debt"
                    } else {
                        "asset"
                    },
                ),
            ));
        }
        let acct = merge_balance_row(row, found.or(archived), &currency, &ctx, diff);
        if found.is_none() && row.kind.is_none() && !acct.effective_is_liability() {
            general_assets += 1;
        }

        let after = signed_native_value(&acct);
        *itemized_by_currency.entry(currency.clone()).or_insert(0.0) += after;
        items.push(SnapshotItem {
            item_id: format!("si_{}_{}", row.index, acct.account_id),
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

        let before = found.map_or(0.0, signed_native_value);
        if let Some(prev) = found {
            let stated_date = row.date.or(input.balance_as_of_date);
            let older = stated_date
                .zip(prev.valuation_as_of)
                .filter(|(stated, saved)| stated < saved && acct.valuation_as_of == Some(*stated));
            if let Some((_, saved_date)) = older {
                diff.unchanged += 1;
                diff.issues.push(row_issue(
                    line,
                    "warning",
                    "older_than_saved_balance",
                    format!(
                        "'{}' already has a balance dated {saved_date}; this older one is added to history only.",
                        prev.name
                    ),
                ));
                continue;
            }
        }
        let delta = round_currency(after - before, &currency);
        let unchanged = found.is_some() && delta.abs() <= 1e-6;
        if found.is_none() {
            diff.additions += 1;
        } else if unchanged {
            diff.unchanged += 1;
        } else {
            diff.updates += 1;
        }
        *diff
            .currency_after_totals
            .entry(currency.clone())
            .or_insert(0.0) += delta;
        diff.account_deltas.push(ImportAccountDelta {
            account_key: row.full_key(),
            account_name: acct.name.clone(),
            currency: currency.clone(),
            before_value: round_currency(before, &currency),
            after_value: round_currency(after, &currency),
            delta_value: delta,
            action: if found.is_none() {
                "add"
            } else if unchanged {
                "unchanged"
            } else {
                "update"
            }
            .into(),
        });
        accounts.push(acct);
    }
    if general_assets > 0 {
        diff.warnings.push(format!(
            "{general_assets} new account(s) have no recognised category and are added as general assets, which do not count as cash. Add a category column such as bank_cash or equity to change that."
        ));
    }

    for ct in &control_totals {
        let item_sum = *itemized_by_currency.get(&ct.currency).unwrap_or(&0.0);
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

    // Partial imports never remove absent entries, and a row that could not be read is not
    // evidence that its account is gone.
    let mut removal_ids = Vec::new();
    if input.allow_removals_proposal {
        let unread = diff.issues.iter().filter(|i| i.severity == "error").count();
        if unread > 0 {
            diff.warnings.push(format!(
                "No removals are proposed because {unread} row(s) could not be read. Fix them and preview again."
            ));
        } else {
            removal_ids = saved_accounts
                .iter()
                .filter(|a| !a.archived && !seen_ids.contains(&a.account_id))
                .map(|a| a.account_id.clone())
                .collect();
            for a in saved_accounts
                .iter()
                .filter(|a| removal_ids.contains(&a.account_id))
            {
                let before = round_currency(signed_native_value(a), &a.currency);
                diff.account_deltas.push(ImportAccountDelta {
                    account_key: base_key_of(a).to_string(),
                    account_name: a.name.clone(),
                    currency: a.currency.clone(),
                    before_value: before,
                    after_value: 0.0,
                    delta_value: -before,
                    action: "remove".into(),
                });
            }
        }
        diff.proposed_removals = removal_ids.len();
    }

    BalanceImport {
        accounts,
        items,
        control_totals,
        removal_ids,
        as_of,
    }
}

/// Identity of a transaction as a statement shows it, used to notice that two overlapping
/// statements list the same one.
fn transaction_fingerprint(e: &CashflowEntryRecord) -> String {
    let text = e
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or(&e.category);
    format!(
        "{}|{}|{}|{}",
        e.date,
        e.currency,
        round_currency(e.amount, &e.currency),
        name_key(text)
    )
}

/// Identity of a monthly total: a later file replaces the total saved for the same month,
/// category, and direction.
fn summary_fingerprint(e: &CashflowEntryRecord) -> String {
    format!(
        "{}|{}|{:?}|{:?}|{}|{}",
        e.period_month.as_deref().unwrap_or_default(),
        e.currency,
        e.entity_scope,
        e.kind,
        name_key(&e.category),
        name_key(e.description.as_deref().unwrap_or_default())
    )
}

fn has_transaction_id(e: &CashflowEntryRecord) -> bool {
    e.dedup_key
        .as_deref()
        .is_some_and(|k| k.starts_with("txid::"))
}

#[allow(clippy::too_many_arguments)]
fn preview_cashflow_rows(
    input: &ImportPreviewInput,
    rows: &[ImportRow],
    conventions: &FileConventions,
    saved: &[CashflowEntryRecord],
    rules: &[CashflowRuleRecord],
    normalized_digest: &str,
    scope: &PrincipalScope,
    now: DateTime<Utc>,
    diff: &mut ImportDiffSummary,
) -> Vec<CashflowEntryRecord> {
    let is_summary = input.data_shape == ImportDataShape::MonthlyCategorySummary;
    let signed_file = rows.iter().any(
        |r| matches!(conventions.amount(r, &CASHFLOW_AMOUNT_COLUMNS), Ok(Some(a)) if a.value < 0.0),
    );
    let active = || saved.iter().filter(|c| !c.archived);
    let mut known_keys: HashSet<String> = active().filter_map(|c| c.dedup_key.clone()).collect();
    let itemized_months: HashSet<String> = active()
        .filter(|c| !c.is_summary_row)
        .map(|c| {
            c.period_month
                .clone()
                .unwrap_or_else(|| c.date.format("%Y-%m").to_string())
        })
        .collect();
    let mut unmatched_saved: HashMap<String, Vec<&CashflowEntryRecord>> = HashMap::new();
    for c in active().filter(|c| c.is_summary_row == is_summary) {
        let key = if is_summary {
            summary_fingerprint(c)
        } else {
            transaction_fingerprint(c)
        };
        unmatched_saved.entry(key).or_default().push(c);
    }

    let mut proposed = Vec::new();
    for (idx, source) in rows.iter().enumerate() {
        let line = source.line;
        let mut entry = match parse_cashflow_row(
            input,
            source,
            idx,
            conventions,
            signed_file,
            normalized_digest,
            scope,
            now,
        ) {
            Ok((entry, review_reason)) => {
                if let Some(reason) = review_reason {
                    diff.issues.push(row_issue(
                        line,
                        "warning",
                        "needs_review",
                        format!("Please check: {reason}."),
                    ));
                }
                entry
            }
            Err((code, message)) => {
                diff.skipped_rows += 1;
                diff.issues.push(row_issue(
                    line,
                    "error",
                    code,
                    format!("Not imported: {message}."),
                ));
                continue;
            }
        };
        apply_cashflow_rules(&mut entry, rules);

        let month = entry.period_month.clone().unwrap_or_default();
        if is_summary && itemized_months.contains(&month) {
            diff.warnings.push(format!(
                "Row {line}: monthly summary for {month} overlaps existing itemized transactions (will not be double-counted)."
            ));
        }

        let dedup_key = entry.dedup_key.clone().unwrap_or_default();
        if !known_keys.insert(dedup_key) {
            diff.duplicate_rows_detected += 1;
            diff.unchanged += 1;
            continue;
        }

        let fingerprint = if is_summary {
            summary_fingerprint(&entry)
        } else {
            transaction_fingerprint(&entry)
        };
        let same = unmatched_saved.get_mut(&fingerprint).and_then(|matches| {
            let position = matches
                .iter()
                .position(|c| !(has_transaction_id(&entry) && has_transaction_id(c)))?;
            Some(matches.remove(position))
        });
        match same {
            Some(prev) if is_summary => {
                if round_currency(prev.amount - entry.amount, &entry.currency) == 0.0 {
                    diff.duplicate_rows_detected += 1;
                    diff.unchanged += 1;
                    continue;
                }
                diff.issues.push(row_issue(
                    line,
                    "warning",
                    "replaces_saved_total",
                    format!(
                        "Replaces the {month} total saved for '{}' ({} {}).",
                        prev.category, prev.amount, prev.currency
                    ),
                ));
                entry.entry_id = prev.entry_id.clone();
                entry.created_at = prev.created_at;
                entry.essential |= prev.essential;
                diff.updates += 1;
            }
            Some(prev) if !input.include_probable_duplicates => {
                diff.duplicate_rows_detected += 1;
                diff.unchanged += 1;
                diff.issues.push(row_issue(
                    line,
                    "warning",
                    "probable_duplicate",
                    format!(
                        "Skipped: a saved transaction has the same date ({}), amount, and description.",
                        prev.date
                    ),
                ));
                continue;
            }
            _ => diff.additions += 1,
        }
        *diff
            .currency_after_totals
            .entry(entry.currency.clone())
            .or_insert(0.0) += entry.amount;
        proposed.push(entry);
    }
    proposed
}

#[allow(clippy::too_many_arguments)]
fn parse_cashflow_row(
    input: &ImportPreviewInput,
    source: &ImportRow,
    idx: usize,
    conventions: &FileConventions,
    signed_file: bool,
    normalized_digest: &str,
    scope: &PrincipalScope,
    now: DateTime<Utc>,
) -> Result<(CashflowEntryRecord, Option<&'static str>), RowError> {
    let row = &source.cells;
    if source.overflow {
        return Err((
            "column_mismatch",
            "the row has more cells than the header; put quotes around amounts such as \"1,200,000\"".into(),
        ));
    }
    let amount = conventions.amount(source, &CASHFLOW_AMOUNT_COLUMNS)?;
    let fee = conventions.amount(source, &["fee", "fee_amount"])?;
    let fx_rate = conventions.amount(source, &["fx_rate"])?;
    let currency = conventions
        .stated_currency(source, &[&amount, &fee])?
        .unwrap_or_else(|| conventions.default_currency.clone());
    let amount = amount
        .ok_or(("invalid_amount", "the row has no amount".to_string()))?
        .value;

    let is_summary = input.data_shape == ImportDataShape::MonthlyCategorySummary;
    let business = input.data_shape == ImportDataShape::BusinessSummary;
    let date = if let Some(d) = first_col(row, &CASHFLOW_DATE_COLUMNS) {
        parse_date_cell(d, conventions.day_order).map_err(|e| ("unrecognized_date", e))?
    } else if let Some(m) = first_col(row, &MONTH_COLUMNS) {
        parse_month_cell(m, conventions.day_order).map_err(|e| ("unrecognized_date", e))?
    } else {
        // A summary may describe the statement's own period; a transaction needs its own date.
        input
            .period_start
            .or(input.balance_as_of_date)
            .filter(|_| is_summary || business)
            .ok_or(("missing_date", "the row has no date or month".to_string()))?
    };

    let category = first_col(row, &["category", "group"]).unwrap_or("Uncategorized");
    let raw_kind = first_col(row, &["kind", "type", "direction"]).unwrap_or("");
    let description = first_col(row, &["description", "memo", "note"]);
    let class = classify_cashflow(
        raw_kind,
        category,
        description.unwrap_or(""),
        amount,
        signed_file,
        business,
    );
    let needs_review =
        class.review_reason.is_some() || raw_kind.is_empty() && category == "Uncategorized";
    let entry = CashflowEntryRecord {
        entry_id: new_pw_id("pwcf"),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        date,
        entity_scope: if business {
            EntityScope::Business
        } else {
            EntityScope::Household
        },
        kind: class.kind,
        amount: amount.abs(),
        currency,
        account_id: first_col(row, &["account", "account_id"]).map(ToString::to_string),
        counterparty_account_id: first_col(row, &["counterparty", "counterparty_account_id"])
            .map(ToString::to_string),
        category: category.to_string(),
        essential: first_col(row, &["essential"])
            .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1"),
        description: description.map(ToString::to_string),
        is_summary_row: is_summary,
        period_month: Some(date.format("%Y-%m").to_string()),
        fee_amount: fee.map_or(0.0, |f| f.value.abs()),
        fx_rate_at_tx: fx_rate.map(|r| r.value),
        linked_expense_entry_id: None,
        splits: vec![],
        review_status: if needs_review {
            ReviewStatus::NeedsReview
        } else {
            ReviewStatus::Confirmed
        },
        // The row index keeps identical same-day purchases apart while an exact replay of the
        // same file still matches.
        dedup_key: Some(match first_col(row, &["tx_id", "transaction_id", "id"]) {
            Some(tid) => format!("txid::{tid}"),
            None => format!("file::{normalized_digest}::row::{idx}"),
        }),
        source_label: Some(input.source_label.clone()).filter(|s| !s.is_empty()),
        archived: false,
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    Ok((entry, class.review_reason))
}

/// Apply user-defined classification rules; a rule that names a kind settles the review.
fn apply_cashflow_rules(entry: &mut CashflowEntryRecord, rules: &[CashflowRuleRecord]) {
    let description = entry.description.as_deref().unwrap_or("").to_lowercase();
    let category = entry.category.clone();
    for rule in rules.iter().filter(|r| r.enabled) {
        let text_hit = !rule.match_substring.is_empty()
            && description.contains(&rule.match_substring.to_lowercase());
        let cat_hit = rule
            .match_category
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(&category));
        if !text_hit && !cat_hit {
            continue;
        }
        if let Some(sc) = rule.assign_entity_scope {
            entry.entity_scope = sc;
        }
        if let Some(k) = rule.assign_kind {
            entry.kind = k;
            entry.review_status = ReviewStatus::Confirmed;
        }
        if let Some(ref c) = rule.assign_category {
            entry.category = c.clone();
        }
        if let Some(e) = rule.assign_essential {
            entry.essential = e;
        }
    }
}

/// Exchange rates to store with a balance snapshot, so later history does not restate it at
/// a different day's rates. Empty when the day's rates are not available.
async fn fx_table_for_snapshot(
    state: &AppState,
    household: &HouseholdConfigRecord,
    as_of: NaiveDate,
) -> IndexMap<String, f64> {
    if as_of >= latest_market_date() {
        return resolve_fx_table(state, household).await;
    }
    let mut fx = IndexMap::new();
    let display = state
        .deps
        .warm_cache
        .get_display_fx_rates(Some(as_of), state.deps.market.as_ref())
        .await;
    for (k, v) in display.rates {
        if v.is_finite() && v > 0.0 {
            fx.insert(k.to_ascii_uppercase(), v);
        }
    }
    if household.fx_as_of_date.is_none_or(|d| d == as_of) {
        for (k, &v) in &household.manual_fx_per_usd {
            if v.is_finite() && v > 0.0 {
                fx.insert(k.to_ascii_uppercase(), v);
            }
        }
    }
    if !fx.is_empty() {
        fx.insert("USD".to_string(), 1.0);
    }
    fx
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
    let conventions = FileConventions::infer(&rows, default_ccy);

    let mut diff = ImportDiffSummary::default();
    let mut mapped_fields = IndexMap::new();
    let now = Utc::now();
    let mut as_of = input.balance_as_of_date.unwrap_or_else(latest_market_date);

    // Detect repeated identical file upload across prior applied imports
    let reverted_previews: HashSet<String> = prior_imports
        .iter()
        .filter_map(|d| serde_json::from_value::<ImportAuditRecord>(d.payload.clone()).ok())
        .filter(|a| a.reverted_at.is_some())
        .map(|a| a.preview_id)
        .collect();
    for doc in &prior_imports {
        if let Ok(prev) = serde_json::from_value::<ImportPreviewRecord>(doc.payload.clone()) {
            if prev.status == ImportPreviewStatus::Applied
                && !reverted_previews.contains(&prev.preview_id)
                && prev.normalized_input_digest == normalized_digest
            {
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

    if !is_cashflow_shape {
        mapped_fields.insert("account".into(), "name / external_account_key".into());
        mapped_fields.insert("balance_or_value".into(), "reported_value".into());
        mapped_fields.insert("currency".into(), "currency".into());

        let import = preview_balance_rows(
            input,
            &rows,
            &conventions,
            &existing_accounts,
            scope,
            now,
            &mut diff,
        );
        as_of = import.as_of;
        proposed_accounts = import.accounts;
        proposed_removal_ids = import.removal_ids;
        if !import.items.is_empty() || !import.control_totals.is_empty() {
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
                items: import.items,
                control_totals: import.control_totals,
                fx_rates_per_usd: fx_table_for_snapshot(state, &household, as_of).await,
                input_digest: Some(normalized_digest.clone()),
                replaces_snapshot_id: None,
                archived: false,
                schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
                revision: 1,
                created_at: now,
                updated_at: now,
            });
        }
    } else {
        // Cashflow / monthly summary / business summary import
        mapped_fields.insert("date_or_month".into(), "date / period_month".into());
        mapped_fields.insert("category".into(), "category".into());
        mapped_fields.insert("amount".into(), "amount".into());
        proposed_cashflows = preview_cashflow_rows(
            input,
            &rows,
            &conventions,
            &existing_cfs,
            &rules,
            &normalized_digest,
            scope,
            now,
            &mut diff,
        );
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

    store_import_preview(state, scope, &preview)
        .await?
        .map_err(|parts| {
            ApiError::too_large(format!(
                "This file is too large for one import ({} rows). Split it into {parts} parts and import them one after another.",
                rows.len()
            ))
        })?;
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

/// Optional fields read back the same whether absent or null.
fn drop_nulls(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|_, v| !v.is_null());
            fields.values_mut().for_each(drop_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_nulls),
        _ => {}
    }
}

/// Store a preview, without its nulls so that more rows fit. The inner error is the number of
/// parts to split the file into when it does not fit one document.
async fn store_import_preview(
    state: &AppState,
    scope: &PrincipalScope,
    preview: &ImportPreviewRecord,
) -> Result<Result<(), usize>, ApiError> {
    let mut val = serde_json::to_value(preview)
        .map_err(|e| ApiError::internal(format!("Serialize import preview: {e}")))?;
    drop_nulls(&mut val);
    let parts = (val.to_string().len() / MAX_IMPORT_PREVIEW_BYTES + 1).max(2);
    if val.to_string().len() > MAX_IMPORT_PREVIEW_BYTES {
        return Ok(Err(parts));
    }
    let stored = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Imports,
            &preview.preview_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &val,
        )
        .await;
    match stored {
        Ok(_) => Ok(Ok(())),
        Err(NamiError::TooLarge(_)) => Ok(Err(parts)),
        Err(e) => Err(map_store_error(e)),
    }
}

/// Audit record of an import; its id follows from the preview so an interrupted apply finds it.
fn import_audit_id(preview_id: &str) -> String {
    format!(
        "pwaud_{}",
        preview_id.strip_prefix("pwimp_").unwrap_or(preview_id)
    )
}

async fn load_import_audit(
    state: &AppState,
    scope: &PrincipalScope,
    audit_id: &str,
) -> Result<Option<ImportAuditRecord>, ApiError> {
    state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Imports,
            audit_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
        .map(|doc| {
            serde_json::from_value(doc.payload)
                .map_err(|e| ApiError::internal(format!("Corrupt import audit record: {e}")))
        })
        .transpose()
}

async fn store_record<T: Serialize>(
    state: &AppState,
    scope: &PrincipalScope,
    collection: PersonalWealthCollection,
    doc_id: &str,
    record: &T,
) -> Result<u64, ApiError> {
    let val = serde_json::to_value(record)
        .map_err(|e| ApiError::internal(format!("Serialize '{doc_id}': {e}")))?;
    state
        .store
        .pw_upsert_doc(
            collection,
            doc_id,
            &scope.owner_id,
            &scope.household_id,
            None,
            &val,
        )
        .await
        .map_err(map_store_error)
}

/// Everything a preview writes, in the order it is written.
fn planned_import_writes(
    preview: &ImportPreviewRecord,
) -> Result<Vec<(PersonalWealthCollection, String, Value)>, ApiError> {
    let serialize = |r: Result<Value, serde_json::Error>| {
        r.map_err(|e| ApiError::internal(format!("Serialize import record: {e}")))
    };
    let mut writes = Vec::new();
    for acct in &preview.proposed_accounts {
        writes.push((
            PersonalWealthCollection::Accounts,
            acct.account_id.clone(),
            serialize(serde_json::to_value(acct))?,
        ));
    }
    if let Some(ref snap) = preview.proposed_snapshot {
        writes.push((
            PersonalWealthCollection::Snapshots,
            snap.snapshot_id.clone(),
            serialize(serde_json::to_value(snap))?,
        ));
    }
    for cf in &preview.proposed_cashflows {
        writes.push((
            PersonalWealthCollection::Cashflows,
            cf.entry_id.clone(),
            serialize(serde_json::to_value(CashflowCollectionItem::Entry(
                cf.clone(),
            )))?,
        ));
    }
    Ok(writes)
}

/// Current stored versions of the documents an import touches.
async fn stored_docs_by_ref(
    state: &AppState,
    scope: &PrincipalScope,
    collections: impl IntoIterator<Item = PersonalWealthCollection>,
) -> Result<HashMap<(PersonalWealthCollection, String), PersonalWealthStoredDoc>, ApiError> {
    let mut out = HashMap::new();
    for collection in collections.into_iter().collect::<HashSet<_>>() {
        let docs = state
            .store
            .pw_list_docs(
                collection,
                &scope.owner_id,
                &scope.household_id,
                ALL_RECORDS,
            )
            .await
            .map_err(map_store_error)?;
        out.extend(
            docs.into_iter()
                .map(|d| ((collection, d.doc_id.clone()), d)),
        );
    }
    Ok(out)
}

/// Apply an explicitly confirmed, unexpired import preview idempotently.
///
/// The audit record with the prior state is stored before the first change, so an apply that is
/// interrupted can be finished by repeating the call, or undone with a revert. Concurrent
/// duplicate submissions coalesce onto a single write.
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
    let audit_id = import_audit_id(&preview.preview_id);
    let interrupted = load_import_audit(state, scope, &audit_id).await?;
    if preview.status == ImportPreviewStatus::Reverted
        || interrupted
            .as_ref()
            .is_some_and(|a| a.reverted_at.is_some())
    {
        return Err(ApiError::conflict(
            "This import was reverted. Preview the file again to import it once more.",
        ));
    }

    if interrupted.is_none() && Utc::now() > preview.expires_at {
        preview.status = ImportPreviewStatus::Expired;
        let _ = store_import_preview(state, scope, &preview).await;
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
        return Err(ApiError::conflict(match interrupted {
            Some(_) => format!(
                "This import stopped part-way and the household changed since. Revert import '{audit_id}', then preview the file again."
            ),
            None => format!(
                "Stale import preview: household revision changed from {} to {}. Re-preview before applying.",
                preview.expected_household_revision, household.revision
            ),
        }));
    }

    if input.allow_removals && !input.confirm_removals {
        return Err(ApiError::unprocessable(
            "Removing absent entries requires both allow_removals=true and confirm_removals=true.",
        ));
    }

    let writes = planned_import_writes(&preview)?;
    let touched = writes.iter().map(|(collection, _, _)| *collection).chain(
        (!preview.proposed_removal_ids.is_empty()).then_some(PersonalWealthCollection::Accounts),
    );
    let stored = stored_docs_by_ref(state, scope, touched).await?;

    let mut audit_rec = match interrupted {
        Some(audit_rec) => audit_rec,
        None => {
            // Capture pre-apply state for reversible audit trail (without retaining raw source files)
            let removed_doc_ids: Vec<String> = if input.allow_removals && input.confirm_removals {
                preview
                    .proposed_removal_ids
                    .iter()
                    .filter(|id| {
                        stored.contains_key(&(PersonalWealthCollection::Accounts, (*id).clone()))
                    })
                    .cloned()
                    .collect()
            } else {
                vec![]
            };
            let mut prior_docs = Vec::new();
            let mut created_doc_refs = Vec::new();
            for (collection, id, _) in &writes {
                match stored.get(&(*collection, id.clone())) {
                    Some(prev) => prior_docs.push(prev.clone()),
                    None => created_doc_refs.push((*collection, id.clone())),
                }
            }
            prior_docs.extend(removed_doc_ids.iter().filter_map(|id| {
                stored
                    .get(&(PersonalWealthCollection::Accounts, id.clone()))
                    .cloned()
            }));
            let audit_rec = ImportAuditRecord {
                audit_id: audit_id.clone(),
                preview_id: preview.preview_id.clone(),
                owner_id: scope.owner_id.clone(),
                household_id: scope.household_id.clone(),
                normalized_input_digest: preview.normalized_input_digest.clone(),
                idempotency_key: idem_key.clone(),
                applied_at: Utc::now(),
                reverted_at: None,
                created_doc_refs,
                prior_docs,
                removed_doc_ids,
                completed: false,
                summary: "Import started.".to_string(),
            };
            store_record(
                state,
                scope,
                PersonalWealthCollection::Imports,
                &audit_id,
                &audit_rec,
            )
            .await?;
            audit_rec
        }
    };

    let mut writes_performed = 0_usize;
    let mut removals_performed = 0_usize;
    if !audit_rec.completed {
        let prior_revision: HashMap<(PersonalWealthCollection, &str), u64> = audit_rec
            .prior_docs
            .iter()
            .map(|d| ((d.collection, d.doc_id.as_str()), d.revision))
            .collect();
        for (collection, id, val) in &writes {
            // On a repeated call, documents the interrupted apply already wrote are ahead of
            // their recorded prior revision.
            let before = prior_revision
                .get(&(*collection, id.as_str()))
                .copied()
                .unwrap_or(0);
            let current = stored
                .get(&(*collection, id.clone()))
                .map_or(0, |d| d.revision);
            if current == before {
                state
                    .store
                    .pw_upsert_doc(
                        *collection,
                        id,
                        &scope.owner_id,
                        &scope.household_id,
                        Some(before),
                        val,
                    )
                    .await
                    .map_err(map_store_error)?;
            }
            writes_performed += 1;
        }
        for id in &audit_rec.removed_doc_ids {
            state
                .store
                .pw_delete_doc(
                    PersonalWealthCollection::Accounts,
                    id,
                    &scope.owner_id,
                    &scope.household_id,
                    None,
                )
                .await
                .map_err(map_store_error)?;
            removals_performed += 1;
        }
        audit_rec.applied_at = Utc::now();
        audit_rec.completed = true;
        audit_rec.summary = format!(
            "Applied {writes_performed} write(s) and {removals_performed} removal(s) from preview '{}'.",
            preview.preview_id
        );
        store_record(
            state,
            scope,
            PersonalWealthCollection::Imports,
            &audit_id,
            &audit_rec,
        )
        .await?;
    }

    preview.status = ImportPreviewStatus::Applied;
    preview.applied_idempotency_key = Some(idem_key);
    preview.applied_at = Some(audit_rec.applied_at);
    preview.audit_record_id = Some(audit_id.clone());
    preview.updated_at = audit_rec.applied_at;
    store_import_preview(state, scope, &preview)
        .await?
        .map_err(|_| ApiError::too_large("This import preview is too large to update."))?;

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

fn stored_doc_label(doc: &PersonalWealthStoredDoc) -> String {
    ["name", "description", "source_label", "category"]
        .iter()
        .filter_map(|field| doc.payload.get(*field).and_then(Value::as_str))
        .find(|s| !s.is_empty())
        .unwrap_or(&doc.doc_id)
        .to_string()
}

/// Revert a previously applied import using its reversible `ImportAuditRecord`.
/// Refuses, changing nothing, when a record the import wrote was edited or deleted since.
pub async fn revert_import(
    state: &AppState,
    scope: &PrincipalScope,
    audit_id: &str,
    ctx: Option<&RequestContext>,
) -> Result<Value, ApiError> {
    validate_document_id(audit_id).map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let mut audit_rec = load_import_audit(state, scope, audit_id)
        .await?
        .ok_or_else(|| {
            ApiError::not_found(format!("Import audit record '{audit_id}' not found."))
        })?;
    let lock = import_apply_lock(state, scope, &audit_rec.preview_id);
    let _guard = lock.lock().await;
    if audit_rec.reverted_at.is_some() {
        return Err(ApiError::conflict(
            "Import audit record was already reverted.",
        ));
    }
    let mut preview: Option<ImportPreviewRecord> = state
        .store
        .pw_get_doc(
            PersonalWealthCollection::Imports,
            &audit_rec.preview_id,
            &scope.owner_id,
            &scope.household_id,
        )
        .await
        .map_err(map_store_error)?
        .and_then(|d| serde_json::from_value(d.payload).ok());

    let stored = stored_docs_by_ref(
        state,
        scope,
        audit_rec
            .created_doc_refs
            .iter()
            .map(|(collection, _)| *collection)
            .chain(audit_rec.prior_docs.iter().map(|d| d.collection)),
    )
    .await?;
    let removed: HashSet<&str> = audit_rec
        .removed_doc_ids
        .iter()
        .chain(preview.iter().flat_map(|p| &p.proposed_removal_ids))
        .map(String::as_str)
        .collect();

    // An import writes each record once, so any further revision is a later edit.
    let mut changed: Vec<String> = Vec::new();
    for (collection, id) in &audit_rec.created_doc_refs {
        if let Some(doc) = stored
            .get(&(*collection, id.clone()))
            .filter(|d| d.revision > 1)
        {
            changed.push(stored_doc_label(doc));
        }
    }
    for prior in &audit_rec.prior_docs {
        match stored.get(&(prior.collection, prior.doc_id.clone())) {
            Some(doc) if doc.payload == prior.payload => {}
            Some(doc) if doc.revision > prior.revision + 1 => changed.push(stored_doc_label(doc)),
            None if !removed.contains(prior.doc_id.as_str()) => {
                changed.push(format!("{} (deleted)", stored_doc_label(prior)));
            }
            _ => {}
        }
    }
    if !changed.is_empty() {
        let shown = changed.iter().take(5).cloned().collect::<Vec<_>>();
        let more = changed.len().saturating_sub(shown.len());
        return Err(ApiError::conflict(format!(
            "This import cannot be reverted because records it wrote were changed afterwards: {}{}. Nothing was changed; correct those records by hand.",
            shown.join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        )));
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
        store_record(
            state,
            scope,
            prior.collection,
            &prior.doc_id,
            &prior.payload,
        )
        .await?;
        restored_count += 1;
    }

    let now = Utc::now();
    audit_rec.reverted_at = Some(now);
    store_record(
        state,
        scope,
        PersonalWealthCollection::Imports,
        audit_id,
        &audit_rec,
    )
    .await?;
    if let Some(preview) = preview.as_mut() {
        preview.status = ImportPreviewStatus::Reverted;
        preview.updated_at = now;
        store_import_preview(state, scope, preview)
            .await?
            .map_err(|_| ApiError::too_large("This import preview is too large to update."))?;
    }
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
    payload: &Value,
    ctx: Option<&RequestContext>,
) -> Result<CashflowEntryRecord, ApiError> {
    let request = read_upsert::<RecordCashflowInput, CashflowEntryRecord>(
        state,
        scope,
        UpsertTarget {
            collection: PersonalWealthCollection::Cashflows,
            id_field: "entry_id",
            id_prefix: "pwcf",
            record_type: Some("entry"),
        },
        payload,
        refresh_entry_fields,
    )
    .await?;
    let input = &request.input;
    if !input.amount.is_finite() || input.amount < 0.0 {
        return Err(ApiError::unprocessable(
            "Cashflow amount must be finite and non-negative (use kind for direction).",
        ));
    }
    let ccy = normalize_currency(input.currency.as_deref().unwrap_or("JPY"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let entry_id = request.doc_id.clone();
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
        linked_expense_entry_id: request
            .saved
            .as_ref()
            .and_then(|e| e.linked_expense_entry_id.clone()),
        splits: input.splits.clone(),
        review_status: input.review_status,
        dedup_key: request.saved.as_ref().and_then(|e| e.dedup_key.clone()),
        source_label: request
            .saved
            .as_ref()
            .map_or_else(|| Some("manual".to_string()), |e| e.source_label.clone()),
        archived: request.saved.as_ref().is_some_and(|e| e.archived),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: request.created_at,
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
            Some(input.expected_revision.unwrap_or(request.revision)),
            &val,
        )
        .await
        .map_err(map_store_error)?;
    bump_household_revision(state, scope).await?;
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
    payload: &Value,
    ctx: Option<&RequestContext>,
) -> Result<RecurringCommitmentRecord, ApiError> {
    let request = read_upsert::<UpsertCommitmentInput, RecurringCommitmentRecord>(
        state,
        scope,
        UpsertTarget {
            collection: PersonalWealthCollection::Cashflows,
            id_field: "commitment_id",
            id_prefix: "pwcom",
            record_type: Some("commitment"),
        },
        payload,
        keep_saved_fields,
    )
    .await?;
    let input = &request.input;
    let cid = request.doc_id.clone();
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
        archived: request.saved.as_ref().is_some_and(|c| c.archived),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: request.created_at,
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
            Some(input.expected_revision.unwrap_or(request.revision)),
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
    payload: &Value,
    ctx: Option<&RequestContext>,
) -> Result<ReservePolicyRecord, ApiError> {
    let request = read_upsert::<UpsertReserveInput, ReservePolicyRecord>(
        state,
        scope,
        UpsertTarget {
            collection: PersonalWealthCollection::Cashflows,
            id_field: "reserve_id",
            id_prefix: "pwres",
            record_type: Some("reserve"),
        },
        payload,
        keep_saved_fields,
    )
    .await?;
    let input = &request.input;
    if !input.target_amount.is_finite() || input.target_amount < 0.0 {
        return Err(ApiError::unprocessable(
            "Reserve target_amount must be non-negative and finite.",
        ));
    }
    let rid = request.doc_id.clone();
    let ccy = normalize_currency(input.currency.as_deref().unwrap_or("JPY"))
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let name = sanitize_text(&input.name, "name")?;
    if request.saved.is_none() && input.reserve_id.is_none() {
        let (_, _, _, reserves) = load_cashflow_bundle(state, scope).await?;
        if let Some(same) = reserves.iter().find(|r| {
            !r.archived && r.currency == ccy && r.name.to_lowercase() == name.to_lowercase()
        }) {
            return Err(ApiError::conflict(format!(
                "A reserve named '{}' in {ccy} already exists ({}). Change that one, or use another name for a separate reserve.",
                same.name, same.reserve_id
            )));
        }
    }
    let now = Utc::now();
    let mut rec = ReservePolicyRecord {
        reserve_id: rid.clone(),
        owner_id: scope.owner_id.clone(),
        household_id: scope.household_id.clone(),
        name,
        currency: ccy,
        target_amount: input.target_amount,
        target_months_essential: input.target_months_essential,
        account_ids: input.account_ids.clone(),
        protected_from_spending: input.protected_from_spending,
        protected_from_investing: input.protected_from_investing,
        archived: request.saved.as_ref().is_some_and(|r| r.archived),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: request.created_at,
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
            Some(input.expected_revision.unwrap_or(request.revision)),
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
    payload: &Value,
    ctx: Option<&RequestContext>,
) -> Result<CashflowRuleRecord, ApiError> {
    let request = read_upsert::<UpsertCashflowRuleInput, CashflowRuleRecord>(
        state,
        scope,
        UpsertTarget {
            collection: PersonalWealthCollection::Cashflows,
            id_field: "rule_id",
            id_prefix: "pwrule",
            record_type: Some("rule"),
        },
        payload,
        keep_saved_fields,
    )
    .await?;
    let input = &request.input;
    let rid = request.doc_id.clone();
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
        created_at: request.created_at,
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
            Some(request.revision),
            &serde_json::to_value(&wrapped).unwrap_or(Value::Null),
        )
        .await
        .map_err(map_store_error)?;
    bump_household_revision(state, scope).await?;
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
        bump_household_revision(state, scope).await?;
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
    payload: &Value,
    ctx: Option<&RequestContext>,
) -> Result<FinancialGoalRecord, ApiError> {
    let request = read_upsert::<UpsertGoalInput, FinancialGoalRecord>(
        state,
        scope,
        UpsertTarget {
            collection: PersonalWealthCollection::Goals,
            id_field: "goal_id",
            id_prefix: "pwgoal",
            record_type: None,
        },
        payload,
        keep_saved_fields,
    )
    .await?;
    let input = &request.input;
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
    let goal_id = request.doc_id.clone();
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
        archived: request.saved.as_ref().is_some_and(|g| g.archived),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: request.created_at,
        updated_at: now,
    };
    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Goals,
            &goal_id,
            &scope.owner_id,
            &scope.household_id,
            Some(input.expected_revision.unwrap_or(request.revision)),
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
    payload: &Value,
    ctx: Option<&RequestContext>,
) -> Result<WealthPlanRecord, ApiError> {
    let request = read_upsert::<UpsertPlanInput, WealthPlanRecord>(
        state,
        scope,
        UpsertTarget {
            collection: PersonalWealthCollection::Plans,
            id_field: "plan_id",
            id_prefix: "pwplan",
            record_type: None,
        },
        payload,
        keep_saved_fields,
    )
    .await?;
    let input = &request.input;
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
    let plan_id = request.doc_id.clone();
    let now = Utc::now();
    let next_version = request.saved.as_ref().map_or(0, |p| p.version) + 1;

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
        archived: request.saved.as_ref().is_some_and(|p| p.archived),
        schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
        revision: 1,
        created_at: request.created_at,
        updated_at: now,
    };

    rec.revision = state
        .store
        .pw_upsert_doc(
            PersonalWealthCollection::Plans,
            &plan_id,
            &scope.owner_id,
            &scope.household_id,
            Some(input.expected_revision.unwrap_or(request.revision)),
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
    let linked = gather_linked_portfolio_items(state, &household, as_of, &rep_ccy).await;

    let mut bs = compute_household_balance_sheet(&BalanceSheetInput {
        household: &household,
        accounts: &accounts,
        snapshots: &snapshots,
        linked_positions: &linked.items,
        reserves: &reserves,
        goals: &goals,
        fx_per_usd: &fx,
        as_of_date: as_of,
        reporting_currency: &rep_ccy,
        entity_view: opts.entity_view,
        stale_days_threshold: DEFAULT_STALE_DAYS,
    });
    mark_unresolved_sources(&mut bs, linked.unresolved);
    bs.warnings.extend(linked.warnings);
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
    let linked = gather_linked_portfolio_items(state, &household, as_of, &rep_ccy).await;

    let mut history = compute_wealth_history_and_waterfall(
        &household,
        &accounts,
        &snapshots,
        &linked.items,
        &reserves,
        &goals,
        &entries,
        &fx,
        as_of,
        &rep_ccy,
        opts.entity_view,
    );
    if linked.unresolved > 0 {
        if let Some(latest) = history.points.last_mut() {
            latest.unknown_value_count += linked.unresolved;
        }
        history.warnings.extend(linked.warnings);
    }
    Ok(history)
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

    // Rearranging investments changes nothing about what the goals lack today, so every
    // candidate carries the same shortfall.
    let base_shortfall = goal_summary.total_uncovered_today_reporting;
    let mut baseline = AllocationCandidateEvaluation {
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
            || !sel.position_ids.is_empty()
            || match sel.portfolio_key.as_deref() {
                Some(key) => key.starts_with("saved:") || key.starts_with("group:"),
                None => sel.portfolio_name.is_some() && sel.portfolio_holdings.is_none(),
            };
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
                baseline.expected_return_annual = opt_resp.current.expected_return_annual;
                baseline.expected_vol_annual = opt_resp.current.annualized_vol;
                baseline.worst_stress_loss_reporting = round_currency(
                    investable_surplus * opt_resp.current.worst_stress_pnl.abs(),
                    &rep_ccy,
                );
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
                    goal_shortfall_reporting: base_shortfall,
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
    warnings.push(if upstream_used {
        "The defensive and balanced sleeves show fixed rule-of-thumb return, volatility and stress figures, not figures measured from your holdings.".into()
    } else {
        "All candidates, including the current allocation, show fixed rule-of-thumb return, volatility and stress figures, not figures measured from your holdings.".into()
    });
    for (cid, label, ret, vol, stress_pct, turn) in [
        (
            "heuristic_defensive",
            "Defensive surplus sleeve (lower downside risk)",
            0.036,
            0.075,
            0.12,
            0.20_f64.min(max_turnover),
        ),
        (
            "heuristic_balanced",
            "Balanced surplus sleeve (diversified core)",
            0.052,
            0.105,
            0.17,
            0.25_f64.min(max_turnover),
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
            goal_shortfall_reporting: base_shortfall,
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

/// Check that a backup record can be read back as the type its collection holds, so a malformed
/// file is refused before anything is written instead of breaking every later read.
fn validate_backup_record(
    collection: PersonalWealthCollection,
    doc_id: &str,
    payload: &Value,
) -> Result<(), ApiError> {
    fn read<T: DeserializeOwned>(payload: &Value) -> Result<T, String> {
        serde_json::from_value(payload.clone()).map_err(|e| e.to_string())
    }
    let record_id = match collection {
        PersonalWealthCollection::Households => {
            read::<HouseholdConfigRecord>(payload).map(|_| doc_id.to_string())
        }
        PersonalWealthCollection::Accounts => {
            read::<WealthAccountRecord>(payload).map(|r| r.account_id)
        }
        PersonalWealthCollection::Snapshots => {
            read::<WealthSnapshotRecord>(payload).map(|r| r.snapshot_id)
        }
        PersonalWealthCollection::Cashflows => {
            read::<CashflowCollectionItem>(payload).map(|r| match r {
                CashflowCollectionItem::Entry(e) => e.entry_id,
                CashflowCollectionItem::Commitment(c) => c.commitment_id,
                CashflowCollectionItem::Rule(r) => r.rule_id,
                CashflowCollectionItem::Reserve(r) => r.reserve_id,
            })
        }
        PersonalWealthCollection::Goals => read::<FinancialGoalRecord>(payload).map(|r| r.goal_id),
        PersonalWealthCollection::Plans => read::<WealthPlanRecord>(payload).map(|r| r.plan_id),
        PersonalWealthCollection::Runs => read::<WealthRunRecord>(payload).map(|r| r.run_id),
        PersonalWealthCollection::Imports if payload.get("audit_id").is_some() => {
            read::<ImportAuditRecord>(payload).map(|r| r.audit_id)
        }
        PersonalWealthCollection::Imports => {
            read::<ImportPreviewRecord>(payload).map(|r| r.preview_id)
        }
    };
    let problem = match record_id {
        Ok(id) if id == doc_id => return Ok(()),
        Ok(id) => format!("it is stored under a different id ('{id}')"),
        Err(e) => e,
    };
    Err(ApiError::unprocessable(format!(
        "Nothing was restored: record '{doc_id}' in '{}' is not valid: {problem}.",
        collection.as_collection_name()
    )))
}

pub async fn restore_household_backup(
    state: &AppState,
    scope: &PrincipalScope,
    bundle: &Value,
    ctx: Option<&RequestContext>,
) -> Result<PersonalWealthRestoreSummary, ApiError> {
    let records = parse_and_validate_restore_bundle(&scope.owner_id, &scope.household_id, bundle)
        .map_err(map_store_error)?;
    for (collection, doc_id, _, payload, _) in &records {
        validate_backup_record(*collection, doc_id, payload)?;
    }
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
