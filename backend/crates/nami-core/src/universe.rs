use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::errors::{NamiError, Result};

/// Unit convention for a factor's return / period-change series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactorReturnUnit {
    /// Percentage price/total return: `(P_t / P_{t-1}) - 1`.
    #[default]
    SimpleReturn,
    /// Additive decimal yield change: `(Y_t - Y_{t-1}) / 100.0` (`+0.0100` = `+100 bps`).
    YieldChange,
    /// Natural-log ratio: `ln(P_t / P_{t-1})` for positive macro indices, futures, and FX pairs.
    LogReturn,
}

impl FactorReturnUnit {
    pub const fn as_str(self) -> &'static str {
        match self {
            FactorReturnUnit::SimpleReturn => "simple_return",
            FactorReturnUnit::YieldChange => "yield_change",
            FactorReturnUnit::LogReturn => "log_return",
        }
    }

    /// Compute the period change between `first` and `last` in this factor's native unit.
    pub fn period_change(self, first: f64, last: f64) -> f64 {
        if !first.is_finite() || !last.is_finite() {
            return f64::NAN;
        }
        match self {
            FactorReturnUnit::SimpleReturn => {
                if first == 0.0 {
                    f64::NAN
                } else {
                    last / first - 1.0
                }
            }
            FactorReturnUnit::YieldChange => (last - first) / 100.0,
            FactorReturnUnit::LogReturn => {
                if first > 0.0 && last > 0.0 {
                    (last / first).ln()
                } else {
                    f64::NAN
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorDef {
    pub name: &'static str,
    pub ticker: &'static str,
    pub group: &'static str,
    pub unit: FactorReturnUnit,
    pub short_label: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorMetadata {
    pub key: String,
    pub ticker: String,
    pub group: String,
    #[serde(default)]
    pub unit: FactorReturnUnit,
    pub short_label: String,
    pub display_name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorPromptDescription {
    pub name: String,
    pub ticker: String,
    pub group: String,
    #[serde(default)]
    pub unit: FactorReturnUnit,
    pub short_label: String,
    pub display_name: String,
    pub description: String,
}

/// Exact 28-factor universe in canonical insertion order.
pub const FACTORS: &[FactorDef] = &[
    // Market
    FactorDef {
        name: "SPY",
        ticker: "SPY",
        group: "market",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US large-cap",
        display_name: "US large-cap equities",
        description: "S&P 500 ETF; decimal price return (-0.05 = -5%).",
    },
    FactorDef {
        name: "ACWI",
        ticker: "ACWI",
        group: "market",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Global equities",
        display_name: "Global equities",
        description: "MSCI All Country World ETF (~64% US, ~25% DM ex-US, ~11% EM); decimal price return. Must remain broadly consistent with SPY, EFA, and plausible EM direction.",
    },
    FactorDef {
        name: "EFA",
        ticker: "EFA",
        group: "market",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "DM ex-US equities",
        display_name: "Developed ex-US equities",
        description: "MSCI EAFE ETF (developed Europe, Japan, Australasia — no US); decimal price return. The lever for non-US developed stress diverging from US equities.",
    },
    FactorDef {
        name: "EWJ",
        ticker: "EWJ",
        group: "market",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Japan equities",
        display_name: "Japan equities (USD)",
        description: "Broad Japan equity ETF (USD-denominated); decimal price return. Primary equity lever for Japan-specific shocks, BoJ policy surprises, and Tokyo equity divergence from US/Europe.",
    },
    // Sectors
    FactorDef {
        name: "XLK",
        ticker: "XLK",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US technology",
        display_name: "US technology",
        description: "US Technology sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLF",
        ticker: "XLF",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US financials",
        display_name: "US financials",
        description: "US Financials sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLE",
        ticker: "XLE",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US energy",
        display_name: "US energy",
        description: "US Energy sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLV",
        ticker: "XLV",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US health care",
        display_name: "US health care",
        description: "US Health Care sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLI",
        ticker: "XLI",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US industrials",
        display_name: "US industrials",
        description: "US Industrials sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLY",
        ticker: "XLY",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US discretionary",
        display_name: "US consumer discretionary",
        description: "US Consumer Discretionary sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLP",
        ticker: "XLP",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US staples",
        display_name: "US consumer staples",
        description: "US Consumer Staples sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLU",
        ticker: "XLU",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US utilities",
        display_name: "US utilities",
        description: "US Utilities sector ETF (long-only; rate-sensitive defensive with AI data-center power-demand exposure); decimal price return.",
    },
    FactorDef {
        name: "XLB",
        ticker: "XLB",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US materials",
        display_name: "US materials",
        description: "US Materials sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLRE",
        ticker: "XLRE",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US real estate",
        display_name: "US real estate",
        description: "US Real Estate sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLC",
        ticker: "XLC",
        group: "sector",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "US comm services",
        display_name: "US communication services",
        description: "US Communication Services sector ETF; decimal price return.",
    },
    // Styles
    FactorDef {
        name: "MTUM",
        ticker: "MTUM",
        group: "style",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Momentum",
        display_name: "Momentum stocks",
        description: "MSCI USA Momentum long-only equity ETF (not long-short; market beta ~1.0-1.15); decimal price return.",
    },
    FactorDef {
        name: "QUAL",
        ticker: "QUAL",
        group: "style",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Quality",
        display_name: "Quality stocks",
        description: "MSCI USA Quality long-only equity ETF (not long-short; market beta ~0.95-1.05, overweight high-ROE mega-cap tech and communication services); decimal price return.",
    },
    FactorDef {
        name: "VLUE",
        ticker: "VLUE",
        group: "style",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Value",
        display_name: "Value stocks",
        description: "MSCI USA Value long-only equity ETF (not long-short; market beta ~0.95-1.05); decimal price return.",
    },
    FactorDef {
        name: "SIZE",
        ticker: "SIZE",
        group: "style",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Small-cap tilt",
        display_name: "Small-cap tilt",
        description: "MSCI USA Size (small-cap) long-only equity ETF (not long-short; market beta ~1.05-1.15); decimal price return.",
    },
    FactorDef {
        name: "USMV",
        ticker: "USMV",
        group: "style",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Low volatility",
        display_name: "Low-volatility stocks",
        description: "MSCI USA Minimum Volatility long-only equity ETF (not long-short; market beta ~0.70-0.75 with ±5% sector caps vs MSCI USA, including material tech/financials weight); decimal price return.",
    },
    // Macro
    FactorDef {
        name: "TNX",
        ticker: "^TNX",
        group: "macro",
        unit: FactorReturnUnit::YieldChange,
        short_label: "US 10Y yield",
        display_name: "US 10Y yield",
        description: "US 10-Year Treasury yield; additive decimal yield change (+0.0100 = +100 bps, e.g., 4.00% -> 5.00%; -0.0050 = -50 bps). Use decimal yield points, NOT percentage change in the yield level.",
    },
    FactorDef {
        name: "DXY",
        ticker: "DX-Y.NYB",
        group: "macro",
        unit: FactorReturnUnit::LogReturn,
        short_label: "US dollar",
        display_name: "US dollar",
        description: "ICE US Dollar Index; natural-log index change ln(P_end / P_start) (positive = stronger USD against major currencies).",
    },
    FactorDef {
        name: "VIX",
        ticker: "^VIX",
        group: "macro",
        unit: FactorReturnUnit::LogReturn,
        short_label: "Equity volatility",
        display_name: "Equity volatility",
        description: "US large-cap equity volatility index (30-day implied volatility); natural-log change ln(VIX_end / VIX_start) (e.g., 15 -> 30 == +0.693, 30 -> 15 == -0.693; symmetric and level-invariant).",
    },
    FactorDef {
        name: "OIL",
        ticker: "CL=F",
        group: "macro",
        unit: FactorReturnUnit::LogReturn,
        short_label: "Oil price",
        display_name: "Oil price",
        description: "WTI Crude Oil front-month futures; natural-log price change ln(P_end / P_start).",
    },
    FactorDef {
        name: "HYG",
        ticker: "HYG",
        group: "macro",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "High-yield credit",
        display_name: "High-yield credit",
        description: "iBoxx USD High Yield Corporate Bond ETF; decimal price return. Falls when credit spreads widen — the credit-stress lever for default/banking scenarios.",
    },
    FactorDef {
        name: "GLD",
        ticker: "GLD",
        group: "macro",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Gold",
        display_name: "Gold",
        description: "SPDR Gold Shares; decimal price return. Flight-to-quality and inflation-fear hedge; often rallies when risk assets fall.",
    },
    FactorDef {
        name: "SHY",
        ticker: "SHY",
        group: "macro",
        unit: FactorReturnUnit::SimpleReturn,
        short_label: "Short Treasuries",
        display_name: "Short-duration Treasuries",
        description: "1-3 Year Treasury Bond ETF (~1.8y duration; decimal price return, small magnitudes: +0.004 ≈ -22bps 2Y yield drop). Rallies on flight-to-quality and rate-cut repricing; falls on hawkish front-end repricing.",
    },
    FactorDef {
        name: "USDJPY",
        ticker: "USDJPY=X",
        group: "macro",
        unit: FactorReturnUnit::LogReturn,
        short_label: "USD/JPY",
        display_name: "USD/JPY exchange rate",
        description: "USD/JPY spot exchange rate (yen per US dollar); natural-log change ln(FX_end / FX_start). Positive = weaker JPY / stronger USD; negative = stronger JPY (e.g., yen carry unwind, BoJ hike).",
    },
];

pub fn factor_by_name(name: &str) -> Option<&'static FactorDef> {
    FACTORS.iter().find(|f| f.name == name)
}

/// Resolve the return unit for either a canonical factor name (`"TNX"`, `"VIX"`, `"USDJPY"`)
/// or its market ticker (`"^TNX"`, `"^VIX"`, `"USDJPY=X"`). Unknown symbols default to `SimpleReturn`.
pub fn factor_unit_for_column(col: &str) -> FactorReturnUnit {
    FACTORS
        .iter()
        .find(|f| f.name == col || f.ticker == col)
        .map(|f| f.unit)
        .unwrap_or(FactorReturnUnit::SimpleReturn)
}

/// Whether `name` is an equity factor orthogonalized against `SPY` in the relative factor basis
/// (`group` in `{"market", "sector", "style"}` and `name != "SPY"`).
pub fn is_relativized_equity_factor(name: &str) -> bool {
    factor_by_name(name)
        .map(|f| matches!(f.group, "market" | "sector" | "style") && f.name != "SPY")
        .unwrap_or(false)
}

/// All equity factors relativized against `SPY` in canonical order.
pub fn relativized_equity_factors() -> Vec<String> {
    FACTORS
        .iter()
        .filter(|f| matches!(f.group, "market" | "sector" | "style") && f.name != "SPY")
        .map(|f| f.name.to_string())
        .collect()
}

pub fn factor_names() -> Vec<String> {
    FACTORS.iter().map(|f| f.name.to_string()).collect()
}

pub fn factor_tickers() -> Vec<String> {
    FACTORS.iter().map(|f| f.ticker.to_string()).collect()
}

pub fn factor_name_by_ticker() -> HashMap<String, String> {
    FACTORS
        .iter()
        .map(|f| (f.ticker.to_string(), f.name.to_string()))
        .collect()
}

pub fn factor_group_map() -> HashMap<String, String> {
    FACTORS
        .iter()
        .map(|f| (f.name.to_string(), f.group.to_string()))
        .collect()
}

pub fn factors_by_group(group: &str) -> Result<Vec<&'static FactorDef>> {
    if !matches!(group, "market" | "sector" | "style" | "macro") {
        return Err(NamiError::Validation(format!(
            "Unknown factor group '{group}'. Valid: ['macro', 'market', 'sector', 'style']"
        )));
    }
    Ok(FACTORS.iter().filter(|f| f.group == group).collect())
}

pub fn factor_metadata() -> Vec<FactorMetadata> {
    FACTORS
        .iter()
        .map(|f| FactorMetadata {
            key: f.name.to_string(),
            ticker: f.ticker.to_string(),
            group: f.group.to_string(),
            unit: f.unit,
            short_label: f.short_label.to_string(),
            display_name: f.display_name.to_string(),
            description: f.description.to_string(),
        })
        .collect()
}

pub fn factor_prompt_descriptions(allowed: Option<&[String]>) -> Vec<FactorPromptDescription> {
    FACTORS
        .iter()
        .filter(|f| match allowed {
            None => true,
            Some(list) => list.iter().any(|k| k == f.name),
        })
        .map(|f| FactorPromptDescription {
            name: f.name.to_string(),
            ticker: f.ticker.to_string(),
            group: f.group.to_string(),
            unit: f.unit,
            short_label: f.short_label.to_string(),
            display_name: f.display_name.to_string(),
            description: f.description.to_string(),
        })
        .collect()
}

/// Short 12-char SHA256 hash of `[(name, ticker, group, unit)]` sorted by name, so adding/removing
/// factors or changing return-unit semantics automatically invalidates downstream caches.
pub fn factor_universe_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let mut sorted: Vec<&FactorDef> = FACTORS.iter().collect();
        sorted.sort_by_key(|f| f.name);
        let items: Vec<String> = sorted
            .into_iter()
            .map(|f| {
                format!(
                    "[{}, {}, {}, {}]",
                    serde_json::to_string(f.name).unwrap(),
                    serde_json::to_string(f.ticker).unwrap(),
                    serde_json::to_string(f.group).unwrap(),
                    serde_json::to_string(f.unit.as_str()).unwrap()
                )
            })
            .collect();
        let payload = format!("[{}]", items.join(", "));
        let digest = Sha256::digest(payload.as_bytes());
        hex::encode(digest)[..12].to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factor_universe_has_28_factors_and_stable_version() {
        assert_eq!(FACTORS.len(), 28);
        assert_eq!(factor_unit_for_column("TNX"), FactorReturnUnit::YieldChange);
        assert_eq!(
            factor_unit_for_column("^TNX"),
            FactorReturnUnit::YieldChange
        );
        assert_eq!(factor_unit_for_column("VIX"), FactorReturnUnit::LogReturn);
        assert_eq!(
            factor_unit_for_column("USDJPY"),
            FactorReturnUnit::LogReturn
        );
        assert_eq!(
            factor_unit_for_column("EWJ"),
            FactorReturnUnit::SimpleReturn
        );
        assert!(is_relativized_equity_factor("XLK"));
        assert!(is_relativized_equity_factor("EWJ"));
        assert!(!is_relativized_equity_factor("SPY"));
        assert!(!is_relativized_equity_factor("TNX"));
        assert!(!is_relativized_equity_factor("USDJPY"));
        // 19 equity factors relativized against SPY (3 market + 11 sector + 5 style).
        assert_eq!(relativized_equity_factors().len(), 19);
        assert_eq!(factor_universe_version().len(), 12);
        // Yield change: 4.00% -> 5.00% == +0.0100 (+100 bps).
        assert!((FactorReturnUnit::YieldChange.period_change(4.0, 5.0) - 0.01).abs() < 1e-12);
        // Log return: 15 -> 30 == ln(2).
        assert!(
            (FactorReturnUnit::LogReturn.period_change(15.0, 30.0) - 2.0_f64.ln()).abs() < 1e-12
        );
        assert!(FactorReturnUnit::LogReturn
            .period_change(-1.0, 10.0)
            .is_nan());
    }
}
