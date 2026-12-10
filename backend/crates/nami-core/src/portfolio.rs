use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::OnceLock;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::errors::{NamiError, Result};
use crate::events::locate_data_file;

pub const CASH_TICKER: &str = "CASH";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Portfolio {
    pub name: String,
    pub description: String,
    pub holdings: IndexMap<String, f64>,
    pub benchmark: Option<String>,
}

impl Portfolio {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        holdings: IndexMap<String, f64>,
        benchmark: Option<String>,
    ) -> Result<Self> {
        let total: f64 = holdings.values().sum();
        if !(0.999..=1.001).contains(&total) {
            return Err(NamiError::Validation(format!(
                "Portfolio weights must sum to 1.0 (got {total:.4})"
            )));
        }
        Ok(Self {
            name: name.into(),
            description: description.into(),
            holdings,
            benchmark,
        })
    }

    pub fn tickers(&self) -> Vec<String> {
        self.holdings.keys().cloned().collect()
    }

    pub fn market_tickers(&self) -> Vec<String> {
        self.holdings
            .keys()
            .filter(|t| t.as_str() != CASH_TICKER)
            .cloned()
            .collect()
    }

    pub fn holdings_btreemap(&self) -> BTreeMap<String, f64> {
        self.holdings.iter().map(|(k, v)| (k.clone(), *v)).collect()
    }
}

pub fn normalize_ticker(raw: &str) -> String {
    let s = raw.trim();
    if let Some((head, tail)) = s.rsplit_once('.') {
        format!("{}.{}", head.to_uppercase(), tail.to_uppercase())
    } else {
        s.to_uppercase()
    }
}

pub fn validate_holdings(raw: &IndexMap<String, f64>) -> (IndexMap<String, f64>, Vec<String>) {
    let mut errors = Vec::new();
    let mut normalized = IndexMap::new();

    if raw.is_empty() {
        return (
            normalized,
            vec!["Portfolio is empty; add at least one holding.".to_string()],
        );
    }

    for (ticker, &weight) in raw {
        let norm = normalize_ticker(ticker);
        if norm.is_empty() {
            errors.push("Every row needs a non-blank ticker.".to_string());
            continue;
        }
        if normalized.contains_key(&norm) {
            errors.push(format!("Duplicate ticker not allowed: {norm}"));
            continue;
        }
        if !weight.is_finite() {
            errors.push(format!("{norm} weight must be finite."));
        } else if weight < 0.0 {
            errors.push(format!("{norm} weight cannot be negative."));
        } else {
            normalized.insert(norm, weight);
        }
    }

    if !errors.is_empty() {
        return (normalized, errors);
    }

    let mut total: f64 = normalized.values().sum();
    if (95.0..=105.0).contains(&total) {
        for w in normalized.values_mut() {
            *w /= 100.0;
        }
        total = normalized.values().sum();
    }

    if !(0.999..=1.001).contains(&total) {
        errors.push(format!("Weights must sum to 1.00 (currently {total:.4})."));
    }

    let market_weight: f64 = normalized
        .iter()
        .filter(|(t, _)| t.as_str() != CASH_TICKER)
        .map(|(_, &w)| w)
        .sum();
    if market_weight <= 0.0 {
        errors.push("Portfolio needs at least one non-cash holding.".to_string());
    }

    (normalized, errors)
}

pub fn validate_quantities(raw: &IndexMap<String, f64>) -> (IndexMap<String, f64>, Vec<String>) {
    let mut errors = Vec::new();
    let mut normalized = IndexMap::new();

    if raw.is_empty() {
        return (
            normalized,
            vec!["No positions; add at least one holding with a share quantity.".to_string()],
        );
    }

    for (ticker, &qty) in raw {
        let norm = normalize_ticker(ticker);
        if norm.is_empty() {
            errors.push("Every row needs a non-blank ticker.".to_string());
            continue;
        }
        if normalized.contains_key(&norm) {
            errors.push(format!("Duplicate ticker not allowed: {norm}"));
            continue;
        }
        if !qty.is_finite() {
            errors.push(format!("{norm} quantity must be finite."));
        } else if qty < 0.0 {
            errors.push(format!(
                "{norm} quantity cannot be negative (short positions are not supported in v1)."
            ));
        } else {
            normalized.insert(norm, qty);
        }
    }

    if errors.is_empty() {
        let market_qty: f64 = normalized
            .iter()
            .filter(|(t, _)| t.as_str() != CASH_TICKER)
            .map(|(_, &q)| q)
            .sum();
        if market_qty <= 0.0 {
            errors.push(
                "At least one non-cash position must have a positive share quantity.".to_string(),
            );
        }
    }

    (normalized, errors)
}

pub fn validate_nav(nav: f64) -> (f64, Vec<String>) {
    if !nav.is_finite() {
        return (
            nav,
            vec!["Portfolio value (NAV) must be finite.".to_string()],
        );
    }
    if nav <= 0.0 {
        return (
            nav,
            vec!["Portfolio value (NAV) must be positive.".to_string()],
        );
    }
    (nav, Vec::new())
}

#[derive(Debug, Clone, Deserialize)]
struct SampleWeightsSnapshot {
    as_of: Option<String>,
    #[serde(default)]
    ticker_meta: HashMap<String, TickerMetaEntry>,
    #[serde(default)]
    weights: HashMap<String, IndexMap<String, f64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TickerMetaEntry {
    pub sector: String,
    pub country: String,
}

struct LoadedSamples {
    as_of: String,
    portfolios: IndexMap<String, Portfolio>,
    ticker_meta: HashMap<String, TickerMetaEntry>,
}

const SAMPLE_META: &[(&str, &str, &str, &str)] = &[
    (
        "msci_world",
        "MSCI World (developed-world large-cap proxy)",
        "Developed-market large caps (US + ex-US ADRs), cap-weighted",
        "URTH",
    ),
    (
        "us_tech_growth",
        "US Tech Growth",
        "FAANG+ and semiconductor large caps, cap-weighted",
        "QQQ",
    ),
    (
        "defensive_mix",
        "Defensive Mix",
        "Staples, utilities, and healthcare large caps, cap-weighted",
        "SPLV",
    ),
    (
        "japan_equity",
        "Japan Equity (large caps)",
        "Large Japanese names, cap-weighted. Tickers use the .T suffix for Tokyo",
        "EWJ",
    ),
];

fn load_samples_from_path(path: &Path) -> Result<LoadedSamples> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| NamiError::Config(format!("Failed to read {}: {e}", path.display())))?;
    let snap: SampleWeightsSnapshot = serde_json::from_str(&raw)
        .map_err(|e| NamiError::Config(format!("Invalid sample_portfolio_weights.json: {e}")))?;
    let as_of = snap.as_of.unwrap_or_else(|| "unknown".to_string());

    let mut portfolios = IndexMap::new();
    for &(key, name, desc_prefix, bench) in SAMPLE_META {
        let raw_w = snap.weights.get(key).ok_or_else(|| {
            NamiError::Config(format!(
                "Missing sample portfolio '{key}' in sample_portfolio_weights.json"
            ))
        })?;
        if raw_w.is_empty() {
            return Err(NamiError::Config(format!(
                "Empty sample portfolio '{key}' in sample_portfolio_weights.json"
            )));
        }
        let total: f64 = raw_w.values().sum();
        if total <= 0.0 || !total.is_finite() {
            return Err(NamiError::Config(format!(
                "Invalid weight sum for sample portfolio '{key}'"
            )));
        }
        let mut normalized = IndexMap::with_capacity(raw_w.len());
        for (ticker, &w) in raw_w {
            normalized.insert(ticker.clone(), w / total);
        }
        let p = Portfolio::new(
            name,
            format!("{desc_prefix} (as of {as_of})."),
            normalized,
            Some(bench.to_string()),
        )?;
        portfolios.insert(key.to_string(), p);
    }

    let mut ticker_meta = snap.ticker_meta;
    ticker_meta.insert(
        CASH_TICKER.to_string(),
        TickerMetaEntry {
            sector: "Cash".to_string(),
            country: "Cash".to_string(),
        },
    );

    Ok(LoadedSamples {
        as_of,
        portfolios,
        ticker_meta,
    })
}

fn loaded_samples() -> Result<&'static LoadedSamples> {
    static SAMPLES: OnceLock<LoadedSamples> = OnceLock::new();
    if let Some(s) = SAMPLES.get() {
        return Ok(s);
    }
    let path = locate_data_file("sample_portfolio_weights.json")?;
    let loaded = load_samples_from_path(&path)?;
    let _ = SAMPLES.set(loaded);
    Ok(SAMPLES.get().expect("initialized"))
}

pub fn sample_portfolios() -> Result<&'static IndexMap<String, Portfolio>> {
    Ok(&loaded_samples()?.portfolios)
}

pub fn get_sample_portfolio(key: &str) -> Result<Portfolio> {
    sample_portfolios()?
        .get(key)
        .cloned()
        .ok_or_else(|| NamiError::Validation(format!("Unknown sample portfolio: {key}")))
}

pub fn sample_benchmark(key: &str) -> Option<String> {
    sample_portfolios()
        .ok()
        .and_then(|m| m.get(key))
        .and_then(|p| p.benchmark.clone())
}

pub fn sample_as_of() -> Result<&'static str> {
    Ok(loaded_samples()?.as_of.as_str())
}

pub fn ticker_metadata() -> Result<&'static HashMap<String, TickerMetaEntry>> {
    Ok(&loaded_samples()?.ticker_meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_four_sample_portfolios() {
        let samples = sample_portfolios().unwrap();
        assert_eq!(samples.len(), 4);
        assert_eq!(samples["msci_world"].holdings.len(), 50);
        assert_eq!(samples["us_tech_growth"].holdings.len(), 18);
        assert_eq!(samples["defensive_mix"].holdings.len(), 17);
        assert_eq!(samples["japan_equity"].holdings.len(), 16);
        assert_eq!(sample_benchmark("japan_equity").as_deref(), Some("EWJ"));
        assert_eq!(sample_as_of().unwrap(), "2026-05-30");
    }

    #[test]
    fn validates_percent_and_cash_rules() {
        let mut h = IndexMap::new();
        h.insert("aapl".to_string(), 60.0);
        h.insert("7203.t".to_string(), 40.0);
        let (norm, errs) = validate_holdings(&h);
        assert!(errs.is_empty());
        assert!((norm["AAPL"] - 0.6).abs() < 1e-9);
        assert!((norm["7203.T"] - 0.4).abs() < 1e-9);

        let mut cash_only = IndexMap::new();
        cash_only.insert("CASH".to_string(), 1.0);
        let (_, errs) = validate_holdings(&cash_only);
        assert_eq!(errs, vec!["Portfolio needs at least one non-cash holding."]);
    }
}
