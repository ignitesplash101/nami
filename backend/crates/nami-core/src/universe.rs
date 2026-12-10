use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::errors::{NamiError, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorDef {
    pub name: &'static str,
    pub ticker: &'static str,
    pub group: &'static str,
    pub short_label: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorMetadata {
    pub key: String,
    pub ticker: String,
    pub group: String,
    pub short_label: String,
    pub display_name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorPromptDescription {
    pub name: String,
    pub ticker: String,
    pub group: String,
    pub short_label: String,
    pub display_name: String,
    pub description: String,
}

/// Exact 26-factor universe in canonical insertion order.
pub const FACTORS: &[FactorDef] = &[
    // Market
    FactorDef {
        name: "SPY",
        ticker: "SPY",
        group: "market",
        short_label: "US large-cap",
        display_name: "US large-cap equities",
        description: "S&P 500 ETF; decimal price return (-0.05 = -5%).",
    },
    FactorDef {
        name: "ACWI",
        ticker: "ACWI",
        group: "market",
        short_label: "Global equities",
        display_name: "Global equities",
        description: "MSCI All Country World ETF (~64% US, ~25% DM ex-US, ~11% EM); decimal price return. Must remain broadly consistent with SPY, EFA, and plausible EM direction.",
    },
    FactorDef {
        name: "EFA",
        ticker: "EFA",
        group: "market",
        short_label: "DM ex-US equities",
        display_name: "Developed ex-US equities",
        description: "MSCI EAFE ETF (developed Europe, Japan, Australasia — no US); decimal price return. The lever for non-US developed stress diverging from US equities.",
    },
    // Sectors
    FactorDef {
        name: "XLK",
        ticker: "XLK",
        group: "sector",
        short_label: "US technology",
        display_name: "US technology",
        description: "US Technology sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLF",
        ticker: "XLF",
        group: "sector",
        short_label: "US financials",
        display_name: "US financials",
        description: "US Financials sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLE",
        ticker: "XLE",
        group: "sector",
        short_label: "US energy",
        display_name: "US energy",
        description: "US Energy sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLV",
        ticker: "XLV",
        group: "sector",
        short_label: "US health care",
        display_name: "US health care",
        description: "US Health Care sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLI",
        ticker: "XLI",
        group: "sector",
        short_label: "US industrials",
        display_name: "US industrials",
        description: "US Industrials sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLY",
        ticker: "XLY",
        group: "sector",
        short_label: "US discretionary",
        display_name: "US consumer discretionary",
        description: "US Consumer Discretionary sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLP",
        ticker: "XLP",
        group: "sector",
        short_label: "US staples",
        display_name: "US consumer staples",
        description: "US Consumer Staples sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLU",
        ticker: "XLU",
        group: "sector",
        short_label: "US utilities",
        display_name: "US utilities",
        description: "US Utilities sector ETF (long-only; rate-sensitive defensive with AI data-center power-demand exposure); decimal price return.",
    },
    FactorDef {
        name: "XLB",
        ticker: "XLB",
        group: "sector",
        short_label: "US materials",
        display_name: "US materials",
        description: "US Materials sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLRE",
        ticker: "XLRE",
        group: "sector",
        short_label: "US real estate",
        display_name: "US real estate",
        description: "US Real Estate sector ETF; decimal price return.",
    },
    FactorDef {
        name: "XLC",
        ticker: "XLC",
        group: "sector",
        short_label: "US comm services",
        display_name: "US communication services",
        description: "US Communication Services sector ETF; decimal price return.",
    },
    // Styles
    FactorDef {
        name: "MTUM",
        ticker: "MTUM",
        group: "style",
        short_label: "Momentum",
        display_name: "Momentum stocks",
        description: "MSCI USA Momentum long-only equity ETF (not long-short; market beta ~1.0-1.15); decimal price return.",
    },
    FactorDef {
        name: "QUAL",
        ticker: "QUAL",
        group: "style",
        short_label: "Quality",
        display_name: "Quality stocks",
        description: "MSCI USA Quality long-only equity ETF (not long-short; market beta ~0.95-1.05, overweight high-ROE mega-cap tech and communication services); decimal price return.",
    },
    FactorDef {
        name: "VLUE",
        ticker: "VLUE",
        group: "style",
        short_label: "Value",
        display_name: "Value stocks",
        description: "MSCI USA Value long-only equity ETF (not long-short; market beta ~0.95-1.05); decimal price return.",
    },
    FactorDef {
        name: "SIZE",
        ticker: "SIZE",
        group: "style",
        short_label: "Small-cap tilt",
        display_name: "Small-cap tilt",
        description: "MSCI USA Size (small-cap) long-only equity ETF (not long-short; market beta ~1.05-1.15); decimal price return.",
    },
    FactorDef {
        name: "USMV",
        ticker: "USMV",
        group: "style",
        short_label: "Low volatility",
        display_name: "Low-volatility stocks",
        description: "MSCI USA Minimum Volatility long-only equity ETF (not long-short; market beta ~0.70-0.75 with ±5% sector caps vs MSCI USA, including material tech/financials weight); decimal price return.",
    },
    // Macro
    FactorDef {
        name: "TNX",
        ticker: "^TNX",
        group: "macro",
        short_label: "US 10Y yield",
        display_name: "US 10Y yield",
        description: "CBOE 10-Year Treasury Note Yield Index; decimal change in the yield index level (e.g., +0.05 moves the 10Y yield from 4.00% to about 4.20%).",
    },
    FactorDef {
        name: "DXY",
        ticker: "DX-Y.NYB",
        group: "macro",
        short_label: "US dollar",
        display_name: "US dollar",
        description: "ICE US Dollar Index; decimal change in the index level (dollar strength against a basket of major currencies).",
    },
    FactorDef {
        name: "VIX",
        ticker: "^VIX",
        group: "macro",
        short_label: "Equity volatility",
        display_name: "Equity volatility",
        description: "CBOE Volatility Index (S&P 500 implied vol); decimal change in the VIX level (e.g., 15 -> 22.5 == +0.50). Level-dependent: the same decimal move means different vol points at different starting levels.",
    },
    FactorDef {
        name: "OIL",
        ticker: "CL=F",
        group: "macro",
        short_label: "Oil price",
        display_name: "Oil price",
        description: "WTI Crude Oil front-month futures; decimal change in the futures price.",
    },
    FactorDef {
        name: "HYG",
        ticker: "HYG",
        group: "macro",
        short_label: "High-yield credit",
        display_name: "High-yield credit",
        description: "iBoxx USD High Yield Corporate Bond ETF; decimal price return. Falls when credit spreads widen — the credit-stress lever for default/banking scenarios.",
    },
    FactorDef {
        name: "GLD",
        ticker: "GLD",
        group: "macro",
        short_label: "Gold",
        display_name: "Gold",
        description: "SPDR Gold Shares; decimal price return. Flight-to-quality and inflation-fear hedge; often rallies when risk assets fall.",
    },
    FactorDef {
        name: "SHY",
        ticker: "SHY",
        group: "macro",
        short_label: "Short Treasuries",
        display_name: "Short-duration Treasuries",
        description: "1-3 Year Treasury Bond ETF (~1.8y duration; decimal price return, small magnitudes: +0.004 ≈ -22bps 2Y yield drop). Rallies on flight-to-quality and rate-cut repricing; falls on hawkish front-end repricing.",
    },
];

pub fn factor_by_name(name: &str) -> Option<&'static FactorDef> {
    FACTORS.iter().find(|f| f.name == name)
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
            short_label: f.short_label.to_string(),
            display_name: f.display_name.to_string(),
            description: f.description.to_string(),
        })
        .collect()
}

/// Short 12-char SHA256 hash of `[(name, ticker, group)]` sorted by name, formatted with
/// Python `json.dumps(..., sort_keys=True)` spacing (`", "` after commas) for byte-identical
/// scenario cache-key parity with Python (`3d07434f1346`).
pub fn factor_universe_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let mut sorted: Vec<&FactorDef> = FACTORS.iter().collect();
        sorted.sort_by_key(|f| f.name);
        let items: Vec<String> = sorted
            .into_iter()
            .map(|f| {
                format!(
                    "[{}, {}, {}]",
                    serde_json::to_string(f.name).unwrap(),
                    serde_json::to_string(f.ticker).unwrap(),
                    serde_json::to_string(f.group).unwrap()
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
    fn factor_universe_version_matches_python_golden_hash() {
        assert_eq!(FACTORS.len(), 26);
        assert_eq!(factor_universe_version(), "3d07434f1346");
    }
}
