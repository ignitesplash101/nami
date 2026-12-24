//! Unified multi-asset household portfolio domain model (Phases 2–14).
//!
//! Preserves 100% backward compatibility with legacy weight/shares `SavedPortfolioRecord`
//! documents while adding multi-asset mixed input modes, dynamic portfolio groups,
//! structured & rule-based tags, multicurrency MTM valuation, instrument risk proxies,
//! transaction-aware performance, risk analytics, executable-share optimization,
//! what-if simulation, and multi-source reconciliation.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::schemas::{PortfolioHoldingsMode, PortfolioOptimizeResponse, SavedPortfolioRecord};

// ============================================================================
// Phase 2 — Unified Multi-Asset Holdings Model
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    #[default]
    UsEquity,
    JpEquity,
    SgEquity,
    HkEquity,
    Etf,
    JpMutualFund,
    IntlMutualFund,
    MoneyMarketFund,
    GovtBond,
    CorpBond,
    DcPension,
    RetirementAccount,
    CryptoBtc,
    CryptoEth,
    CryptoLst,
    CryptoOther,
    Cash,
    BankDeposit,
    Fx,
    Commodity,
    ManualAsset,
    Liability,
}

impl AssetClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UsEquity => "us_equity",
            Self::JpEquity => "jp_equity",
            Self::SgEquity => "sg_equity",
            Self::HkEquity => "hk_equity",
            Self::Etf => "etf",
            Self::JpMutualFund => "jp_mutual_fund",
            Self::IntlMutualFund => "intl_mutual_fund",
            Self::MoneyMarketFund => "money_market_fund",
            Self::GovtBond => "govt_bond",
            Self::CorpBond => "corp_bond",
            Self::DcPension => "dc_pension",
            Self::RetirementAccount => "retirement_account",
            Self::CryptoBtc => "crypto_btc",
            Self::CryptoEth => "crypto_eth",
            Self::CryptoLst => "crypto_lst",
            Self::CryptoOther => "crypto_other",
            Self::Cash => "cash",
            Self::BankDeposit => "bank_deposit",
            Self::Fx => "fx",
            Self::Commodity => "commodity",
            Self::ManualAsset => "manual_asset",
            Self::Liability => "liability",
        }
    }

    pub const fn is_cash_like(self) -> bool {
        matches!(self, Self::Cash | Self::BankDeposit | Self::MoneyMarketFund)
    }

    pub const fn is_retirement(self) -> bool {
        matches!(self, Self::DcPension | Self::RetirementAccount)
    }

    pub const fn is_crypto(self) -> bool {
        matches!(
            self,
            Self::CryptoBtc | Self::CryptoEth | Self::CryptoLst | Self::CryptoOther
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PositionInputMode {
    #[default]
    Shares,
    FundUnits,
    CryptoQuantity,
    MonetaryBalance,
    ManualValuation,
    Weight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ValuationMethod {
    #[default]
    DirectMarket,
    ManualPrice,
    ManualTotal,
    ImportedNav,
    CashPar,
    HypotheticalWeight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LiquidityTier {
    Immediate,
    ShortTerm,
    #[default]
    Liquid,
    Restricted,
    Retirement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RiskProxyMode {
    #[default]
    DirectMarket,
    EtfProxy,
    CompositeProxy,
    CurrencyHedgedProxy,
    CustomFactors,
    Lookthrough,
    Unmodeled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskProxyConfig {
    #[serde(default)]
    pub mode: RiskProxyMode,
    /// Proxy ticker -> weight (e.g. `{"ACWI": 0.30, "BND": 0.70}`).
    #[serde(default)]
    pub proxy_weights: IndexMap<String, f64>,
    #[serde(default)]
    pub currency_hedged: bool,
    #[serde(default)]
    pub hedge_currency: Option<String>,
    /// Proxies in `proxy_weights` the hedge does not cover; empty when all of them are hedged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unhedged_proxies: Vec<String>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub custom_factor_betas: IndexMap<String, f64>,
    #[serde(default = "default_proxy_confidence")]
    pub confidence: String,
    #[serde(default)]
    pub provenance: String,
    #[serde(default)]
    pub tracking_diff_bps: Option<f64>,
}

fn default_proxy_confidence() -> String {
    "high".to_string()
}

impl Default for RiskProxyConfig {
    fn default() -> Self {
        Self {
            mode: RiskProxyMode::DirectMarket,
            proxy_weights: IndexMap::new(),
            currency_hedged: false,
            hedge_currency: None,
            unhedged_proxies: Vec::new(),
            benchmark: None,
            custom_factor_betas: IndexMap::new(),
            confidence: default_proxy_confidence(),
            provenance: String::new(),
            tracking_diff_bps: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaxLot {
    pub lot_id: String,
    pub quantity: f64,
    #[serde(default)]
    pub acquisition_price: Option<f64>,
    #[serde(default)]
    pub acquisition_date: Option<NaiveDate>,
    #[serde(default = "default_usd")]
    pub currency: String,
    #[serde(default)]
    pub cost_basis: Option<f64>,
    #[serde(default)]
    pub notes: String,
}

fn default_usd() -> String {
    "USD".to_string()
}

fn default_unit_multiplier() -> f64 {
    1.0
}

fn default_now() -> DateTime<Utc> {
    Utc::now()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionRecord {
    pub position_id: String,
    #[serde(default)]
    pub instrument_id: Option<String>,
    #[serde(default)]
    pub instrument_name: String,
    #[serde(default)]
    pub ticker: String,
    #[serde(default)]
    pub isin: Option<String>,
    #[serde(default)]
    pub exchange: Option<String>,
    #[serde(default)]
    pub asset_class: AssetClass,
    #[serde(default)]
    pub input_mode: PositionInputMode,
    /// Actual share count, fund units, crypto units, monetary balance, or weight (for `Weight`).
    #[serde(default)]
    pub quantity: f64,
    /// Multiplier converting `quantity * price` to local currency value (e.g. `0.0001` for JP funds quoted per 10,000 units).
    #[serde(default = "default_unit_multiplier")]
    pub unit_multiplier: f64,
    #[serde(default)]
    pub quotation_convention: Option<String>,
    #[serde(default = "default_usd")]
    pub currency: String,
    #[serde(default)]
    pub avg_acquisition_price: Option<f64>,
    #[serde(default)]
    pub original_investment_amount: Option<f64>,
    #[serde(default)]
    pub acquisition_date: Option<NaiveDate>,
    #[serde(default)]
    pub manual_price: Option<f64>,
    #[serde(default)]
    pub manual_market_value: Option<f64>,
    #[serde(default)]
    pub manual_valuation_date: Option<NaiveDate>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub brokerage: Option<String>,
    #[serde(default)]
    pub owner_label: Option<String>,
    #[serde(default)]
    pub tax_wrapper: Option<String>,
    #[serde(default)]
    pub liquidity_tier: Option<LiquidityTier>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub data_source: Option<String>,
    #[serde(default)]
    pub valuation_method: ValuationMethod,
    #[serde(default)]
    pub risk_proxy: Option<RiskProxyConfig>,
    #[serde(default)]
    pub tax_lots: Vec<TaxLot>,
    #[serde(default)]
    pub is_liability: bool,
    /// Optional stable source-portfolio lineage ID for positions copied into reference snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_portfolio_id: Option<String>,
    /// Optional multi-account source portfolio IDs when a consolidated snapshot position aggregates lots across accounts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_portfolio_ids: Vec<String>,
    /// Optional multi-account source position IDs matching this snapshot position.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_position_ids: Vec<String>,
    /// Optional stable cross-book position/lot lineage key used for exact snapshot deduplication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage_key: Option<String>,
    #[serde(default = "default_now")]
    pub updated_at: DateTime<Utc>,
}

impl PositionRecord {
    /// Effective liquidity tier derived from explicit override or asset class.
    pub fn effective_liquidity(&self) -> LiquidityTier {
        if let Some(tier) = self.liquidity_tier {
            return tier;
        }
        match self.asset_class {
            AssetClass::Cash | AssetClass::BankDeposit => LiquidityTier::Immediate,
            AssetClass::MoneyMarketFund => LiquidityTier::ShortTerm,
            AssetClass::DcPension | AssetClass::RetirementAccount => LiquidityTier::Retirement,
            AssetClass::ManualAsset => LiquidityTier::Restricted,
            _ => LiquidityTier::Liquid,
        }
    }

    /// Cost basis in local currency (either explicit original investment amount, sum of tax lots,
    /// or `quantity * avg_acquisition_price * unit_multiplier`).
    pub fn local_cost_basis(&self) -> Option<f64> {
        self.local_cost_basis_with_multiplier(self.unit_multiplier)
    }

    /// Cost basis in local currency using an effective `unit_multiplier` (e.g. inherited
    /// `0.0001` from the instrument catalog for Japanese mutual funds quoted per 10,000 units).
    pub fn local_cost_basis_with_multiplier(&self, unit_mult: f64) -> Option<f64> {
        let eff_mult = if unit_mult.is_finite() && unit_mult > 0.0 {
            unit_mult
        } else {
            1.0
        };
        if let Some(amt) = self.original_investment_amount {
            if amt.is_finite() && amt >= 0.0 {
                return Some(amt);
            }
        }
        if !self.tax_lots.is_empty() {
            let mut sum = 0.0;
            let mut any = false;
            for lot in &self.tax_lots {
                if let Some(cb) = lot.cost_basis.filter(|v| v.is_finite()) {
                    sum += cb;
                    any = true;
                } else if let Some(p) = lot.acquisition_price.filter(|v| v.is_finite()) {
                    sum += lot.quantity * p * eff_mult;
                    any = true;
                }
            }
            if any {
                return Some(sum);
            }
        }
        self.avg_acquisition_price
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|p| self.quantity * p * eff_mult)
    }

    /// Infer asset class, currency, and input mode cleanly from a legacy ticker symbol.
    pub fn from_legacy_entry(
        portfolio_id: &str,
        ticker: &str,
        amount: f64,
        mode: PortfolioHoldingsMode,
        owner_label: Option<&str>,
        account: Option<&str>,
        updated_at: DateTime<Utc>,
    ) -> Self {
        let norm = ticker.trim().to_ascii_uppercase();
        let (asset_class, currency, input_mode, valuation_method) =
            infer_legacy_classification(&norm, mode == PortfolioHoldingsMode::Shares);
        let position_id = format!("pos_{portfolio_id}_{}", sanitize_pos_id(&norm));
        Self {
            position_id,
            instrument_id: None,
            instrument_name: norm.clone(),
            ticker: norm,
            isin: None,
            exchange: None,
            asset_class,
            input_mode,
            quantity: amount,
            unit_multiplier: 1.0,
            quotation_convention: None,
            currency: currency.to_string(),
            avg_acquisition_price: None,
            original_investment_amount: None,
            acquisition_date: None,
            manual_price: None,
            manual_market_value: None,
            manual_valuation_date: None,
            account: account.map(str::to_string),
            brokerage: None,
            owner_label: owner_label.map(str::to_string),
            tax_wrapper: None,
            liquidity_tier: None,
            tags: Vec::new(),
            notes: String::new(),
            data_source: Some("legacy_portfolio".to_string()),
            valuation_method,
            risk_proxy: None,
            tax_lots: Vec::new(),
            is_liability: false,
            source_portfolio_id: None,
            source_portfolio_ids: Vec::new(),
            source_position_ids: Vec::new(),
            lineage_key: None,
            updated_at,
        }
    }
}

fn sanitize_pos_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

pub fn infer_legacy_classification(
    ticker: &str,
    is_shares: bool,
) -> (AssetClass, &'static str, PositionInputMode, ValuationMethod) {
    if ticker == "CASH" || ticker.starts_with("CASH-") {
        let ccy = match ticker.strip_prefix("CASH-") {
            Some("JPY") => "JPY",
            Some("SGD") => "SGD",
            Some("HKD") => "HKD",
            Some("EUR") => "EUR",
            Some("GBP") => "GBP",
            Some("CAD") => "CAD",
            Some("AUD") => "AUD",
            Some("CHF") => "CHF",
            _ => "USD",
        };
        return if is_shares {
            (
                AssetClass::Cash,
                ccy,
                PositionInputMode::MonetaryBalance,
                ValuationMethod::CashPar,
            )
        } else {
            (
                AssetClass::Cash,
                ccy,
                PositionInputMode::Weight,
                ValuationMethod::HypotheticalWeight,
            )
        };
    }

    if ticker == "BTC-USD" || ticker == "BTC" {
        return (
            AssetClass::CryptoBtc,
            "USD",
            if is_shares {
                PositionInputMode::CryptoQuantity
            } else {
                PositionInputMode::Weight
            },
            if is_shares {
                ValuationMethod::DirectMarket
            } else {
                ValuationMethod::HypotheticalWeight
            },
        );
    }
    if ticker == "ETH-USD" || ticker == "ETH" {
        return (
            AssetClass::CryptoEth,
            "USD",
            if is_shares {
                PositionInputMode::CryptoQuantity
            } else {
                PositionInputMode::Weight
            },
            if is_shares {
                ValuationMethod::DirectMarket
            } else {
                ValuationMethod::HypotheticalWeight
            },
        );
    }
    if ticker == "ETHX-USD" || ticker == "ETHX" || ticker == "STETH-USD" {
        return (
            AssetClass::CryptoLst,
            "USD",
            if is_shares {
                PositionInputMode::CryptoQuantity
            } else {
                PositionInputMode::Weight
            },
            if is_shares {
                ValuationMethod::DirectMarket
            } else {
                ValuationMethod::HypotheticalWeight
            },
        );
    }
    if ticker.ends_with("-USD") {
        return (
            AssetClass::CryptoOther,
            "USD",
            if is_shares {
                PositionInputMode::CryptoQuantity
            } else {
                PositionInputMode::Weight
            },
            if is_shares {
                ValuationMethod::DirectMarket
            } else {
                ValuationMethod::HypotheticalWeight
            },
        );
    }

    // Recognize Yahoo FX pairs (`JPYUSD=X`, `USDJPY=X`, `EURUSD=X`, etc.) as `AssetClass::Fx`
    // rather than silently misclassifying them as `UsEquity`.
    if let Some(pair) = ticker.strip_suffix("=X") {
        if pair.len() == 6 && pair.chars().all(|c| c.is_ascii_alphabetic()) {
            let quote = match &pair[3..6] {
                "JPY" => "JPY",
                "SGD" => "SGD",
                "HKD" => "HKD",
                "EUR" => "EUR",
                "GBP" => "GBP",
                "CAD" => "CAD",
                "AUD" => "AUD",
                "CHF" => "CHF",
                _ => "USD",
            };
            return (
                AssetClass::Fx,
                quote,
                if is_shares {
                    PositionInputMode::Shares
                } else {
                    PositionInputMode::Weight
                },
                if is_shares {
                    ValuationMethod::DirectMarket
                } else {
                    ValuationMethod::HypotheticalWeight
                },
            );
        }
    }

    let (ac, ccy) = if let Some((_, suffix)) = ticker.rsplit_once('.') {
        match suffix {
            "T" => (AssetClass::JpEquity, "JPY"),
            "SI" => (AssetClass::SgEquity, "SGD"),
            "HK" => (AssetClass::HkEquity, "HKD"),
            "L" => (AssetClass::UsEquity, "GBP"),
            "TO" => (AssetClass::UsEquity, "CAD"),
            "SW" => (AssetClass::UsEquity, "CHF"),
            "AX" => (AssetClass::UsEquity, "AUD"),
            "PA" | "DE" | "AS" | "MI" => (AssetClass::UsEquity, "EUR"),
            _ => (AssetClass::UsEquity, "USD"),
        }
    } else if matches!(ticker, "GLD" | "IAU" | "SLV" | "USO" | "DBC" | "PPLT") {
        (AssetClass::Commodity, "USD")
    } else if matches!(
        ticker,
        "SPY"
            | "VOO"
            | "VTI"
            | "QQQ"
            | "ACWI"
            | "VT"
            | "URTH"
            | "EFA"
            | "EWJ"
            | "EWY"
            | "TLT"
            | "SHY"
            | "IEF"
            | "HYG"
            | "SGOV"
            | "BIL"
            | "SMH"
            | "UUP"
            | "USMV"
            | "QUAL"
            | "MTUM"
            | "VLUE"
            | "SIZE"
            | "XLK"
            | "XLF"
            | "XLE"
            | "XLV"
            | "XLI"
            | "XLY"
            | "XLP"
            | "XLU"
            | "XLB"
            | "XLRE"
            | "XLC"
    ) {
        (AssetClass::Etf, "USD")
    } else {
        (AssetClass::UsEquity, "USD")
    };

    (
        ac,
        ccy,
        if is_shares {
            PositionInputMode::Shares
        } else {
            PositionInputMode::Weight
        },
        if is_shares {
            ValuationMethod::DirectMarket
        } else {
            ValuationMethod::HypotheticalWeight
        },
    )
}

/// Extract canonical `PositionRecord` list from any `SavedPortfolioRecord`, transparently
/// lifting legacy `position_quantities` / `holdings` maps when `positions` is empty.
pub fn effective_positions_for_portfolio(record: &SavedPortfolioRecord) -> Vec<PositionRecord> {
    if !record.positions.is_empty() {
        return record.positions.clone();
    }
    let updated_at = record.updated_at.unwrap_or(record.created_at);
    if record.holdings_mode == PortfolioHoldingsMode::Shares {
        if let Some(ref qtys) = record.position_quantities {
            return qtys
                .iter()
                .map(|(t, &q)| {
                    PositionRecord::from_legacy_entry(
                        &record.id,
                        t,
                        q,
                        PortfolioHoldingsMode::Shares,
                        record.owner_label.as_deref(),
                        record.account.as_deref().or(Some(record.name.as_str())),
                        updated_at,
                    )
                })
                .collect();
        }
    }
    record
        .holdings
        .iter()
        .map(|(t, &w)| {
            PositionRecord::from_legacy_entry(
                &record.id,
                t,
                w,
                PortfolioHoldingsMode::Weights,
                record.owner_label.as_deref(),
                record.account.as_deref().or(Some(record.name.as_str())),
                updated_at,
            )
        })
        .collect()
}

// ============================================================================
// Phase 3 & 4 — Portfolio Groups, Structured Tags & Dynamic Grouping AST
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PortfolioGroupKind {
    #[default]
    Static,
    Dynamic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TagCategory {
    Owner,
    Account,
    Geography,
    TaxTreatment,
    Theme,
    Strategy,
    Liquidity,
    Risk,
    Metadata,
    #[default]
    Custom,
}

/// Explicit structural role of a saved portfolio record (source account vs reference snapshot vs proposal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PortfolioRole {
    #[default]
    SourceAccount,
    DerivedGroup,
    ReferenceSnapshot,
    TargetProposal,
}

/// Split `#`-delimited legacy tag strings (e.g. `"#Household#partial#actual-units#2026-12-12"`)
/// into clean individual trimmed tags while preserving original order and deduplicating case-insensitively.
pub fn split_normalized_tags(raw_tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in raw_tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = if trimmed.contains('#') {
            trimmed
                .split('#')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            vec![trimmed]
        };
        for part in parts {
            if !out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(part))
            {
                out.push(part.to_string());
            }
        }
    }
    out
}

/// Returns `true` when a tag carries operational, import, date, or account-snapshot metadata
/// rather than an investment theme/strategy (so it never pollutes `largest_theme` or thematic charts).
pub fn is_operational_metadata_tag(tag: &str) -> bool {
    let t = tag.trim();
    if t.is_empty() {
        return true;
    }
    let low = t.to_ascii_lowercase();
    // Exact ISO/slash date tags (e.g. 2026-12-12 or 2026/12/12)
    let bytes = low.as_bytes();
    if bytes.len() == 10
        && (bytes[4] == b'-' || bytes[4] == b'/')
        && (bytes[7] == b'-' || bytes[7] == b'/')
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    if matches!(
        low.as_str(),
        "household"
            | "partial"
            | "actual-units"
            | "actual_units"
            | "actual-shares"
            | "actual_shares"
            | "consolidated"
            | "aggregate"
            | "aggregate-snapshot"
            | "consolidated-snapshot"
            | "reference-snapshot"
            | "snapshot"
            | "imported"
            | "reconciled"
            | "target-proposal"
            | "optimized"
            | "optimized-target"
            | "hypothetical-proposal"
            | "manual"
            | "legacy"
    ) {
        return true;
    }
    for prefix in [
        "metadata:",
        "import:",
        "sync:",
        "source:",
        "as-of:",
        "as_of:",
        "snapshot:",
        "date:",
        "batch:",
    ] {
        if low.starts_with(prefix) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TagOverlapMode {
    #[default]
    UniqueConsolidated,
    OverlappingThematic,
    MutuallyExclusive,
    Fractional,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TagFilterExpr {
    And {
        clauses: Vec<TagFilterExpr>,
    },
    Or {
        clauses: Vec<TagFilterExpr>,
    },
    Not {
        clause: Box<TagFilterExpr>,
    },
    HasTag {
        #[serde(default)]
        category: Option<String>,
        tag: String,
    },
    AssetClassIn {
        values: Vec<AssetClass>,
    },
    CurrencyIn {
        values: Vec<String>,
    },
    AccountIn {
        values: Vec<String>,
    },
    BrokerageIn {
        values: Vec<String>,
    },
    OwnerIn {
        values: Vec<String>,
    },
    TaxWrapperIn {
        values: Vec<String>,
    },
    LiquidityIn {
        values: Vec<LiquidityTier>,
    },
    PortfolioIn {
        values: Vec<String>,
    },
    TickerIn {
        values: Vec<String>,
    },
    MinMarketValue {
        amount: f64,
    },
    MaxMarketValue {
        amount: f64,
    },
    MinWeight {
        weight: f64,
    },
    MaxWeight {
        weight: f64,
    },
    Untagged,
}

/// Evaluate a Boolean `TagFilterExpr` against a position (and optional portfolio metadata / MTM).
#[allow(clippy::too_many_arguments)]
pub fn eval_tag_filter(
    expr: &TagFilterExpr,
    pos: &PositionRecord,
    portfolio_id: &str,
    portfolio_tags: &[String],
    inherited_tags: &[String],
    market_value_reporting: Option<f64>,
    weight: Option<f64>,
) -> bool {
    match expr {
        TagFilterExpr::And { clauses } => clauses.iter().all(|c| {
            eval_tag_filter(
                c,
                pos,
                portfolio_id,
                portfolio_tags,
                inherited_tags,
                market_value_reporting,
                weight,
            )
        }),
        TagFilterExpr::Or { clauses } => clauses.iter().any(|c| {
            eval_tag_filter(
                c,
                pos,
                portfolio_id,
                portfolio_tags,
                inherited_tags,
                market_value_reporting,
                weight,
            )
        }),
        TagFilterExpr::Not { clause } => !eval_tag_filter(
            clause,
            pos,
            portfolio_id,
            portfolio_tags,
            inherited_tags,
            market_value_reporting,
            weight,
        ),
        TagFilterExpr::HasTag { category, tag } => {
            let needle = tag.trim().to_ascii_lowercase();
            let prefixed = category
                .as_deref()
                .map(|c| format!("{}:{}", c.trim().to_ascii_lowercase(), needle));
            let matches_tag = |t: &str| {
                let low = t.trim().to_ascii_lowercase();
                if low == needle {
                    return true;
                }
                if let Some(ref p) = prefixed {
                    if low == *p {
                        return true;
                    }
                }
                // Match suffix when category isn't specified (e.g. "theme:ai" matches "ai")
                if category.is_none() {
                    if let Some((_, val)) = low.split_once(':') {
                        if val.trim() == needle {
                            return true;
                        }
                    }
                }
                false
            };
            pos.tags.iter().any(|t| matches_tag(t))
                || portfolio_tags.iter().any(|t| matches_tag(t))
                || inherited_tags.iter().any(|t| matches_tag(t))
                || pos.tax_wrapper.as_deref().is_some_and(matches_tag)
                || pos.owner_label.as_deref().is_some_and(matches_tag)
                || pos.account.as_deref().is_some_and(matches_tag)
        }
        TagFilterExpr::AssetClassIn { values } => values.contains(&pos.asset_class),
        TagFilterExpr::CurrencyIn { values } => values
            .iter()
            .any(|v| v.trim().eq_ignore_ascii_case(&pos.currency)),
        TagFilterExpr::AccountIn { values } => pos.account.as_deref().is_some_and(|a| {
            values
                .iter()
                .any(|v| v.trim().eq_ignore_ascii_case(a.trim()))
        }),
        TagFilterExpr::BrokerageIn { values } => pos.brokerage.as_deref().is_some_and(|b| {
            values
                .iter()
                .any(|v| v.trim().eq_ignore_ascii_case(b.trim()))
        }),
        TagFilterExpr::OwnerIn { values } => pos.owner_label.as_deref().is_some_and(|o| {
            values
                .iter()
                .any(|v| v.trim().eq_ignore_ascii_case(o.trim()))
        }),
        TagFilterExpr::TaxWrapperIn { values } => pos.tax_wrapper.as_deref().is_some_and(|tw| {
            values
                .iter()
                .any(|v| v.trim().eq_ignore_ascii_case(tw.trim()))
        }),
        TagFilterExpr::LiquidityIn { values } => values.contains(&pos.effective_liquidity()),
        TagFilterExpr::PortfolioIn { values } => values.iter().any(|v| v == portfolio_id),
        TagFilterExpr::TickerIn { values } => values
            .iter()
            .any(|v| v.trim().eq_ignore_ascii_case(&pos.ticker)),
        TagFilterExpr::MinMarketValue { amount } => {
            market_value_reporting.is_some_and(|mv| mv >= *amount)
        }
        TagFilterExpr::MaxMarketValue { amount } => {
            market_value_reporting.is_some_and(|mv| mv <= *amount)
        }
        TagFilterExpr::MinWeight { weight: min_w } => weight.is_some_and(|w| w >= *min_w),
        TagFilterExpr::MaxWeight { weight: max_w } => weight.is_some_and(|w| w <= *max_w),
        TagFilterExpr::Untagged => pos.tags.is_empty() && portfolio_tags.is_empty(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioGroupRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: PortfolioGroupKind,
    #[serde(default)]
    pub member_portfolio_ids: Vec<String>,
    #[serde(default)]
    pub member_group_ids: Vec<String>,
    #[serde(default)]
    pub excluded_portfolio_ids: Vec<String>,
    #[serde(default)]
    pub dynamic_rule: Option<TagFilterExpr>,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default = "default_usd")]
    pub reporting_currency: String,
    #[serde(default)]
    pub objectives: String,
    #[serde(default)]
    pub risk_limits: IndexMap<String, f64>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub optimization_constraints: Option<Value>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub archived: bool,
    #[serde(default = "default_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_now")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupSnapshotRecord {
    pub id: String,
    pub group_id: String,
    pub as_of_date: NaiveDate,
    pub reporting_currency: String,
    pub nav: f64,
    pub gross_assets: f64,
    pub total_liabilities: f64,
    #[serde(default)]
    pub member_portfolio_ids: Vec<String>,
    #[serde(default)]
    pub holdings: IndexMap<String, f64>,
    #[serde(default)]
    pub notes: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagDefinition {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: TagCategory,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub parent_tag: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_now")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagRuleRecord {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub condition: TagFilterExpr,
    #[serde(default)]
    pub assign_tags: Vec<String>,
    #[serde(default = "default_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_now")]
    pub updated_at: DateTime<Utc>,
}

fn default_true() -> bool {
    true
}

/// Detect circular references when creating/updating a nested group graph.
pub fn validate_no_group_cycle(
    root_group_id: &str,
    candidate_member_group_ids: &[String],
    all_groups: &[PortfolioGroupRecord],
) -> std::result::Result<(), String> {
    let by_id: HashMap<&str, &PortfolioGroupRecord> =
        all_groups.iter().map(|g| (g.id.as_str(), g)).collect();
    let mut stack: Vec<&str> = candidate_member_group_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut visited: HashSet<&str> = HashSet::new();

    while let Some(cur) = stack.pop() {
        if cur == root_group_id {
            return Err(format!(
                "Circular portfolio group dependency detected involving '{root_group_id}'."
            ));
        }
        if !visited.insert(cur) {
            continue;
        }
        if let Some(group) = by_id.get(cur) {
            for child in &group.member_group_ids {
                stack.push(child.as_str());
            }
        }
    }
    Ok(())
}

/// Resolve all unique leaf portfolio IDs referenced by a static group (recursively traversing
/// nested non-archived groups and respecting exclusions at every level without double-counting).
pub fn resolve_static_group_portfolio_ids(
    group: &PortfolioGroupRecord,
    all_groups: &[PortfolioGroupRecord],
) -> Vec<String> {
    let by_id: HashMap<&str, &PortfolioGroupRecord> =
        all_groups.iter().map(|g| (g.id.as_str(), g)).collect();
    let root_excluded: HashSet<&str> = group
        .excluded_portfolio_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut visited_groups: HashSet<&str> = HashSet::new();
    visited_groups.insert(group.id.as_str());
    let mut seen_portfolios: HashSet<String> = HashSet::new();
    let mut ordered: Vec<String> = Vec::new();

    for pid in &group.member_portfolio_ids {
        if !root_excluded.contains(pid.as_str()) && seen_portfolios.insert(pid.clone()) {
            ordered.push(pid.clone());
        }
    }

    fn walk_child<'a>(
        gid: &'a str,
        by_id: &HashMap<&'a str, &'a PortfolioGroupRecord>,
        inherited_excluded: &HashSet<&'a str>,
        visited_groups: &mut HashSet<&'a str>,
        seen_portfolios: &mut HashSet<String>,
        ordered: &mut Vec<String>,
    ) {
        if !visited_groups.insert(gid) {
            return;
        }
        let Some(child) = by_id.get(gid) else {
            return;
        };
        if child.archived {
            return;
        }
        let mut branch_excluded = inherited_excluded.clone();
        for ex in &child.excluded_portfolio_ids {
            branch_excluded.insert(ex.as_str());
        }
        for pid in &child.member_portfolio_ids {
            if !branch_excluded.contains(pid.as_str()) && seen_portfolios.insert(pid.clone()) {
                ordered.push(pid.clone());
            }
        }
        for nested in &child.member_group_ids {
            walk_child(
                nested.as_str(),
                by_id,
                &branch_excluded,
                visited_groups,
                seen_portfolios,
                ordered,
            );
        }
    }

    for gid in &group.member_group_ids {
        walk_child(
            gid.as_str(),
            &by_id,
            &root_excluded,
            &mut visited_groups,
            &mut seen_portfolios,
            &mut ordered,
        );
    }

    ordered
}

// ============================================================================
// Phase 6 — Instrument Registry & Risk Proxies
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentRecord {
    pub instrument_id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub ticker: String,
    #[serde(default)]
    pub isin: Option<String>,
    #[serde(default)]
    pub exchange: Option<String>,
    #[serde(default)]
    pub asset_class: AssetClass,
    #[serde(default = "default_usd")]
    pub currency: String,
    #[serde(default = "default_unit_multiplier")]
    pub unit_multiplier: f64,
    #[serde(default)]
    pub quotation_convention: String,
    #[serde(default)]
    pub benchmark: Option<String>,
    #[serde(default)]
    pub hedged_currency: Option<String>,
    #[serde(default)]
    pub default_liquidity: LiquidityTier,
    #[serde(default)]
    pub default_tags: Vec<String>,
    #[serde(default)]
    pub risk_proxy: RiskProxyConfig,
    #[serde(default)]
    pub sector: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub notes: String,
    #[serde(default = "default_now")]
    pub updated_at: DateTime<Utc>,
}

// ============================================================================
// Phase 5 — Multicurrency MTM Valuation Output
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PricingStatus {
    Priced,
    Manual,
    Stale,
    Missing,
    CashPar,
    WeightOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskCoverageStatus {
    DirectModeled,
    ProxyModeled,
    Unmodeled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValuedPosition {
    pub position_id: String,
    pub portfolio_id: String,
    pub portfolio_name: String,
    pub instrument_id: Option<String>,
    pub instrument_name: String,
    pub ticker: String,
    pub isin: Option<String>,
    pub asset_class: AssetClass,
    pub input_mode: PositionInputMode,
    pub quantity: f64,
    pub unit_multiplier: f64,
    pub original_currency: String,
    pub avg_acquisition_price: Option<f64>,
    pub cost_basis_local: Option<f64>,
    pub cost_basis_reporting: Option<f64>,
    pub current_price_local: Option<f64>,
    pub prev_price_local: Option<f64>,
    /// Minor unit a typed `manual_price` is read in (`"GBp"`: pence) when that is not
    /// `original_currency`. `current_price_local` is always in `original_currency`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_price_unit: Option<String>,
    pub price_source: String,
    pub valuation_date: Option<String>,
    pub fx_rate_to_reporting: Option<f64>,
    pub prev_fx_rate_to_reporting: Option<f64>,
    pub fx_date: Option<String>,
    pub local_market_value: Option<f64>,
    pub reporting_market_value: Option<f64>,
    pub weight_nav: Option<f64>,
    pub weight_gross: Option<f64>,
    pub daily_pnl_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_local_pnl_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_fx_pnl_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_cross_pnl_reporting: Option<f64>,
    pub daily_return_pct: Option<f64>,
    pub local_return_pct: Option<f64>,
    pub fx_return_pct: Option<f64>,
    pub unrealized_pnl_local: Option<f64>,
    pub unrealized_pnl_reporting: Option<f64>,
    pub unrealized_return_pct: Option<f64>,
    pub realized_pnl_reporting: f64,
    pub income_reporting: f64,
    pub account: Option<String>,
    pub brokerage: Option<String>,
    pub owner_label: Option<String>,
    pub tax_wrapper: Option<String>,
    pub liquidity_tier: LiquidityTier,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metadata_tags: Vec<String>,
    pub sector: Option<String>,
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage_note: Option<String>,
    pub is_liability: bool,
    pub pricing_status: PricingStatus,
    pub risk_coverage_status: RiskCoverageStatus,
    pub risk_proxy_summary: Option<String>,
    /// Structured proxy ticker -> weight mapping used directly by risk analytics
    /// (avoiding lossy UI summary-string parsing while remaining backward-compatible).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub risk_proxy_weights: IndexMap<String, f64>,
    pub notes: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct StaleOrMissingMarkNote {
    pub ticker: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_price_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_calendar_days: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RunManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_as_of_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_pricing_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_fx_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_factor_date: Option<String>,
    #[serde(default)]
    pub holdings_basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holdings_as_of_date: Option<String>,
    #[serde(default)]
    pub market_timezone: String,
    #[serde(default)]
    pub valuation_currency: String,
    #[serde(default)]
    pub factor_universe_version: String,
    #[serde(default)]
    pub regression_estimator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curated_snapshot_as_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holdings_snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_snapshot_id: Option<String>,
    #[serde(default)]
    pub input_pin_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_coverage_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_model_coverage_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_coverage_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmodeled_exposure_pct: Option<f64>,
    #[serde(default)]
    pub unknown_value_count: usize,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub price_date_by_ticker: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub fx_date_by_currency: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_instruments: Vec<StaleOrMissingMarkNote>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Produce a reasoned, human-readable diff explaining why two analytical runs diverged.
pub fn diff_run_manifests(a: &RunManifest, b: &RunManifest) -> Vec<String> {
    let mut diffs = Vec::new();
    if a.requested_as_of_date != b.requested_as_of_date {
        diffs.push(format!(
            "Requested as-of date changed: {} vs {}.",
            a.requested_as_of_date
                .as_deref()
                .unwrap_or("default (latest close)"),
            b.requested_as_of_date
                .as_deref()
                .unwrap_or("default (latest close)")
        ));
    }
    if a.effective_pricing_date != b.effective_pricing_date {
        diffs.push(format!(
            "Effective daily pricing close changed: {} vs {}.",
            a.effective_pricing_date.as_deref().unwrap_or("n/a"),
            b.effective_pricing_date.as_deref().unwrap_or("n/a")
        ));
    }
    if a.effective_fx_date != b.effective_fx_date {
        diffs.push(format!(
            "Effective FX close changed: {} vs {}.",
            a.effective_fx_date.as_deref().unwrap_or("n/a"),
            b.effective_fx_date.as_deref().unwrap_or("n/a")
        ));
    }
    if a.effective_factor_date != b.effective_factor_date {
        diffs.push(format!(
            "Effective weekly factor bar changed: {} vs {}.",
            a.effective_factor_date.as_deref().unwrap_or("n/a"),
            b.effective_factor_date.as_deref().unwrap_or("n/a")
        ));
    }
    if a.holdings_basis != b.holdings_basis || a.holdings_snapshot_id != b.holdings_snapshot_id {
        diffs.push(format!(
            "Holdings basis/snapshot changed: {} ({}) vs {} ({}).",
            a.holdings_basis,
            a.holdings_snapshot_id.as_deref().unwrap_or("live"),
            b.holdings_basis,
            b.holdings_snapshot_id.as_deref().unwrap_or("live")
        ));
    }
    if a.valuation_currency != b.valuation_currency {
        diffs.push(format!(
            "Valuation currency changed: {} vs {}.",
            a.valuation_currency, b.valuation_currency
        ));
    }
    if a.curated_snapshot_as_of != b.curated_snapshot_as_of {
        diffs.push(format!(
            "Curated factor snapshot changed: {} vs {}.",
            a.curated_snapshot_as_of.as_deref().unwrap_or("live"),
            b.curated_snapshot_as_of.as_deref().unwrap_or("live")
        ));
    }
    if a.factor_universe_version != b.factor_universe_version
        || a.regression_estimator != b.regression_estimator
    {
        diffs.push(format!(
            "Model/universe version changed: {}/{} vs {}/{}.",
            a.regression_estimator,
            a.factor_universe_version,
            b.regression_estimator,
            b.factor_universe_version
        ));
    }
    if a.input_pin_hash != b.input_pin_hash && diffs.is_empty() {
        diffs.push(format!(
            "Pinned input hash changed ({} vs {}): underlying holdings quantities, prices, or proxy settings differed.",
            a.input_pin_hash, b.input_pin_hash
        ));
    }
    diffs
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct CoverageSummary {
    pub directly_priced_count: usize,
    pub directly_priced_weight: f64,
    pub manually_valued_count: usize,
    pub manually_valued_weight: f64,
    pub cash_par_count: usize,
    pub cash_par_weight: f64,
    pub stale_price_count: usize,
    pub missing_price_count: usize,
    pub direct_modeled_weight: f64,
    pub proxy_modeled_weight: f64,
    pub unmodeled_weight: f64,
    #[serde(default)]
    pub coverage_denominator_reporting: f64,
    #[serde(default)]
    pub coverage_denominator_basis: String,
    #[serde(default)]
    pub unknown_value_count: usize,
    #[serde(default)]
    pub ring_fenced_cash_reporting: f64,
    #[serde(default)]
    pub tradable_value_reporting: f64,
    #[serde(default)]
    pub accounting_net_assets_check_gap: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct LiquidityBreakdown {
    pub immediate_cash: f64,
    pub cash_equivalents: f64,
    pub liquid_investments: f64,
    pub restricted_investments: f64,
    pub retirement_assets: f64,
    pub total_liabilities: f64,
    pub net_immediately_available: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllocationBucket {
    pub key: String,
    pub label: String,
    pub value_reporting: f64,
    pub weight: f64,
    pub daily_pnl_reporting: f64,
    pub position_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioValuationResponse {
    pub scope_label: String,
    pub scope_kind: String,
    pub reporting_currency: String,
    pub as_of_date: String,
    pub valuation_timestamp: DateTime<Utc>,
    pub nav: f64,
    pub gross_assets: f64,
    pub net_financial_assets: f64,
    pub total_liabilities: f64,
    pub gross_exposure: f64,
    pub net_exposure: f64,
    pub cash_balance: f64,
    pub invested_balance: f64,
    pub daily_pnl: Option<f64>,
    pub daily_return_pct: Option<f64>,
    pub daily_local_pnl: Option<f64>,
    pub daily_fx_pnl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_cross_pnl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_pnl_convention: Option<String>,
    pub total_cost_basis: Option<f64>,
    pub unrealized_pnl: Option<f64>,
    pub unrealized_return_pct: Option<f64>,
    pub realized_pnl: f64,
    pub income_total: f64,
    pub total_return_reporting: Option<f64>,
    pub fx_rates_to_reporting: IndexMap<String, f64>,
    pub fx_dates_by_currency: IndexMap<String, String>,
    pub member_portfolio_ids: Vec<String>,
    pub coverage: CoverageSummary,
    pub liquidity: LiquidityBreakdown,
    pub by_asset_class: Vec<AllocationBucket>,
    pub by_currency: Vec<AllocationBucket>,
    pub by_sector: Vec<AllocationBucket>,
    pub by_country: Vec<AllocationBucket>,
    pub by_account: Vec<AllocationBucket>,
    pub by_owner: Vec<AllocationBucket>,
    pub by_tax_wrapper: Vec<AllocationBucket>,
    pub by_tag_overlapping: Vec<AllocationBucket>,
    pub tag_overlap_note: Option<String>,
    pub warnings: Vec<String>,
    pub positions: Vec<ValuedPosition>,
    /// Analytical risk-proxy weight vector (excluding unmodeled assets when unmapped).
    pub risk_weights: IndexMap<String, f64>,
    /// Signed value behind `risk_weights`: modeled assets only, before liabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modeled_value_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_manifest: Option<RunManifest>,
    /// `true` when ambiguous legacy overlaps prevent certifying a single resolved NAV without user review.
    #[serde(default)]
    pub valuation_unresolved: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aggregation_conflicts: Vec<AggregationConflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_reclassification_proposals: Vec<LegacyReclassificationProposal>,
    /// `true` ONLY when all eligible accounts are included without unresolved conflicts or unknown values.
    #[serde(default)]
    pub data_complete: bool,
    #[serde(default)]
    pub excluded_snapshot_balance_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_snapshot_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_rounding_residual: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_rounding_note: Option<String>,
}

impl PortfolioValuationResponse {
    /// Money base for any percentage computed on `risk_weights`. NAV is wrong for that:
    /// it includes unmodeled assets and nets off liabilities.
    pub fn modeled_capital(&self) -> f64 {
        self.modeled_value_reporting.unwrap_or(self.nav)
    }
}

/// Structured conflict raised when legacy accounts/snapshots overlap without explicit lineage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AggregationConflict {
    pub kind: String,
    pub portfolio_ids: Vec<String>,
    pub portfolio_names: Vec<String>,
    pub ticker: Option<String>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_retained_value_hint: Option<f64>,
    pub recommended_action: String,
}

/// Non-destructive preview proposal to fix a legacy asset-class/cash workaround (e.g., `JPYUSD=X` cash).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyReclassificationProposal {
    pub portfolio_id: String,
    pub portfolio_name: String,
    pub position_id: String,
    pub current_ticker: String,
    pub current_asset_class: AssetClass,
    pub proposed_ticker: String,
    pub proposed_asset_class: AssetClass,
    pub proposed_currency: String,
    pub proposed_input_mode: PositionInputMode,
    pub proposed_quantity: f64,
    pub reason: String,
}

/// Detect legacy FX-ticker cash workarounds (e.g. `JPYUSD=X` storing yen deposit balances as shares)
/// while keeping genuine FX instruments distinct from cash deposits.
pub fn detect_legacy_fx_cash_workaround(
    pos: &PositionRecord,
    portfolio_id: &str,
    portfolio_name: &str,
) -> Option<LegacyReclassificationProposal> {
    let tk = pos.ticker.trim().to_ascii_uppercase();
    let pair = tk.strip_suffix("=X")?;
    if pair.len() != 6 || !pair.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let base = &pair[0..3];
    let quote = &pair[3..6];
    // Classic workaround: `JPYUSD=X` (base JPY, quote USD) holding a large yen balance or explicitly
    // named/tagged as cash/deposit, or misclassified as UsEquity.
    let name_low = pos.instrument_name.to_ascii_lowercase();
    let notes_low = pos.notes.to_ascii_lowercase();
    let tags_cash = pos.tags.iter().any(|t| {
        let l = t.to_ascii_lowercase();
        l.contains("cash") || l.contains("deposit") || l.contains("yen") || l.contains("bank")
    });
    let text_cash = name_low.contains("cash")
        || name_low.contains("deposit")
        || name_low.contains("yen")
        || name_low.contains("bank")
        || notes_low.contains("cash")
        || notes_low.contains("deposit");
    let looks_like_jpy_cash = base == "JPY"
        && quote == "USD"
        && (pos.asset_class == AssetClass::UsEquity
            || pos.asset_class == AssetClass::Fx
            || text_cash
            || tags_cash
            || pos.quantity >= 1_000.0);
    let looks_like_other_ccy_cash = quote == "USD"
        && matches!(base, "SGD" | "HKD" | "EUR" | "GBP" | "CAD" | "AUD" | "CHF")
        && (text_cash || tags_cash || pos.asset_class == AssetClass::UsEquity);
    if !looks_like_jpy_cash && !looks_like_other_ccy_cash {
        return None;
    }
    let proposed_ticker = format!("CASH-{base}");
    let proposed_currency = base.to_string();
    Some(LegacyReclassificationProposal {
        portfolio_id: portfolio_id.to_string(),
        portfolio_name: portfolio_name.to_string(),
        position_id: pos.position_id.clone(),
        current_ticker: tk,
        current_asset_class: pos.asset_class,
        proposed_ticker,
        proposed_asset_class: AssetClass::Cash,
        proposed_currency: proposed_currency.clone(),
        proposed_input_mode: PositionInputMode::MonetaryBalance,
        proposed_quantity: pos.quantity,
        reason: format!(
            "Legacy FX ticker '{}' appears to represent a native {proposed_currency} cash/deposit balance ({:.2} {proposed_currency}) rather than a US equity or FX derivative. Preview converts it to native CASH-{proposed_currency} at par with immediate liquidity.",
            pos.ticker, pos.quantity
        ),
    })
}

/// Non-destructive household migration preview & dry-run report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HouseholdMigrationChange {
    pub kind: String,
    pub portfolio_id: String,
    pub portfolio_name: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_value_hint: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HouseholdMigrationReport {
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_id: Option<String>,
    pub source_portfolio_ids: Vec<String>,
    pub snapshot_portfolio_ids: Vec<String>,
    pub duplicate_positions_detected: usize,
    pub unique_snapshot_positions_preserved: usize,
    pub legacy_fx_cash_proposals: Vec<LegacyReclassificationProposal>,
    pub conflicts: Vec<AggregationConflict>,
    pub changes: Vec<HouseholdMigrationChange>,
    pub already_clean: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_naive_nav_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_nav_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_snapshot_nav_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_reconciled_nav_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporting_currency: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncertain_rows: Vec<HouseholdMigrationChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_of_rounded_components_reporting: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_rounding_residual: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_rounding_note: Option<String>,
}

/// Persisted reversible backup saved before applying a household aggregation/FX-cash migration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HouseholdMigrationBackup {
    pub backup_id: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub original_portfolios: Vec<SavedPortfolioRecord>,
    #[serde(default)]
    pub created_portfolio_ids: Vec<String>,
}

// ============================================================================
// Phase 8 — Transactions & Performance Engine
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionKind {
    Buy,
    Sell,
    Deposit,
    Withdrawal,
    Transfer,
    Dividend,
    Interest,
    Fee,
    Tax,
    Split,
    CorporateAction,
    FxConversion,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransactionRecord {
    pub id: String,
    pub portfolio_id: String,
    #[serde(default)]
    pub position_id: Option<String>,
    #[serde(default)]
    pub instrument_id: Option<String>,
    #[serde(default)]
    pub ticker: String,
    pub kind: TransactionKind,
    pub trade_date: NaiveDate,
    #[serde(default)]
    pub quantity: f64,
    #[serde(default)]
    pub price: Option<f64>,
    #[serde(default)]
    pub gross_amount: f64,
    #[serde(default)]
    pub fee: f64,
    #[serde(default)]
    pub tax: f64,
    #[serde(default = "default_usd")]
    pub currency: String,
    #[serde(default)]
    pub fx_rate_to_usd: Option<f64>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NavHistoryPoint {
    pub date: String,
    pub nav: f64,
    pub cumulative_contributions: f64,
    pub cumulative_withdrawals: f64,
    pub cumulative_gains: f64,
    pub cumulative_income: f64,
    pub drawdown: f64,
    pub benchmark_indexed: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonthlyReturnCell {
    pub year: i32,
    pub month: u32,
    pub return_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerformanceAttributionRow {
    pub dimension: String,
    pub key: String,
    pub contribution_reporting: f64,
    pub contribution_pct: f64,
    pub income_reporting: f64,
    pub realized_pnl_reporting: f64,
    pub unrealized_pnl_reporting: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerformanceAnalyticsResponse {
    pub scope_label: String,
    pub reporting_currency: String,
    pub as_of_date: String,
    /// `"actual_transactions" | "snapshot_reconstructed" | "insufficient_history"`
    pub data_basis: String,
    pub data_basis_note: String,
    /// `"recorded_point_in_time" | "backfilled_from_current" | "hypothetical_backcast" | "insufficient_history"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_provenance: Option<String>,
    /// Explicit actionable prerequisites explaining why TWR/XIRR/drawdown are available or missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prerequisites: Vec<String>,
    pub twr_total: Option<f64>,
    pub twr_annualized: Option<f64>,
    pub mwr_xirr: Option<f64>,
    pub mtd_return: Option<f64>,
    pub ytd_return: Option<f64>,
    pub sharpe_ratio: Option<f64>,
    pub sortino_ratio: Option<f64>,
    pub annualized_vol: Option<f64>,
    pub max_drawdown: Option<f64>,
    pub recovery_days: Option<i64>,
    pub benchmark_return: Option<f64>,
    pub active_return: Option<f64>,
    pub tracking_error: Option<f64>,
    pub information_ratio: Option<f64>,
    pub realized_pnl: f64,
    pub unrealized_pnl: Option<f64>,
    pub dividend_income: f64,
    pub interest_income: f64,
    pub total_fees: f64,
    pub total_taxes: f64,
    pub net_external_cashflows: f64,
    pub fx_attribution_reporting: Option<f64>,
    pub nav_history: Vec<NavHistoryPoint>,
    pub monthly_returns: Vec<MonthlyReturnCell>,
    pub attribution: Vec<PerformanceAttributionRow>,
}

// ============================================================================
// Phase 9 & 10 — Risk Analytics & Reverse Stress Testing
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskVsCapitalPoint {
    pub ticker: String,
    pub label: String,
    pub weight: f64,
    pub risk_contribution_share: f64,
    pub marginal_risk: f64,
    pub component_risk: f64,
    pub risk_to_capital_ratio: f64,
    pub mtm_reporting: Option<f64>,
    pub sector: Option<String>,
    pub owner: Option<String>,
    pub account: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_status: Option<PricingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_coverage_status: Option<RiskCoverageStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_proxy_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorrelationMatrixPayload {
    pub tickers: Vec<String>,
    pub matrix: Vec<Vec<f64>>,
    pub cluster_order: Vec<String>,
    pub avg_pairwise_correlation: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConcentrationSummary {
    pub top_1_weight: f64,
    pub top_5_weight: f64,
    pub top_10_weight: f64,
    pub effective_n_weights: f64,
    pub effective_n_risk: f64,
    pub hhi_weights: f64,
    pub largest_sector: Option<(String, f64)>,
    pub largest_currency: Option<(String, f64)>,
    pub largest_theme: Option<(String, f64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VarExpectedShortfall {
    pub horizon_weeks: f64,
    pub var_95_pct: f64,
    pub es_95_pct: f64,
    pub var_99_pct: f64,
    pub es_99_pct: f64,
    pub var_95_reporting: Option<f64>,
    pub es_95_reporting: Option<f64>,
    pub var_99_reporting: Option<f64>,
    pub es_99_reporting: Option<f64>,
    pub sample_weeks: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlappingExposureEntry {
    pub ticker: String,
    pub accounts: Vec<String>,
    pub portfolios: Vec<String>,
    pub total_weight: f64,
    pub total_mtm_reporting: Option<f64>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskAnalyticsResponse {
    pub scope_label: String,
    pub reporting_currency: String,
    pub as_of_date: String,
    pub nav_reporting: Option<f64>,
    pub annualized_vol: f64,
    pub factor_vol: f64,
    pub specific_vol: f64,
    pub systematic_variance_share: f64,
    pub idiosyncratic_variance_share: f64,
    pub diversification_ratio: f64,
    pub factor_exposures: IndexMap<String, f64>,
    pub factor_risk_by_group: IndexMap<String, f64>,
    pub risk_vs_capital: Vec<RiskVsCapitalPoint>,
    pub correlation: CorrelationMatrixPayload,
    pub concentration: ConcentrationSummary,
    pub var_es: VarExpectedShortfall,
    pub overlapping_exposures: Vec<OverlappingExposureEntry>,
    pub liquidity: Option<LiquidityBreakdown>,
    pub coverage: CoverageSummary,
    pub model_notes: Vec<String>,
    #[serde(default)]
    pub valuation_unresolved: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aggregation_conflicts: Vec<AggregationConflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_manifest: Option<RunManifest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReverseStressRequest {
    pub selector: UnifiedPortfolioSelector,
    /// Target portfolio loss magnitude as negative decimal (e.g. `-0.15` for -15%) OR monetary amount.
    #[serde(default)]
    pub target_loss_pct: Option<f64>,
    #[serde(default)]
    pub target_loss_reporting: Option<f64>,
    #[serde(default = "default_reverse_horizon")]
    pub horizon_weeks: f64,
    #[serde(default)]
    pub allowed_factors: Vec<String>,
}

fn default_reverse_horizon() -> f64 {
    4.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReverseStressResponse {
    pub scope_label: String,
    pub reporting_currency: String,
    pub nav_reporting: Option<f64>,
    pub target_loss_pct: f64,
    pub target_loss_reporting: Option<f64>,
    pub achieved_loss_pct: f64,
    pub achieved_loss_reporting: Option<f64>,
    pub horizon_weeks: f64,
    pub mahalanobis_distance: f64,
    pub plausibility_label: String,
    pub factor_shocks: IndexMap<String, f64>,
    pub factor_pnl_contributions: IndexMap<String, f64>,
    pub top_drivers: Vec<(String, f64)>,
    pub remaining_liquid_assets: Option<f64>,
    pub explanation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_manifest: Option<RunManifest>,
}

// ============================================================================
// Phase 11 — Executable Share Optimization, Saved Optimizations & Drift
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShareRoundingMode {
    #[default]
    Integer,
    ExchangeLot,
    Fractional,
}

/// Optional `[min, max]` weight bound pair.
pub type BoundRange = (Option<f64>, Option<f64>);
/// Named map of optional `[min, max]` weight bounds.
pub type BoundRangeMap = IndexMap<String, BoundRange>;

/// Deserialize a map of bounds accepting EITHER `[min, max]` 2-tuples OR `{"min": ..., "max": ...}`
/// objects so both frontend payloads and LLM/MCP tool calls work cleanly without silent drops.
fn deserialize_flexible_bound_map<'de, D>(deserializer: D) -> Result<BoundRangeMap, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum FlexBound {
        Tuple((Option<f64>, Option<f64>)),
        Obj {
            #[serde(default)]
            min: Option<f64>,
            #[serde(default)]
            max: Option<f64>,
        },
    }
    let raw: IndexMap<String, FlexBound> = IndexMap::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .map(|(k, v)| match v {
            FlexBound::Tuple(t) => (k, t),
            FlexBound::Obj { min, max } => (k, (min, max)),
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HouseholdOptimizerConstraints {
    #[serde(default, deserialize_with = "deserialize_flexible_bound_map")]
    pub tag_bounds: IndexMap<String, (Option<f64>, Option<f64>)>,
    #[serde(default, deserialize_with = "deserialize_flexible_bound_map")]
    pub sector_bounds: IndexMap<String, (Option<f64>, Option<f64>)>,
    #[serde(default, deserialize_with = "deserialize_flexible_bound_map")]
    pub asset_class_bounds: IndexMap<String, (Option<f64>, Option<f64>)>,
    #[serde(default, deserialize_with = "deserialize_flexible_bound_map")]
    pub currency_bounds: IndexMap<String, (Option<f64>, Option<f64>)>,
    /// Lock positions belonging to these tax wrappers (e.g. `["NISA", "Retirement"]`).
    #[serde(default)]
    pub preserve_wrappers: Vec<String>,
    /// When non-empty, only positions matching at least one tag are free to trade; others stay locked.
    #[serde(default)]
    pub optimize_only_tags: Vec<String>,
    /// Prevent capital transfers across different owners (`owner_label`).
    #[serde(default)]
    pub owner_isolation: bool,
    /// Cap net purchases to available cash without selling restricted positions.
    #[serde(default)]
    pub available_cash_only: bool,
    #[serde(default)]
    pub share_rounding_mode: ShareRoundingMode,
    #[serde(default)]
    pub min_trade_amount_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableTradePlanRow {
    pub ticker: String,
    pub instrument_name: String,
    pub currency: String,
    pub mark_price_local: Option<f64>,
    pub fx_rate_to_reporting: Option<f64>,
    pub lot_size: f64,
    pub current_shares: Option<f64>,
    pub target_shares_exact: Option<f64>,
    pub target_shares_rounded: Option<f64>,
    pub delta_shares: Option<f64>,
    pub current_mtm_reporting: Option<f64>,
    pub target_mtm_reporting: Option<f64>,
    pub trade_amount_reporting: Option<f64>,
    pub estimated_cost_reporting: Option<f64>,
    pub current_weight: f64,
    pub target_weight_exact: f64,
    pub rounded_weight: f64,
    pub action: String,
    pub account_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax_wrapper: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_ticker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_proxy_mapped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_proxy_ticker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_shares_in_account: Option<f64>,
    pub binding_constraints: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountFundingCheck {
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub currency: String,
    pub starting_cash_reporting: f64,
    pub sell_proceeds_reporting: f64,
    pub buy_cost_reporting: f64,
    pub estimated_fees_reporting: f64,
    pub ending_cash_reporting: f64,
    pub funding_ok: bool,
    pub shortfall_reporting: f64,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyTradeMapping {
    pub actual_ticker: String,
    pub instrument_name: String,
    pub proxy_ticker: String,
    pub proxy_weight: f64,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableTradePlan {
    pub reporting_currency: String,
    pub rounding_mode: ShareRoundingMode,
    pub current_nav_reporting: f64,
    pub target_nav_after_costs_reporting: f64,
    pub total_buy_reporting: f64,
    pub total_sell_reporting: f64,
    pub estimated_trading_cost_reporting: f64,
    pub residual_cash_reporting: f64,
    pub post_rounding_vol: Option<f64>,
    pub post_rounding_worst_stress: Option<f64>,
    pub trade_count: usize,
    pub rows: Vec<ExecutableTradePlanRow>,
    pub household_notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounded_feasible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounded_turnover_one_way: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounding_diagnostics: Vec<crate::schemas::OptimizerConstraintDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_funding_checks: Vec<AccountFundingCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxy_mappings: Vec<ProxyTradeMapping>,
    /// True when derived from hypothetical percentage weights rather than actual share/unit holdings.
    #[serde(default)]
    pub is_hypothetical_weights: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedOptimizationRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub selector_label: String,
    #[serde(default)]
    pub portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    pub reporting_currency: String,
    pub target_weights: IndexMap<String, f64>,
    pub response: PortfolioOptimizeResponse,
    #[serde(default)]
    pub executable_plan: Option<ExecutableTradePlan>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllocationDriftRow {
    pub ticker: String,
    pub target_weight: f64,
    pub current_weight: f64,
    pub drift_weight: f64,
    pub drift_reporting: Option<f64>,
    pub rebalance_shares: Option<f64>,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllocationDriftResponse {
    pub optimization_id: String,
    pub optimization_name: String,
    pub reporting_currency: String,
    pub current_nav_reporting: Option<f64>,
    pub max_abs_drift: f64,
    pub one_way_rebalance_turnover: f64,
    pub rows: Vec<AllocationDriftRow>,
}

// ============================================================================
// Phase 12 — What-If Portfolio Workspace
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WhatIfAction {
    BuyShares {
        ticker: String,
        shares: f64,
        #[serde(default)]
        price_local: Option<f64>,
        #[serde(default)]
        currency: Option<String>,
    },
    SellShares {
        ticker: String,
        shares: f64,
        #[serde(default)]
        price_local: Option<f64>,
    },
    SetWeight {
        ticker: String,
        weight: f64,
    },
    Cashflow {
        amount_reporting: f64,
        #[serde(default)]
        currency: Option<String>,
    },
    FxOverride {
        currency: String,
        rate_to_reporting: f64,
    },
    PriceShock {
        ticker: String,
        pct_change: f64,
    },
    RebalanceToTarget {
        target_weights: IndexMap<String, f64>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatIfScenarioRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub base_selector: UnifiedPortfolioSelector,
    pub actions: Vec<WhatIfAction>,
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_now")]
    pub updated_at: DateTime<Utc>,
}

// ============================================================================
// Phase 13 — Data Synchronization & Reconciliation
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SyncProviderKind {
    #[default]
    Csv,
    Tsv,
    Rakuten,
    FsmOne,
    MoneyForward,
    CryptoBalance,
    ManualProposal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportedPositionCandidate {
    #[serde(default)]
    pub ticker: String,
    #[serde(default)]
    pub instrument_name: String,
    #[serde(default)]
    pub isin: Option<String>,
    #[serde(default)]
    pub asset_class: Option<AssetClass>,
    #[serde(default)]
    pub input_mode: Option<PositionInputMode>,
    pub quantity: f64,
    #[serde(default = "default_unit_multiplier")]
    pub unit_multiplier: f64,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub avg_acquisition_price: Option<f64>,
    #[serde(default)]
    pub market_price: Option<f64>,
    #[serde(default)]
    pub market_value: Option<f64>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub brokerage: Option<String>,
    #[serde(default)]
    pub owner_label: Option<String>,
    #[serde(default)]
    pub tax_wrapper: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconciliationDiffEntry {
    pub change_kind: String, // "added" | "removed" | "quantity_changed" | "valuation_changed" | "cost_changed" | "duplicate_skipped" | "ambiguous_skipped"
    pub match_key: String,
    pub existing_position_id: Option<String>,
    pub ticker: String,
    pub instrument_name: String,
    pub old_quantity: Option<f64>,
    pub new_quantity: Option<f64>,
    pub quantity_delta: Option<f64>,
    pub old_manual_value: Option<f64>,
    pub new_manual_value: Option<f64>,
    pub currency: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconciliationReport {
    pub portfolio_id: String,
    pub portfolio_name: String,
    pub provider: SyncProviderKind,
    pub dry_run: bool,
    pub added_count: usize,
    pub removed_count: usize,
    pub changed_count: usize,
    pub unchanged_count: usize,
    pub duplicate_skipped_count: usize,
    #[serde(default)]
    pub ambiguous_skipped_count: usize,
    pub warnings: Vec<String>,
    pub diffs: Vec<ReconciliationDiffEntry>,
    pub proposed_positions: Vec<PositionRecord>,
}

// ============================================================================
// Phase 14 — Common Unified Portfolio Selector
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UnifiedPortfolioSelector {
    #[serde(default)]
    pub portfolio_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub portfolio_ids: Vec<String>,
    #[serde(default)]
    pub dynamic_group_id: Option<String>,
    #[serde(default)]
    pub tag_filter: Option<TagFilterExpr>,
    #[serde(default)]
    pub position_ids: Vec<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    #[serde(default)]
    pub portfolio_key: Option<String>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default = "default_true")]
    pub include_proxies: bool,
    #[serde(default)]
    pub privacy_mode: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pos(
        id: &str,
        ticker: &str,
        tags: &[&str],
        owner: &str,
        wrapper: &str,
    ) -> PositionRecord {
        PositionRecord {
            position_id: id.to_string(),
            instrument_id: None,
            instrument_name: ticker.to_string(),
            ticker: ticker.to_string(),
            isin: None,
            exchange: None,
            asset_class: AssetClass::UsEquity,
            input_mode: PositionInputMode::Shares,
            quantity: 10.0,
            unit_multiplier: 1.0,
            quotation_convention: None,
            currency: "USD".to_string(),
            avg_acquisition_price: Some(100.0),
            original_investment_amount: None,
            acquisition_date: None,
            manual_price: None,
            manual_market_value: None,
            manual_valuation_date: None,
            account: Some("SYN-ACCT-1".to_string()),
            brokerage: Some("Rakuten".to_string()),
            owner_label: Some(owner.to_string()),
            tax_wrapper: Some(wrapper.to_string()),
            liquidity_tier: None,
            tags: tags.iter().map(|s| (*s).to_string()).collect(),
            notes: String::new(),
            data_source: None,
            valuation_method: ValuationMethod::DirectMarket,
            risk_proxy: None,
            tax_lots: Vec::new(),
            is_liability: false,
            source_portfolio_id: None,
            source_portfolio_ids: Vec::new(),
            source_position_ids: Vec::new(),
            lineage_key: None,
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn nested_group_cycle_detection_and_dedup_resolution() {
        let now = Utc::now();
        let g_personal = PortfolioGroupRecord {
            id: "grp_personal".into(),
            name: "Personal".into(),
            description: String::new(),
            kind: PortfolioGroupKind::Static,
            member_portfolio_ids: vec!["pf_jp1".into(), "pf_sg1".into()],
            member_group_ids: vec![],
            excluded_portfolio_ids: vec![],
            dynamic_rule: None,
            benchmark: None,
            reporting_currency: "JPY".into(),
            objectives: String::new(),
            risk_limits: IndexMap::new(),
            tags: vec![],
            optimization_constraints: None,
            is_default: false,
            sort_order: 0,
            archived: false,
            created_at: now,
            updated_at: now,
        };
        let g_household = PortfolioGroupRecord {
            id: "grp_household".into(),
            name: "Household".into(),
            description: String::new(),
            kind: PortfolioGroupKind::Static,
            member_portfolio_ids: vec!["pf_jp1".into(), "pf_crypto".into()],
            member_group_ids: vec!["grp_personal".into()],
            excluded_portfolio_ids: vec![],
            dynamic_rule: None,
            benchmark: None,
            reporting_currency: "JPY".into(),
            objectives: String::new(),
            risk_limits: IndexMap::new(),
            tags: vec![],
            optimization_constraints: None,
            is_default: true,
            sort_order: 0,
            archived: false,
            created_at: now,
            updated_at: now,
        };
        let groups = vec![g_personal.clone(), g_household.clone()];
        // Adding grp_household as child of grp_personal must fail cycle detection!
        assert!(
            validate_no_group_cycle("grp_personal", &["grp_household".into()], &groups).is_err()
        );
        assert!(validate_no_group_cycle("grp_new", &["grp_household".into()], &groups).is_ok());

        // pf_jp1 appears both directly and via grp_personal — resolved list deduplicates it!
        let resolved = resolve_static_group_portfolio_ids(&g_household, &groups);
        assert_eq!(resolved, vec!["pf_jp1", "pf_crypto", "pf_sg1"]);
    }

    #[test]
    fn boolean_tag_filter_ast_evaluates_nested_and_or_not() {
        let nvda = sample_pos("p1", "NVDA", &["theme:AI", "Core"], "Personal", "NISA");
        let btc = sample_pos("p2", "BTC-USD", &["Speculative"], "Personal", "Taxable");
        let spouse_aapl = sample_pos("p3", "AAPL", &["Core"], "Spouse", "NISA");

        // Core AND NOT Speculative AND Owner = Personal
        let expr = TagFilterExpr::And {
            clauses: vec![
                TagFilterExpr::HasTag {
                    category: None,
                    tag: "Core".into(),
                },
                TagFilterExpr::Not {
                    clause: Box::new(TagFilterExpr::HasTag {
                        category: None,
                        tag: "Speculative".into(),
                    }),
                },
                TagFilterExpr::OwnerIn {
                    values: vec!["Personal".into()],
                },
            ],
        };

        assert!(eval_tag_filter(
            &expr,
            &nvda,
            "pf_1",
            &[],
            &[],
            Some(1000.0),
            Some(0.2)
        ));
        assert!(!eval_tag_filter(
            &expr,
            &btc,
            "pf_1",
            &[],
            &[],
            Some(500.0),
            Some(0.1)
        ));
        assert!(!eval_tag_filter(
            &expr,
            &spouse_aapl,
            "pf_2",
            &[],
            &[],
            Some(1000.0),
            Some(0.2)
        ));

        // Category-agnostic match for "theme:AI" via "ai"
        let ai_expr = TagFilterExpr::HasTag {
            category: None,
            tag: "ai".into(),
        };
        assert!(eval_tag_filter(
            &ai_expr,
            &nvda,
            "pf_1",
            &[],
            &[],
            None,
            None
        ));
    }
}
