//! Admin-only Personal Wealth Planning domain contracts, versioned persistence records,
//! reconciliation/cashflow/goal/projection/Monte Carlo/stress/allocation types, and
//! deterministic monetary rounding & schema migration helpers.
//!
//! Security & privacy invariants:
//! - Feature-flagged behind `PERSONAL_WEALTH_ENABLED` (default `false`), independent of
//!   Predictive Stress Testing.
//! - Every persisted record carries `owner_id` and `household_id` derived server-side from
//!   the authenticated admin identity; `member_label` is accounting metadata only.
//! - Zero proprietary third-party provider names appear in any type, field, or string here.

use chrono::{DateTime, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{NamiError, Result};
use crate::wealth::{ShareRoundingMode, TagFilterExpr, UnifiedPortfolioSelector};

/// Current version for all Personal Wealth persisted planning documents.
pub const PERSONAL_WEALTH_SCHEMA_VERSION: u32 = 1;

/// Canonical sampler version for seeded long-horizon Monte Carlo projections
/// (deliberately separate from the 1-week predictive stress `fhs-mc-v1` engine).
pub const LONG_HORIZON_SAMPLER_VERSION: &str = "pw-lhmc-v3";

/// Canonical deterministic projection engine version.
pub const DETERMINISTIC_PROJECTION_VERSION: &str = "pw-det-v3";

/// Maximum accepted raw import payload size (2 MiB).
pub const MAX_IMPORT_BYTES: usize = 2 * 1024 * 1024;

/// Maximum rows in a single import. A preview is one stored document and is applied one
/// record at a time, so larger files have to be split.
pub const MAX_IMPORT_ROWS: usize = 1_000;

/// Maximum length of individual text fields in imports/records.
pub const MAX_TEXT_FIELD_CHARS: usize = 512;

/// Default TTL in minutes for unapplied import previews.
pub const IMPORT_PREVIEW_TTL_MINUTES: i64 = 30;

/// Educational framing disclaimer specific to household planning & projections.
pub const PERSONAL_WEALTH_DISCLAIMER: &str =
    "Educational household planning and scenario analysis tool only — not investment, tax, \
     legal, or financial advice, and not a forecast or guarantee of future returns or eligibility.";

/// Supported currencies for personal wealth planning (aligned with `nami-data::fx`).
pub const PERSONAL_WEALTH_CURRENCIES: [&str; 9] = [
    "USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF",
];

/// Validate and normalize an uppercase 3-letter ISO currency code.
pub fn normalize_currency(raw: &str) -> Result<String> {
    let up = raw.trim().to_ascii_uppercase();
    if PERSONAL_WEALTH_CURRENCIES.contains(&up.as_str()) {
        Ok(up)
    } else {
        Err(NamiError::Validation(format!(
            "Unsupported currency '{raw}'; supported currencies: {}",
            PERSONAL_WEALTH_CURRENCIES.join(", ")
        )))
    }
}

/// Number of fractional decimal digits for monetary rounding per currency.
/// JPY uses 0 decimals (whole yen); all other supported currencies use 2 decimals.
pub fn currency_minor_decimals(currency: &str) -> u32 {
    if currency.trim().eq_ignore_ascii_case("JPY") {
        0
    } else {
        2
    }
}

/// Documented monetary rounding: half-away-from-zero to currency minor units
/// (0 decimals for JPY, 2 decimals for USD/SGD/HKD/EUR/GBP/CAD/AUD/CHF).
pub fn round_currency(amount: f64, currency: &str) -> f64 {
    if !amount.is_finite() {
        return 0.0;
    }
    let scale = 10_f64.powi(currency_minor_decimals(currency) as i32);
    let rounded = (amount * scale).round() / scale;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// Sanitize a single CSV/TSV export cell against spreadsheet formula injection.
pub fn sanitize_spreadsheet_cell(raw: &str) -> String {
    let trimmed = raw.trim_start_matches([' ', '\t', '\r', '\n']);
    if trimmed.starts_with(['=', '+', '-', '@']) {
        format!("'{raw}")
    } else {
        raw.to_string()
    }
}

/// Closed allowlist of Firestore/persistence collections owned by Personal Wealth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonalWealthCollection {
    Households,
    Accounts,
    Snapshots,
    Cashflows,
    Goals,
    Plans,
    Runs,
    Imports,
}

impl PersonalWealthCollection {
    pub const ALL: [Self; 8] = [
        Self::Households,
        Self::Accounts,
        Self::Snapshots,
        Self::Cashflows,
        Self::Goals,
        Self::Plans,
        Self::Runs,
        Self::Imports,
    ];

    pub const fn as_collection_name(self) -> &'static str {
        match self {
            Self::Households => "pw_households",
            Self::Accounts => "pw_accounts",
            Self::Snapshots => "pw_snapshots",
            Self::Cashflows => "pw_cashflows",
            Self::Goals => "pw_goals",
            Self::Plans => "pw_plans",
            Self::Runs => "pw_runs",
            Self::Imports => "pw_imports",
        }
    }

    pub fn from_collection_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|c| c.as_collection_name() == name)
    }
}

/// Generic envelope stored in persistence for every Personal Wealth record.
/// `payload` is encrypted at rest with AES-256-GCM when `PORTFOLIO_ENCRYPTION_KEY` is set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalWealthStoredDoc {
    pub doc_id: String,
    pub collection: PersonalWealthCollection,
    pub owner_id: String,
    pub household_id: String,
    pub revision: u64,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Summary returned after restoring a Personal Wealth backup bundle.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersonalWealthRestoreSummary {
    pub restored_counts: IndexMap<String, usize>,
    pub total_restored: usize,
    pub migrated_docs: usize,
}

/// Migrate a stored Personal Wealth JSON payload to [`PERSONAL_WEALTH_SCHEMA_VERSION`].
/// Fails closed if `schema_version` is newer than this binary supports or corrupt.
pub fn migrate_personal_wealth_payload(
    collection: PersonalWealthCollection,
    schema_version: u32,
    mut payload: Value,
) -> Result<(u32, Value, bool)> {
    if schema_version == 0 {
        // v0 -> v1 additive migration: ensure schema_version=1 and archived=false defaults exist.
        let Some(obj) = payload.as_object_mut() else {
            return Err(NamiError::Validation(format!(
                "Cannot migrate {} document: payload must be a JSON object.",
                collection.as_collection_name()
            )));
        };
        obj.insert(
            "schema_version".to_string(),
            Value::Number(PERSONAL_WEALTH_SCHEMA_VERSION.into()),
        );
        obj.entry("archived".to_string())
            .or_insert(Value::Bool(false));
        return Ok((PERSONAL_WEALTH_SCHEMA_VERSION, payload, true));
    }
    if schema_version == PERSONAL_WEALTH_SCHEMA_VERSION {
        if !payload.is_object() {
            return Err(NamiError::Validation(format!(
                "Corrupt {} document: payload must be a JSON object.",
                collection.as_collection_name()
            )));
        }
        return Ok((schema_version, payload, false));
    }
    Err(NamiError::Validation(format!(
        "Unsupported schema_version {schema_version} for {} (max supported: {}). Refusing unsafe downgrade.",
        collection.as_collection_name(),
        PERSONAL_WEALTH_SCHEMA_VERSION
    )))
}

fn default_schema_version() -> u32 {
    PERSONAL_WEALTH_SCHEMA_VERSION
}

fn default_jpy() -> String {
    "JPY".to_string()
}

fn default_true() -> bool {
    true
}

fn default_priority() -> u32 {
    10
}

fn default_revision() -> u64 {
    1
}

// ============================================================================
// Core Taxonomy & Accounting Scopes
// ============================================================================

/// Entity accounting scope separating personal household from business activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityScope {
    #[default]
    Household,
    Business,
    Shared,
}

/// View filter for household/business/combined analytics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityViewMode {
    #[default]
    HouseholdOnly,
    BusinessOnly,
    Combined,
}

impl EntityViewMode {
    pub fn matches(self, scope: EntityScope) -> bool {
        match self {
            Self::HouseholdOnly => matches!(scope, EntityScope::Household | EntityScope::Shared),
            Self::BusinessOnly => matches!(scope, EntityScope::Business | EntityScope::Shared),
            Self::Combined => true,
        }
    }
}

/// Comprehensive household balance-sheet account/item classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WealthAccountKind {
    #[default]
    BankCash,
    BrokerageCash,
    BrokerageInvestment,
    Equity,
    MutualFundPer10k,
    ForeignMmf,
    DigitalAsset,
    Pension,
    RestrictedSavings,
    Property,
    Mortgage,
    CreditCard,
    ManualAsset,
    ManualLiability,
    FutureCommitment,
}

impl WealthAccountKind {
    pub const fn is_default_liability(self) -> bool {
        matches!(
            self,
            Self::Mortgage | Self::CreditCard | Self::ManualLiability
        )
    }

    pub const fn is_future_commitment(self) -> bool {
        matches!(self, Self::FutureCommitment)
    }

    pub const fn default_liquidity(self) -> WealthLiquidityTier {
        match self {
            Self::BankCash | Self::BrokerageCash => WealthLiquidityTier::ImmediateCash,
            Self::ForeignMmf => WealthLiquidityTier::NearCash,
            Self::BrokerageInvestment
            | Self::Equity
            | Self::MutualFundPer10k
            | Self::DigitalAsset => WealthLiquidityTier::Marketable,
            Self::Pension | Self::RestrictedSavings => WealthLiquidityTier::Restricted,
            Self::Property
            | Self::Mortgage
            | Self::CreditCard
            | Self::ManualAsset
            | Self::ManualLiability
            | Self::FutureCommitment => WealthLiquidityTier::Illiquid,
        }
    }

    pub const fn default_quote_basis(self) -> QuoteBasis {
        match self {
            Self::MutualFundPer10k => QuoteBasis::Per10000Units,
            Self::Equity | Self::BrokerageInvestment | Self::DigitalAsset => QuoteBasis::PerUnit,
            Self::Pension
            | Self::RestrictedSavings
            | Self::Property
            | Self::ManualAsset
            | Self::ManualLiability
            | Self::FutureCommitment => QuoteBasis::ValueOnly,
            Self::BankCash | Self::BrokerageCash | Self::ForeignMmf => QuoteBasis::FaceValue,
            Self::Mortgage | Self::CreditCard => QuoteBasis::FaceValue,
        }
    }
}

/// Unit pricing convention so funds quoted per 10,000 units and value-only pensions
/// never fabricate unit counts or divide/multiply by 10,000 erroneously.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuoteBasis {
    PerUnit,
    Per10000Units,
    #[default]
    ValueOnly,
    FaceValue,
}

/// Liquidity & access tier separating cash on hand from marketable and restricted wealth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WealthLiquidityTier {
    #[default]
    ImmediateCash,
    NearCash,
    Marketable,
    Restricted,
    Illiquid,
}

/// Stable provenance & deduplication lineage for any account, lot, or snapshot item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLineage {
    #[serde(default)]
    pub source_system: String,
    #[serde(default, alias = "external_account_id")]
    pub external_account_key: Option<String>,
    #[serde(default)]
    pub lot_key: Option<String>,
    #[serde(default)]
    pub linked_portfolio_id: Option<String>,
    #[serde(default)]
    pub linked_position_id: Option<String>,
    #[serde(default)]
    pub is_aggregate_total: bool,
}

/// Editable debt / mortgage schedule metadata.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MortgageTerms {
    pub interest_rate_apr: f64,
    #[serde(default)]
    pub monthly_payment: Option<f64>,
    #[serde(default)]
    pub remaining_months: Option<u32>,
    #[serde(default)]
    pub rate_reset_date: Option<NaiveDate>,
    #[serde(default)]
    pub rate_reset_apr: Option<f64>,
    #[serde(default)]
    pub offset_account_id: Option<String>,
}

/// Accounting metadata for household members (NEVER an authorization identity).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HouseholdMember {
    pub member_id: String,
    pub label: String,
    #[serde(default)]
    pub role: String,
}

/// Editable long-term planning assumptions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanningAssumptions {
    #[serde(default = "default_inflation_rate")]
    pub annual_inflation_rate: f64,
    #[serde(default = "default_equity_return")]
    pub expected_equity_return: f64,
    #[serde(default = "default_equity_vol")]
    pub expected_equity_vol: f64,
    #[serde(default = "default_bond_return")]
    pub expected_bond_return: f64,
    #[serde(default = "default_bond_vol")]
    pub expected_bond_vol: f64,
    #[serde(default = "default_cash_return")]
    pub expected_cash_return: f64,
    #[serde(default = "default_fx_vol")]
    pub annual_fx_vol: f64,
    #[serde(default = "default_equity_fx_corr")]
    pub equity_fx_correlation: f64,
    #[serde(default = "default_fee_rate")]
    pub annual_fee_rate: f64,
    #[serde(default = "default_tax_drag")]
    pub annual_tax_drag: f64,
    #[serde(default = "default_horizon_months")]
    pub default_horizon_months: u32,
    #[serde(default)]
    pub fx_conversion_spread_bps: f64,
    #[serde(default)]
    pub notes: Option<String>,
}

fn default_inflation_rate() -> f64 {
    0.02
}
fn default_equity_return() -> f64 {
    0.06
}
fn default_equity_vol() -> f64 {
    0.16
}
fn default_bond_return() -> f64 {
    0.025
}
fn default_bond_vol() -> f64 {
    0.06
}
fn default_cash_return() -> f64 {
    0.005
}
fn default_fx_vol() -> f64 {
    0.10
}
fn default_equity_fx_corr() -> f64 {
    0.20
}
fn default_fee_rate() -> f64 {
    0.0015
}
fn default_tax_drag() -> f64 {
    0.0
}
fn default_horizon_months() -> u32 {
    360
}

impl Default for PlanningAssumptions {
    fn default() -> Self {
        Self {
            annual_inflation_rate: default_inflation_rate(),
            expected_equity_return: default_equity_return(),
            expected_equity_vol: default_equity_vol(),
            expected_bond_return: default_bond_return(),
            expected_bond_vol: default_bond_vol(),
            expected_cash_return: default_cash_return(),
            annual_fx_vol: default_fx_vol(),
            equity_fx_correlation: default_equity_fx_corr(),
            annual_fee_rate: default_fee_rate(),
            annual_tax_drag: default_tax_drag(),
            default_horizon_months: default_horizon_months(),
            fx_conversion_spread_bps: 0.0,
            notes: None,
        }
    }
}

/// Top-level household configuration, portfolio/group links, and manual FX overrides.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HouseholdConfigRecord {
    pub household_id: String,
    pub owner_id: String,
    pub name: String,
    #[serde(default = "default_jpy")]
    pub base_reporting_currency: String,
    #[serde(default)]
    pub members: Vec<HouseholdMember>,
    #[serde(default)]
    pub linked_portfolio_ids: Vec<String>,
    #[serde(default)]
    pub linked_group_ids: Vec<String>,
    #[serde(default)]
    pub linked_tag_filters: Vec<TagFilterExpr>,
    /// Units of currency per 1 USD (e.g. `JPY -> 150.0`, `SGD -> 1.363636...`).
    #[serde(default)]
    pub manual_fx_per_usd: IndexMap<String, f64>,
    #[serde(default)]
    pub fx_as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub default_assumptions: PlanningAssumptions,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    #[serde(default)]
    pub archived: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Persisted household account, manual asset, pension, property, liability, or future commitment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthAccountRecord {
    pub account_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub name: String,
    #[serde(default)]
    pub institution_label: Option<String>,
    #[serde(default)]
    pub account_kind: WealthAccountKind,
    #[serde(default)]
    pub entity_scope: EntityScope,
    /// Purely accounting metadata label (e.g. "self", "spouse", "joint").
    #[serde(default)]
    pub member_label: Option<String>,
    #[serde(default = "default_jpy")]
    pub currency: String,
    #[serde(default)]
    pub is_liability: bool,
    #[serde(default)]
    pub is_future_commitment: bool,
    #[serde(default)]
    pub units: Option<f64>,
    #[serde(default)]
    pub quote_basis: QuoteBasis,
    #[serde(default)]
    pub unit_price: Option<f64>,
    /// Value-only observation in native `currency`. For liabilities, may be supplied negative
    /// (e.g. `-120000`) or positive (`120000`) and is canonicalized once to positive owed.
    #[serde(default)]
    pub reported_value: Option<f64>,
    #[serde(default)]
    pub ticker: Option<String>,
    #[serde(default)]
    pub valuation_source: String,
    #[serde(default)]
    pub valuation_as_of: Option<NaiveDate>,
    #[serde(default)]
    pub liquidity_tier: WealthLiquidityTier,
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
    /// True if directly modeled in equity/factor risk coverage; false for value-only pensions etc.
    #[serde(default)]
    pub risk_modeled: bool,
    #[serde(default)]
    pub mortgage_terms: Option<MortgageTerms>,
    #[serde(default)]
    pub source_lineage: SourceLineage,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl WealthAccountRecord {
    /// Effective liability status (explicit flag or liability kind).
    pub fn effective_is_liability(&self) -> bool {
        self.is_liability || self.account_kind.is_default_liability()
    }

    /// Effective future commitment status (excluded from owned property & drawn debt).
    pub fn effective_is_future_commitment(&self) -> bool {
        self.is_future_commitment || self.account_kind.is_future_commitment()
    }

    /// Resolve native-currency valuation without fabricating units or prices.
    /// Returns `None` when BOTH `unit_price` (with units) AND `reported_value` are absent.
    /// For liabilities, always returns a non-negative positive amount owed (aligning sign once).
    pub fn native_valuation(&self) -> Option<f64> {
        let raw = match self.quote_basis {
            QuoteBasis::PerUnit => {
                if let (Some(u), Some(p)) = (self.units, self.unit_price) {
                    if u.is_finite() && p.is_finite() {
                        Some(u * p)
                    } else {
                        None
                    }
                } else {
                    self.reported_value.filter(|v| v.is_finite())
                }
            }
            QuoteBasis::Per10000Units => {
                if let (Some(u), Some(p)) = (self.units, self.unit_price) {
                    if u.is_finite() && p.is_finite() {
                        Some((u / 10_000.0) * p)
                    } else {
                        None
                    }
                } else {
                    self.reported_value.filter(|v| v.is_finite())
                }
            }
            QuoteBasis::ValueOnly | QuoteBasis::FaceValue => {
                if let Some(v) = self.reported_value.filter(|v| v.is_finite()) {
                    Some(v)
                } else if let (Some(u), Some(p)) = (self.units, self.unit_price) {
                    if u.is_finite() && p.is_finite() {
                        Some(u * p)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        }?;

        if self.effective_is_liability() {
            Some(raw.abs())
        } else {
            Some(raw)
        }
    }

    /// True if this observation is value-only (no unit count was supplied or invented).
    pub fn is_value_only(&self) -> bool {
        self.quote_basis == QuoteBasis::ValueOnly || self.units.is_none()
    }
}

// ============================================================================
// Snapshots & Import / Reconciliation Contracts
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportSourceKind {
    #[default]
    Paste,
    Csv,
    Tsv,
    StructuredJson,
    Manual,
    AssistantHandoff,
}

/// Generic data shapes covering personal-finance aggregator exports, overseas brokerages,
/// and optional business summaries (strictly generic names, zero vendor trademarks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportDataShape {
    #[default]
    DatedAccountBalances,
    LatestNamedHoldings,
    MonthlyCategorySummary,
    DatedTransactions,
    OverseasBrokerageStatement,
    BusinessSummary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotScope {
    #[default]
    AccountItemized,
    ConsolidatedAggregate,
    CategoryControlTotal,
    HoldingsLatest,
    PortfolioLink,
}

/// Individual line item inside a dated balance snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotItem {
    pub item_id: String,
    #[serde(default)]
    pub account_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub account_kind: WealthAccountKind,
    #[serde(default)]
    pub entity_scope: EntityScope,
    #[serde(default)]
    pub member_label: Option<String>,
    #[serde(default = "default_jpy")]
    pub currency: String,
    #[serde(default)]
    pub is_liability: bool,
    #[serde(default)]
    pub is_future_commitment: bool,
    #[serde(default)]
    pub units: Option<f64>,
    #[serde(default)]
    pub quote_basis: QuoteBasis,
    #[serde(default)]
    pub unit_price: Option<f64>,
    #[serde(default)]
    pub reported_value: Option<f64>,
    #[serde(default)]
    pub ticker: Option<String>,
    #[serde(default)]
    pub liquidity_tier: Option<WealthLiquidityTier>,
    #[serde(default)]
    pub risk_modeled: Option<bool>,
    #[serde(default)]
    pub source_lineage: SourceLineage,
    #[serde(default)]
    pub valuation_as_of: Option<NaiveDate>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Source-reported aggregate / category total used ONLY for control checks, never summed
/// on top of itemized accounts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlTotalEntry {
    pub label: String,
    #[serde(default)]
    pub category: String,
    pub reported_total: f64,
    #[serde(default = "default_jpy")]
    pub currency: String,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
}

/// Persisted dated balance snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthSnapshotRecord {
    pub snapshot_id: String,
    pub owner_id: String,
    pub household_id: String,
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
    pub input_digest: Option<String>,
    #[serde(default)]
    pub replaces_snapshot_id: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportPreviewStatus {
    #[default]
    Pending,
    Applied,
    Expired,
    Reverted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportRowIssue {
    pub row_number: usize,
    pub severity: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportConflict {
    pub key: String,
    pub field: String,
    pub existing_value: String,
    pub proposed_value: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportAccountDelta {
    pub account_key: String,
    pub account_name: String,
    pub currency: String,
    pub before_value: f64,
    pub after_value: f64,
    pub delta_value: f64,
    pub action: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportDiffSummary {
    pub additions: usize,
    pub updates: usize,
    pub unchanged: usize,
    pub proposed_removals: usize,
    pub skipped_rows: usize,
    pub duplicate_rows_detected: usize,
    pub control_total_checks: Vec<ControlCheckVariance>,
    pub account_deltas: Vec<ImportAccountDelta>,
    pub currency_before_totals: IndexMap<String, f64>,
    pub currency_after_totals: IndexMap<String, f64>,
    pub conflicts: Vec<ImportConflict>,
    pub issues: Vec<ImportRowIssue>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlCheckVariance {
    pub label: String,
    pub currency: String,
    pub control_total: f64,
    pub itemized_total: f64,
    pub variance: f64,
    pub status: String,
}

/// Persisted import preview bound to principal, household, destination, digest, and revision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportPreviewRecord {
    pub preview_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub source_kind: ImportSourceKind,
    pub data_shape: ImportDataShape,
    pub source_label: String,
    pub destination_collection: PersonalWealthCollection,
    #[serde(default)]
    pub period_start: Option<NaiveDate>,
    #[serde(default)]
    pub period_end: Option<NaiveDate>,
    #[serde(default)]
    pub balance_as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub holdings_as_of_date: Option<NaiveDate>,
    pub freshness_label: String,
    pub granularity: String,
    #[serde(default)]
    pub mapped_fields: IndexMap<String, String>,
    pub normalized_input_digest: String,
    pub expected_household_revision: u64,
    pub expires_at: DateTime<Utc>,
    pub status: ImportPreviewStatus,
    pub diff: ImportDiffSummary,
    #[serde(default)]
    pub proposed_accounts: Vec<WealthAccountRecord>,
    #[serde(default)]
    pub proposed_snapshot: Option<WealthSnapshotRecord>,
    #[serde(default)]
    pub proposed_cashflows: Vec<CashflowEntryRecord>,
    #[serde(default)]
    pub proposed_removal_ids: Vec<String>,
    #[serde(default)]
    pub applied_idempotency_key: Option<String>,
    #[serde(default)]
    pub applied_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub audit_record_id: Option<String>,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Reversible audit record storing pre-apply state diffs without retaining raw source files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportAuditRecord {
    pub audit_id: String,
    pub preview_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub normalized_input_digest: String,
    pub idempotency_key: String,
    pub applied_at: DateTime<Utc>,
    pub reverted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub created_doc_refs: Vec<(PersonalWealthCollection, String)>,
    #[serde(default)]
    pub prior_docs: Vec<PersonalWealthStoredDoc>,
    /// Accounts the import deleted; their earlier state is in `prior_docs`.
    #[serde(default)]
    pub removed_doc_ids: Vec<String>,
    /// False while the import is still being written, so an interrupted one can be resumed.
    #[serde(default = "default_true")]
    pub completed: bool,
    pub summary: String,
}

// ============================================================================
// Cash Flows, Commitments, Rules & Reserves
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashflowKind {
    TakeHomeIncome,
    GrossBusinessRevenue,
    BusinessExpense,
    BusinessTax,
    OwnerDistribution,
    #[default]
    Expense,
    CardPurchase,
    CardSettlement,
    InternalTransfer,
    LoanInterest,
    LoanPrincipal,
    InvestmentBuy,
    InvestmentSell,
    Reimbursement,
    ExceptionalCost,
    TaxPayment,
    Fee,
    FxTransfer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    #[default]
    Confirmed,
    NeedsReview,
    Excluded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CashflowSplit {
    pub category: String,
    pub entity_scope: EntityScope,
    pub kind: CashflowKind,
    pub amount: f64,
    #[serde(default)]
    pub note: Option<String>,
}

/// Persisted classified cashflow entry (itemized transaction or monthly category summary).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CashflowEntryRecord {
    pub entry_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub date: NaiveDate,
    #[serde(default)]
    pub entity_scope: EntityScope,
    #[serde(default)]
    pub kind: CashflowKind,
    /// Positive monetary magnitude in `currency` (sign semantics carried by `kind`).
    pub amount: f64,
    #[serde(default = "default_jpy")]
    pub currency: String,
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
    pub linked_expense_entry_id: Option<String>,
    #[serde(default)]
    pub splits: Vec<CashflowSplit>,
    #[serde(default)]
    pub review_status: ReviewStatus,
    #[serde(default)]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub source_label: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecurrenceCadence {
    #[default]
    Monthly,
    Quarterly,
    Semiannual,
    Annual,
    OneOff,
}

/// Scheduled recurring income, bill, debt payment, or one-off commitment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecurringCommitmentRecord {
    pub commitment_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub name: String,
    #[serde(default)]
    pub entity_scope: EntityScope,
    pub kind: CashflowKind,
    pub amount: f64,
    #[serde(default = "default_jpy")]
    pub currency: String,
    #[serde(default)]
    pub cadence: RecurrenceCadence,
    #[serde(default = "default_day_of_month")]
    pub day_of_month: u32,
    pub start_date: NaiveDate,
    #[serde(default)]
    pub end_date: Option<NaiveDate>,
    #[serde(default = "default_true")]
    pub essential: bool,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_day_of_month() -> u32 {
    25
}

/// Editable classification rule for incoming transactions / review queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CashflowRuleRecord {
    pub rule_id: String,
    pub owner_id: String,
    pub household_id: String,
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
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Protected reserve policy (e.g. JPY 200,000 separate buffer or 6 months essential expenses).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReservePolicyRecord {
    pub reserve_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub name: String,
    #[serde(default = "default_jpy")]
    pub currency: String,
    pub target_amount: f64,
    #[serde(default)]
    pub target_months_essential: Option<f64>,
    #[serde(default)]
    pub account_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub protected_from_spending: bool,
    #[serde(default = "default_true")]
    pub protected_from_investing: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Wrapper enum stored in `pw_cashflows` collection so entries, commitments, rules, and reserves
/// share one encrypted, revision-checked collection cleanly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "record_type", rename_all = "snake_case")]
pub enum CashflowCollectionItem {
    Entry(CashflowEntryRecord),
    Commitment(RecurringCommitmentRecord),
    Rule(CashflowRuleRecord),
    Reserve(ReservePolicyRecord),
}

// ============================================================================
// Goals, Home Purchase, Plans & Timeline Events
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalKind {
    HomePurchase,
    EmergencyReserve,
    Education,
    Retirement,
    Relocation,
    #[default]
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallmentStep {
    pub due_date: NaiveDate,
    pub amount: f64,
    pub label: String,
}

/// Editable property purchase & mortgage financing assumptions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HomePurchasePlan {
    pub purchase_price: f64,
    pub deposit_paid: f64,
    #[serde(default)]
    pub installments: Vec<InstallmentStep>,
    pub mortgage_principal: f64,
    pub mortgage_term_months: u32,
    pub initial_apr: f64,
    #[serde(default)]
    pub rate_reset_month: Option<u32>,
    #[serde(default)]
    pub rate_reset_apr: Option<f64>,
    #[serde(default)]
    pub closing_costs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalContributionRule {
    #[serde(default)]
    pub monthly_amount: f64,
    #[serde(default = "default_jpy")]
    pub source_currency: String,
    #[serde(default)]
    pub allow_fx_conversion: bool,
    #[serde(default)]
    pub expected_annual_return: Option<f64>,
}

impl Default for GoalContributionRule {
    fn default() -> Self {
        Self {
            monthly_amount: 0.0,
            source_currency: default_jpy(),
            allow_fx_conversion: false,
            expected_annual_return: None,
        }
    }
}

/// Persisted financial goal with currency, priority, earmarks, and funding restrictions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinancialGoalRecord {
    pub goal_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub name: String,
    #[serde(default)]
    pub goal_kind: GoalKind,
    pub target_amount: f64,
    #[serde(default = "default_jpy")]
    pub currency: String,
    #[serde(default)]
    pub deadline_date: Option<NaiveDate>,
    #[serde(default)]
    pub recurring_cadence: Option<RecurrenceCadence>,
    #[serde(default = "default_priority")]
    pub priority: u32,
    #[serde(default)]
    pub inflation_indexed: bool,
    #[serde(default)]
    pub inflation_rate_override: Option<f64>,
    #[serde(default)]
    pub eligible_account_ids: Vec<String>,
    /// Explicit currency/account reserve earmarks allocated exclusively to this goal.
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
    pub home_purchase_plan: Option<HomePurchasePlan>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineEventKind {
    SalaryChange,
    Bonus,
    HousingSupportLoss,
    BusinessIncomeChange,
    Relocation,
    OneOffExpense,
    OneOffInflow,
    RateReset,
    GoalInstallment,
    MortgageDrawdown,
    TaxPayment,
    ContributionChange,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub event_id: String,
    pub date: NaiveDate,
    pub kind: TimelineEventKind,
    pub label: String,
    /// Monthly delta for recurring events (SalaryChange, HousingSupportLoss, BusinessIncomeChange)
    /// or lump-sum amount for one-off events (positive = inflow, negative = outflow).
    pub amount: f64,
    #[serde(default = "default_jpy")]
    pub currency: String,
    #[serde(default)]
    pub entity_scope: EntityScope,
    #[serde(default)]
    pub target_account_id: Option<String>,
    #[serde(default)]
    pub target_goal_id: Option<String>,
    #[serde(default)]
    pub new_apr: Option<f64>,
}

/// Named, versioned financial plan supporting non-destructive comparison.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthPlanRecord {
    pub plan_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub name: String,
    #[serde(default = "default_revision")]
    pub version: u64,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default = "default_jpy")]
    pub reporting_currency: String,
    #[serde(default)]
    pub assumptions: PlanningAssumptions,
    #[serde(default)]
    pub events: Vec<TimelineEvent>,
    /// Optional goal priority overrides (goal_id -> priority) for what-if comparison.
    #[serde(default)]
    pub goal_priority_overrides: IndexMap<String, u32>,
    /// Optional monthly contribution overrides (goal_id -> monthly native amount).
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
    pub archived: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

// ============================================================================
// Computed Analytics Outputs & Shared Run Manifest
// ============================================================================

/// Shared reproducibility manifest attached to every balance sheet, projection, stress,
/// Monte Carlo, and allocation output.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WealthRunManifest {
    pub run_ref: String,
    pub household_id: String,
    pub as_of_date: String,
    pub reporting_currency: String,
    pub entity_view: EntityViewMode,
    pub engine_version: String,
    pub schema_version: u32,
    #[serde(default)]
    pub fx_as_of_date: Option<String>,
    #[serde(default)]
    pub fx_rates_per_usd: IndexMap<String, f64>,
    #[serde(default)]
    pub snapshot_ids: Vec<String>,
    #[serde(default)]
    pub linked_portfolio_ids: Vec<String>,
    #[serde(default)]
    pub plan_id: Option<String>,
    #[serde(default)]
    pub plan_version: Option<u64>,
    #[serde(default)]
    pub assumptions_digest: String,
    #[serde(default)]
    pub holdings_digest: String,
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceSheetInclusion {
    pub item_id: String,
    /// Identity of the item across dates and sources; `item_id` can differ between snapshots.
    #[serde(default)]
    pub canonical_key: String,
    /// Saved account this line belongs to; an itemised account has several lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticker: Option<String>,
    pub account_kind: WealthAccountKind,
    pub entity_scope: EntityScope,
    #[serde(default)]
    pub member_label: Option<String>,
    pub currency: String,
    pub is_liability: bool,
    pub liquidity_tier: WealthLiquidityTier,
    pub quote_basis: QuoteBasis,
    pub units: Option<f64>,
    pub unit_price: Option<f64>,
    pub native_value: Option<f64>,
    pub reporting_value: Option<f64>,
    pub value_only: bool,
    pub risk_modeled: bool,
    pub source_system: String,
    pub valuation_as_of: Option<NaiveDate>,
    pub is_stale: bool,
    pub available_from_date: Option<NaiveDate>,
    pub maturity_date: Option<NaiveDate>,
    #[serde(default)]
    pub restrictions: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Repayment terms of a loan, in `currency`, with the monthly payment always filled in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loan_terms: Option<MortgageTerms>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceSheetExclusion {
    pub item_id: String,
    pub name: String,
    pub currency: String,
    pub native_value: Option<f64>,
    pub reason_code: String,
    pub explanation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbiguousMatchNote {
    pub key: String,
    pub candidate_ids: Vec<String>,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurrencyLiquiditySummary {
    pub currency: String,
    pub immediate_cash_native: f64,
    pub near_cash_native: f64,
    pub marketable_native: f64,
    pub restricted_native: f64,
    pub illiquid_native: f64,
    pub liabilities_native: f64,
    pub protected_reserves_native: f64,
    pub card_settlement_set_aside_native: f64,
    pub goal_earmarks_native: f64,
    pub free_cash_native: f64,
    pub free_cash_reporting: f64,
    pub fx_to_reporting: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeasureDefinition {
    pub key: String,
    pub label: String,
    pub formula: String,
    pub period_or_basis: String,
}

/// Complete, explainable household balance sheet with deduplication transparency.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HouseholdBalanceSheet {
    pub manifest: WealthRunManifest,
    pub scope_label: String,
    pub reporting_currency: String,
    pub data_complete: bool,
    pub subtotal_label: String,
    pub gross_assets: f64,
    pub liabilities: f64,
    pub net_worth: f64,
    pub liquid_assets: f64,
    pub cash_on_hand: f64,
    pub marketable_proceeds_before_sale_costs: f64,
    pub protected_reserves: f64,
    pub card_obligations_set_aside: f64,
    pub goal_earmarks_total: f64,
    pub available_cash_after_commitments_base_ccy_only: f64,
    pub available_cash_after_commitments_all_ccy_spot: f64,
    pub investable_assets: f64,
    pub restricted_wealth: f64,
    pub illiquid_assets: f64,
    pub future_commitments_total: f64,
    pub monthly_debt_service: f64,
    pub unknown_value_count: usize,
    pub stale_item_count: usize,
    pub risk_modeled_assets: f64,
    pub unmodeled_assets: f64,
    pub liquidity_by_currency: Vec<CurrencyLiquiditySummary>,
    pub inclusions: Vec<BalanceSheetInclusion>,
    pub exclusions: Vec<BalanceSheetExclusion>,
    pub control_checks: Vec<ControlCheckVariance>,
    pub ambiguous_matches: Vec<AmbiguousMatchNote>,
    pub warnings: Vec<String>,
    pub definitions: Vec<MeasureDefinition>,
    pub disclaimer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetWorthHistoryPoint {
    pub as_of_date: NaiveDate,
    pub gross_assets: f64,
    pub liabilities: f64,
    pub net_worth: f64,
    pub liquid_assets: f64,
    pub unknown_value_count: usize,
    pub snapshot_id: Option<String>,
}

/// Non-overlapping net-worth change reconciliation waterfall.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetWorthChangeWaterfall {
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub reporting_currency: String,
    pub opening_net_worth: f64,
    pub closing_net_worth: f64,
    pub total_change: f64,
    pub external_flows: f64,
    pub market_moves: f64,
    pub fx_effect: f64,
    pub debt_principal_change: f64,
    pub coverage_change: f64,
    pub unexplained_residual: f64,
    pub attribution_complete: bool,
    pub insufficient_attribution_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthHistoryResponse {
    pub manifest: WealthRunManifest,
    pub points: Vec<NetWorthHistoryPoint>,
    pub latest_waterfall: Option<NetWorthChangeWaterfall>,
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

// ============================================================================
// Cash Flow Analysis & Liquidity Runway
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CashflowMonthlySummary {
    pub month: String,
    pub currency: String,
    pub income: f64,
    pub actual_spending: f64,
    pub normalized_spending: f64,
    pub essential_spending: f64,
    pub discretionary_spending: f64,
    pub loan_interest_expense: f64,
    pub loan_principal_paid: f64,
    pub card_purchases: f64,
    pub card_settlements: f64,
    pub closing_card_debt_delta: f64,
    pub internal_transfers_eliminated: f64,
    pub transfer_fees: f64,
    pub reimbursements_offset: f64,
    pub exceptional_costs: f64,
    pub business_gross_revenue: f64,
    pub business_expenses: f64,
    pub business_taxes: f64,
    pub business_net_profit: f64,
    pub owner_distributions: f64,
    pub economic_saving: f64,
    pub liquid_cash_movement: f64,
    /// Investment purchases minus sales.
    #[serde(default)]
    pub net_investment: f64,
    pub saving_rate: Option<f64>,
    pub saving_rate_denominator: String,
    pub data_detail_status: String,
    pub summary_rows_ignored_due_to_itemized: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CashflowAnalysisResult {
    pub manifest: WealthRunManifest,
    pub entity_view: EntityViewMode,
    pub reporting_currency: String,
    pub months: Vec<CashflowMonthlySummary>,
    pub average_monthly_income: f64,
    pub average_actual_spending: f64,
    pub average_normalized_spending: f64,
    pub average_essential_spending: f64,
    pub average_saving: f64,
    pub overall_saving_rate: Option<f64>,
    pub category_totals_actual: IndexMap<String, f64>,
    pub category_totals_normalized: IndexMap<String, f64>,
    pub review_queue_count: usize,
    pub review_queue_entry_ids: Vec<String>,
    pub warnings: Vec<String>,
    pub definitions: Vec<MeasureDefinition>,
    pub disclaimer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardCashCalendarEntry {
    pub date: NaiveDate,
    pub label: String,
    pub currency: String,
    pub inflow: f64,
    pub outflow: f64,
    pub ending_cash_native: f64,
    pub ending_cash_reporting: f64,
    pub buffer_breached: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiquidityRunwayResult {
    pub manifest: WealthRunManifest,
    pub reporting_currency: String,
    pub horizon_months: u32,
    pub available_cash_reporting: f64,
    pub protected_reserves_reporting: f64,
    pub monthly_essential_burn: Option<f64>,
    /// Months of essential expense coverage if income stops immediately.
    /// `None` when essential burn is non-positive or history is insufficient (never fake 0/Inf).
    pub income_stop_runway_months: Option<f64>,
    pub income_stop_status: String,
    pub income_stop_explanation: String,
    pub projected_path_first_deficit_date: Option<NaiveDate>,
    pub projected_path_first_deficit_amount: Option<f64>,
    pub projected_path_first_deficit_currency: Option<String>,
    pub projected_path_status: String,
    pub projected_path_explanation: String,
    pub forward_calendar: Vec<ForwardCashCalendarEntry>,
    pub liquidity_by_currency: Vec<CurrencyLiquiditySummary>,
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

// ============================================================================
// Goal Funding, Deterministic Projections, Monte Carlo, Stress & Allocation
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalFundingAssessment {
    pub goal_id: String,
    pub name: String,
    pub goal_kind: GoalKind,
    pub priority: u32,
    pub currency: String,
    pub deadline_date: Option<NaiveDate>,
    pub months_to_deadline: u32,
    pub target_amount_native: f64,
    pub inflation_adjusted_target_native: f64,
    pub allocated_today_native: f64,
    pub allocated_today_reporting: f64,
    pub native_coverage_pct: f64,
    pub projected_at_deadline_native: f64,
    pub uncovered_gap_today_native: f64,
    pub uncovered_gap_today_reporting: Option<f64>,
    pub uncovered_gap_at_deadline_native: f64,
    pub uncovered_gap_at_deadline_reporting: Option<f64>,
    pub required_monthly_contribution_native: Option<f64>,
    pub planned_monthly_contribution_native: f64,
    pub fx_mismatch: bool,
    pub fx_mismatch_detail: Option<String>,
    pub funding_constraints: Vec<String>,
    pub status: String,
    pub home_mortgage_monthly_payment: Option<f64>,
    pub home_mortgage_post_reset_payment: Option<f64>,
    pub definitive_claim_allowed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalPortfolioSummary {
    pub manifest: WealthRunManifest,
    pub reporting_currency: String,
    pub data_complete: bool,
    pub assessments: Vec<GoalFundingAssessment>,
    pub total_allocated_reporting: f64,
    pub total_uncovered_today_reporting: f64,
    pub remaining_unallocated_by_currency: IndexMap<String, f64>,
    pub conflicts: Vec<String>,
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanGoalDiffRow {
    pub goal_id: String,
    pub name: String,
    pub currency: String,
    pub baseline_gap_native: f64,
    pub comparison_gap_native: f64,
    pub delta_gap_native: f64,
    pub baseline_status: String,
    pub comparison_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanComparisonResult {
    pub baseline_plan_id: String,
    pub baseline_name: String,
    pub comparison_plan_id: String,
    pub comparison_name: String,
    pub reporting_currency: String,
    pub terminal_net_worth_baseline: f64,
    pub terminal_net_worth_comparison: f64,
    pub terminal_net_worth_delta: f64,
    pub first_deficit_baseline: Option<NaiveDate>,
    pub first_deficit_comparison: Option<NaiveDate>,
    pub goal_diffs: Vec<PlanGoalDiffRow>,
    pub assumption_diffs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlyProjectionPoint {
    pub month_index: u32,
    pub date: NaiveDate,
    pub income_reporting: f64,
    pub expenses_and_taxes_reporting: f64,
    pub debt_service_reporting: f64,
    pub goal_payments_reporting: f64,
    pub net_cashflow_reporting: f64,
    pub liquid_cash_nominal: f64,
    pub investable_assets_nominal: f64,
    pub restricted_assets_nominal: f64,
    pub liabilities_nominal: f64,
    pub net_worth_nominal: f64,
    pub net_worth_real: f64,
    pub spendable_resources_nominal: f64,
    pub spendable_resources_real: f64,
    pub zero_return_net_worth_nominal: f64,
    pub shortfall_amount: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeterministicProjectionResult {
    pub manifest: WealthRunManifest,
    pub engine_version: String,
    pub reporting_currency: String,
    pub horizon_months: u32,
    pub assumptions: PlanningAssumptions,
    pub step_ordering: Vec<String>,
    pub points: Vec<MonthlyProjectionPoint>,
    pub first_deficit_date: Option<NaiveDate>,
    pub first_deficit_amount: Option<f64>,
    pub first_deficit_currency: Option<String>,
    pub terminal_net_worth_nominal: f64,
    pub terminal_net_worth_real: f64,
    pub terminal_zero_return_net_worth: f64,
    pub goal_outcomes: Vec<GoalFundingAssessment>,
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

/// Configuration for seeded long-horizon Monte Carlo projections.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonteCarloConfig {
    #[serde(default = "default_mc_horizon")]
    pub horizon_months: u32,
    #[serde(default = "default_mc_paths")]
    pub num_paths: usize,
    #[serde(default = "default_mc_batch")]
    pub batch_size: usize,
    #[serde(default = "default_mc_seed")]
    pub seed: u64,
    #[serde(default)]
    pub plan_id: Option<String>,
    #[serde(default)]
    pub comparison_plan_id: Option<String>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub assumptions_override: Option<PlanningAssumptions>,
    #[serde(default)]
    pub save_run: bool,
    #[serde(default)]
    pub label: Option<String>,
}

fn default_mc_horizon() -> u32 {
    360
}
fn default_mc_paths() -> usize {
    2_000
}
fn default_mc_batch() -> usize {
    500
}
fn default_mc_seed() -> u64 {
    42
}

impl Default for MonteCarloConfig {
    fn default() -> Self {
        Self {
            horizon_months: default_mc_horizon(),
            num_paths: default_mc_paths(),
            batch_size: default_mc_batch(),
            seed: default_mc_seed(),
            plan_id: None,
            comparison_plan_id: None,
            reporting_currency: None,
            as_of_date: None,
            assumptions_override: None,
            save_run: false,
            label: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonteCarloPercentileBand {
    pub month_index: u32,
    pub date: NaiveDate,
    pub net_worth_p10_nominal: f64,
    pub net_worth_p50_nominal: f64,
    pub net_worth_p90_nominal: f64,
    pub net_worth_p10_real: f64,
    pub net_worth_p50_real: f64,
    pub net_worth_p90_real: f64,
    pub spendable_p10_nominal: f64,
    pub spendable_p50_nominal: f64,
    pub spendable_p90_nominal: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalMonteCarloOutcome {
    pub goal_id: String,
    pub name: String,
    pub currency: String,
    pub deadline_date: Option<NaiveDate>,
    pub on_time_funding_probability: f64,
    pub probability_standard_error: f64,
    pub mean_shortfall_when_underfunded: f64,
    pub p90_shortfall_when_underfunded: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonteCarloSimulationResult {
    pub manifest: WealthRunManifest,
    pub sampler_version: String,
    pub horizon_scope_notice: String,
    pub calibration_and_limitations: Vec<String>,
    pub seed: u64,
    pub num_paths: usize,
    pub batch_size: usize,
    pub horizon_months: u32,
    pub reporting_currency: String,
    pub percentile_bands: Vec<MonteCarloPercentileBand>,
    pub goal_outcomes: Vec<GoalMonteCarloOutcome>,
    pub joint_goal_success_probability: f64,
    pub joint_success_standard_error: f64,
    pub liquidity_breach_probability: f64,
    pub median_first_breach_month: Option<u32>,
    pub median_first_breach_date: Option<NaiveDate>,
    pub terminal_net_worth_p10_nominal: f64,
    pub terminal_net_worth_p50_nominal: f64,
    pub terminal_net_worth_p90_nominal: f64,
    pub terminal_net_worth_p50_real: f64,
    pub max_deterministic_deviation: Option<f64>,
    pub comparison_delta_joint_success: Option<f64>,
    pub comparison_delta_terminal_p50: Option<f64>,
    pub runtime_ms: u64,
    pub peak_batch_memory_bytes: usize,
    pub missing_coverage_notes: Vec<String>,
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

// ============================================================================
// Integrated Household Stress & Goal-Aware Allocation Proposal
// ============================================================================

/// Combined market, FX, income, housing, business, rate, and payment-timing household stress.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HouseholdStressSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub plan_id: Option<String>,
    /// Uniform shock applied ONLY to risk-modeled equities/funds (e.g. `-0.20` for -20%).
    #[serde(default)]
    pub equity_price_shock_pct: f64,
    /// Optional per-ticker or per-account price shock overrides.
    #[serde(default)]
    pub ticker_shocks_pct: IndexMap<String, f64>,
    /// Currency shocks as % change in `CCY_per_reporting` or `USD/JPY` style pair overrides.
    /// Map key: ISO currency code (e.g. `"USD"` -> `-0.10` means USD weakens 10% vs reporting CCY).
    #[serde(default)]
    pub fx_shocks_vs_reporting_pct: IndexMap<String, f64>,
    /// Explicit pair shocks like `"USDJPY": -0.10` (means USD/JPY falls 10%, i.e. 150 -> 135).
    #[serde(default)]
    pub fx_pair_shocks_pct: IndexMap<String, f64>,
    /// Optional shock to real property valuations (applied ONLY to `Property` accounts).
    #[serde(default)]
    pub property_shock_pct: f64,
    /// Mortgage / variable-rate APR increase in percentage points (e.g. `+0.015` = +150 bps).
    #[serde(default)]
    pub mortgage_rate_shock_apr: f64,
    /// Monthly household salary/employment income shock (negative = loss, e.g. `-0.30` = -30%).
    #[serde(default)]
    pub employment_income_shock_pct: f64,
    /// Monthly housing support loss in native currency (positive amount lost per month).
    #[serde(default)]
    pub housing_support_loss_monthly: f64,
    #[serde(default)]
    pub housing_support_loss_currency: Option<String>,
    /// Business distribution shock (e.g. `-0.50` = -50% distributions).
    #[serde(default)]
    pub business_distribution_shock_pct: f64,
    /// Optional accelerated foreign-currency payment event (e.g. earlier overseas payment).
    #[serde(default)]
    pub accelerated_payment: Option<AcceleratedPaymentShock>,
    /// Horizon in months to evaluate cashflow / liquidity / goal breakdown under the stress.
    #[serde(default = "default_stress_horizon")]
    pub horizon_months: u32,
    #[serde(default)]
    pub save_run: bool,
}

fn default_stress_horizon() -> u32 {
    24
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceleratedPaymentShock {
    pub label: String,
    pub amount: f64,
    pub currency: String,
    pub month_offset: u32,
    #[serde(default)]
    pub target_goal_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StressPositionImpact {
    pub item_id: String,
    pub name: String,
    pub account_kind: WealthAccountKind,
    pub currency: String,
    pub baseline_reporting: f64,
    pub stressed_reporting: f64,
    pub price_effect_reporting: f64,
    pub fx_effect_reporting: f64,
    pub compounded_interaction_reporting: f64,
    pub total_change_reporting: f64,
    pub risk_covered: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StressComponentReconciliation {
    pub position_price_effect: f64,
    pub fx_effect: f64,
    pub compounded_interaction_effect: f64,
    pub property_effect: f64,
    pub liability_and_rate_effect: f64,
    pub cumulative_income_and_payment_effect: f64,
    pub total_net_worth_impact: f64,
    pub unmodeled_exposure_reporting: f64,
    pub unmodeled_item_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HouseholdStressResult {
    pub manifest: WealthRunManifest,
    pub scenario_name: String,
    pub reporting_currency: String,
    pub baseline_net_worth: f64,
    pub stressed_net_worth: f64,
    pub net_worth_change: f64,
    pub baseline_available_cash: f64,
    pub stressed_available_cash: f64,
    pub reconciliation: StressComponentReconciliation,
    pub position_impacts: Vec<StressPositionImpact>,
    pub first_liquidity_breach_date: Option<NaiveDate>,
    pub first_liquidity_breach_amount: Option<f64>,
    pub first_liquidity_breach_currency: Option<String>,
    pub affected_goals: Vec<GoalFundingAssessment>,
    pub what_breaks_first: String,
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

/// Request for goal-aware allocation proposal over investable surplus.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalAllocationRequest {
    #[serde(default)]
    pub selector: Option<UnifiedPortfolioSelector>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub plan_id: Option<String>,
    #[serde(default)]
    pub objective: Option<String>,
    #[serde(default)]
    pub max_turnover: Option<f64>,
    #[serde(default)]
    pub preserve_wrappers: Vec<String>,
    #[serde(default)]
    pub share_rounding: Option<ShareRoundingMode>,
    #[serde(default)]
    pub estimated_transaction_cost_bps: Option<f64>,
    #[serde(default)]
    pub save_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AllocationCandidateEvaluation {
    pub candidate_id: String,
    pub label: String,
    pub evaluation_kind: String,
    pub expected_return_annual: f64,
    pub expected_vol_annual: f64,
    pub worst_stress_loss_reporting: f64,
    pub goal_shortfall_reporting: f64,
    pub turnover_pct: f64,
    pub estimated_cost_reporting: f64,
    pub feasible: bool,
    pub binding_constraints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalAllocationProposalResult {
    pub manifest: WealthRunManifest,
    pub reporting_currency: String,
    pub objective_stated: String,
    pub ranking_methodology: String,
    pub certified: bool,
    pub acceptance_blocked: bool,
    pub blocking_reasons: Vec<String>,
    pub gross_liquid_and_marketable: f64,
    pub protected_reserves_deducted: f64,
    pub debt_service_and_card_deducted: f64,
    pub dated_goal_earmarks_deducted: f64,
    pub investable_surplus_reporting: f64,
    pub locked_and_restricted_excluded: f64,
    pub baseline_candidate: AllocationCandidateEvaluation,
    pub proposed_candidates: Vec<AllocationCandidateEvaluation>,
    pub recommended_candidate_id: Option<String>,
    pub binding_constraints: Vec<String>,
    pub upstream_optimizer_used: bool,
    pub upstream_optimizer_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_feasibility_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_trade_ready: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_min_required_turnover: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_run_manifest: Option<crate::wealth::RunManifest>,
    pub warnings: Vec<String>,
    pub disclaimer: String,
}

// ============================================================================
// Insights, Saved Runs & Jobs
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WealthInsightSeverity {
    ActionRequired,
    Warning,
    Info,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthInsight {
    pub insight_id: String,
    pub severity: WealthInsightSeverity,
    pub category: String,
    pub title: String,
    pub numerical_reason: String,
    pub impact_amount: Option<f64>,
    pub currency: String,
    pub drilldown_view: String,
    pub target_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthInsightsResponse {
    pub manifest: WealthRunManifest,
    pub headline_issue: Option<WealthInsight>,
    pub insights: Vec<WealthInsight>,
    pub disclaimer: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WealthRunKind {
    DeterministicProjection,
    MonteCarloSimulation,
    HouseholdStress,
    GoalAllocation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthRunRecord {
    pub run_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub kind: WealthRunKind,
    pub label: String,
    pub manifest: WealthRunManifest,
    pub input_params: Value,
    pub result: Value,
    #[serde(default)]
    pub seed: Option<u64>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_revision")]
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WealthJobState {
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthJobStatusRecord {
    pub job_id: String,
    pub owner_id: String,
    pub household_id: String,
    pub kind: WealthRunKind,
    pub state: WealthJobState,
    pub progress_pct: u8,
    pub run_id: Option<String>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Overview payload answering the 3 core household decision questions in one call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WealthOverviewResponse {
    pub manifest: WealthRunManifest,
    pub balance_sheet: HouseholdBalanceSheet,
    pub latest_waterfall: Option<NetWorthChangeWaterfall>,
    pub runway: LiquidityRunwayResult,
    pub goals_summary: GoalPortfolioSummary,
    pub insights: WealthInsightsResponse,
    pub active_plan_id: Option<String>,
    pub active_plan_name: Option<String>,
    pub linked_portfolio_count: usize,
    pub account_count: usize,
    pub needs_onboarding: bool,
    pub disclaimer: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rounding_and_currency_normalization_are_documented_and_exact() {
        assert_eq!(normalize_currency(" jpy ").unwrap(), "JPY");
        assert_eq!(normalize_currency("sgd").unwrap(), "SGD");
        assert!(normalize_currency("BTC").is_err());

        assert_eq!(round_currency(1234.5, "JPY"), 1235.0);
        assert_eq!(round_currency(-1234.5, "JPY"), -1235.0);
        assert_eq!(round_currency(123.455, "USD"), 123.46);
        assert_eq!(round_currency(-0.0, "USD"), 0.0);
    }

    #[test]
    fn spreadsheet_formula_sanitization_neutralizes_dangerous_prefixes() {
        assert_eq!(sanitize_spreadsheet_cell("=SUM(A1:A2)"), "'=SUM(A1:A2)");
        assert_eq!(sanitize_spreadsheet_cell("  +100"), "'  +100");
        assert_eq!(sanitize_spreadsheet_cell("-120000"), "'-120000");
        assert_eq!(sanitize_spreadsheet_cell("@cmd"), "'@cmd");
        assert_eq!(sanitize_spreadsheet_cell("Salary JPY"), "Salary JPY");
    }

    #[test]
    fn migration_upgrades_v0_and_fails_closed_on_future_version() {
        let (ver, val, migrated) = migrate_personal_wealth_payload(
            PersonalWealthCollection::Accounts,
            0,
            json!({"account_id": "a1"}),
        )
        .unwrap();
        assert_eq!(ver, PERSONAL_WEALTH_SCHEMA_VERSION);
        assert!(migrated);
        assert_eq!(val["schema_version"], PERSONAL_WEALTH_SCHEMA_VERSION);
        assert_eq!(val["archived"], false);

        let future = migrate_personal_wealth_payload(
            PersonalWealthCollection::Accounts,
            PERSONAL_WEALTH_SCHEMA_VERSION + 1,
            json!({"account_id": "a1"}),
        );
        assert!(future.is_err());
    }

    #[test]
    fn account_valuation_handles_per_10k_units_value_only_and_negative_card_balance() {
        let now = Utc::now();
        let mut fund = WealthAccountRecord {
            account_id: "mf1".into(),
            owner_id: "admin".into(),
            household_id: "default".into(),
            name: "Global Index Fund".into(),
            institution_label: None,
            account_kind: WealthAccountKind::MutualFundPer10k,
            entity_scope: EntityScope::Household,
            member_label: None,
            currency: "JPY".into(),
            is_liability: false,
            is_future_commitment: false,
            units: Some(250_000.0),
            quote_basis: QuoteBasis::Per10000Units,
            unit_price: Some(24_000.0),
            reported_value: None,
            ticker: None,
            valuation_source: "manual".into(),
            valuation_as_of: None,
            liquidity_tier: WealthLiquidityTier::Marketable,
            available_from_date: None,
            maturity_date: None,
            restrictions: vec![],
            tax_wrapper: None,
            locked: false,
            risk_modeled: true,
            mortgage_terms: None,
            source_lineage: SourceLineage::default(),
            tags: vec![],
            notes: None,
            archived: false,
            schema_version: 1,
            revision: 1,
            created_at: now,
            updated_at: now,
        };
        assert_eq!(fund.native_valuation(), Some(600_000.0));

        fund.account_kind = WealthAccountKind::CreditCard;
        fund.quote_basis = QuoteBasis::FaceValue;
        fund.units = None;
        fund.unit_price = None;
        fund.reported_value = Some(-120_000.0);
        assert!(fund.effective_is_liability());
        assert_eq!(fund.native_valuation(), Some(120_000.0));
    }
}
