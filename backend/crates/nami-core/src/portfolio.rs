use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::OnceLock;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::errors::{NamiError, Result};
use crate::events::locate_data_file;

pub const CASH_TICKER: &str = "CASH";
pub const CASH_USD_TICKER: &str = "CASH-USD";
pub const MAX_PORTFOLIO_POSITIONS: usize = 100;
pub const MAX_GROSS_EXPOSURE: f64 = 5.0;
pub const MIN_NEUTRAL_GROSS_EXPOSURE: f64 = 0.10;

/// True for USD-numeraire zero-beta cash sleeves (`CASH` and explicitly denominated `CASH-USD`).
/// Non-USD cash (e.g. `CASH-JPY`, `CASH-SGD`) is deliberately excluded so it is never silently
/// collapsed into a zero-return USD placeholder without explicit FX-factor treatment.
pub fn is_usd_cash_ticker(ticker: &str) -> bool {
    let u = ticker.trim().to_ascii_uppercase();
    u == CASH_TICKER || u == CASH_USD_TICKER
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Portfolio {
    pub name: String,
    pub description: String,
    pub holdings: IndexMap<String, f64>,
    pub benchmark: Option<String>,
}

fn is_valid_exposure_profile(holdings: &IndexMap<String, f64>) -> std::result::Result<(), String> {
    if holdings.is_empty() {
        return Err("Portfolio is empty; add at least one holding.".to_string());
    }
    for (ticker, &w) in holdings {
        if !w.is_finite() {
            return Err(format!("{ticker} weight must be finite."));
        }
    }
    let net: f64 = holdings.values().sum();
    let gross: f64 = holdings.values().map(|w| w.abs()).sum();
    if gross <= 0.0 {
        return Err("Portfolio gross exposure must be positive.".to_string());
    }
    if gross > MAX_GROSS_EXPOSURE + 1e-6 {
        return Err(format!(
            "Portfolio gross exposure ({gross:.2}x) exceeds maximum {MAX_GROSS_EXPOSURE:.1}x."
        ));
    }
    let has_long = holdings.values().any(|&w| w > 1e-9);
    let has_short = holdings.values().any(|&w| w < -1e-9);
    let is_funded = (0.999..=1.001).contains(&net);
    let is_dollar_neutral =
        net.abs() <= 0.001 && has_long && has_short && gross >= MIN_NEUTRAL_GROSS_EXPOSURE - 1e-6;
    if !is_funded && !is_dollar_neutral {
        return Err(format!(
            "Portfolio weights must sum to 1.00 (funded) or 0.00 (dollar-neutral long/short); got net {net:.4}, gross {gross:.4}."
        ));
    }
    Ok(())
}

impl Portfolio {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        holdings: IndexMap<String, f64>,
        benchmark: Option<String>,
    ) -> Result<Self> {
        is_valid_exposure_profile(&holdings).map_err(NamiError::Validation)?;
        Ok(Self {
            name: name.into(),
            description: description.into(),
            holdings,
            benchmark,
        })
    }

    pub fn net_exposure(&self) -> f64 {
        self.holdings.values().sum()
    }

    pub fn gross_exposure(&self) -> f64 {
        self.holdings.values().map(|w| w.abs()).sum()
    }

    pub fn has_short_positions(&self) -> bool {
        self.holdings.values().any(|&w| w < -1e-9)
    }

    pub fn tickers(&self) -> Vec<String> {
        self.holdings.keys().cloned().collect()
    }

    pub fn market_tickers(&self) -> Vec<String> {
        self.holdings
            .keys()
            .filter(|t| !is_usd_cash_ticker(t))
            .cloned()
            .collect()
    }

    pub fn holdings_btreemap(&self) -> BTreeMap<String, f64> {
        self.holdings.iter().map(|(k, v)| (k.clone(), *v)).collect()
    }
}

pub const MAX_TICKER_LEN: usize = 24;

pub fn normalize_ticker(raw: &str) -> String {
    let s = raw.trim();
    if let Some((head, tail)) = s.rsplit_once('.') {
        format!("{}.{}", head.to_uppercase(), tail.to_uppercase())
    } else {
        s.to_uppercase()
    }
}

/// Validate a normalized ticker/symbol against a strict URL-safe market-symbol allowlist.
/// Prevents path-segment traversal (`.`, `..`, `/`, `\`, `?`, `#`) in outbound market-data URLs.
pub fn validate_ticker_symbol(ticker: &str) -> std::result::Result<(), String> {
    if ticker.is_empty() {
        return Err("Every row needs a non-blank ticker.".to_string());
    }
    if ticker.len() > MAX_TICKER_LEN {
        return Err(format!(
            "Ticker '{ticker}' exceeds maximum length of {MAX_TICKER_LEN} characters."
        ));
    }
    if ticker == "." || ticker == ".." || ticker.contains("..") {
        return Err(format!("Invalid ticker symbol '{ticker}'."));
    }
    let bytes = ticker.as_bytes();
    let first_ok = bytes[0].is_ascii_alphanumeric() || bytes[0] == b'^';
    let all_ok = bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'^' | b'=' | b'_'));
    if !first_ok || !all_ok || ticker.ends_with('.') {
        return Err(format!(
            "Invalid ticker symbol '{ticker}': allowed characters are A-Z, 0-9, '.', '-', '^', '=', '_'."
        ));
    }
    Ok(())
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
    if raw.len() > MAX_PORTFOLIO_POSITIONS {
        return (
            normalized,
            vec![format!(
                "Portfolio exceeds the maximum of {MAX_PORTFOLIO_POSITIONS} holdings (got {}).",
                raw.len()
            )],
        );
    }

    for (ticker, &weight) in raw {
        let norm = normalize_ticker(ticker);
        if let Err(msg) = validate_ticker_symbol(&norm) {
            errors.push(msg);
            continue;
        }
        if normalized.contains_key(&norm) {
            errors.push(format!("Duplicate ticker not allowed: {norm}"));
            continue;
        }
        if !weight.is_finite() {
            errors.push(format!("{norm} weight must be finite."));
        } else {
            normalized.insert(norm, weight);
        }
    }

    if !errors.is_empty() {
        return (normalized, errors);
    }

    let net_raw: f64 = normalized.values().sum();
    let gross_raw: f64 = normalized.values().map(|w| w.abs()).sum();
    if (95.0..=105.0).contains(&net_raw)
        || (net_raw.abs() <= 0.1 && (10.0..=500.0).contains(&gross_raw))
    {
        for w in normalized.values_mut() {
            *w /= 100.0;
        }
    }

    if let Err(msg) = is_valid_exposure_profile(&normalized) {
        errors.push(msg);
    }

    let market_gross: f64 = normalized
        .iter()
        .filter(|(t, _)| !is_usd_cash_ticker(t))
        .map(|(_, &w)| w.abs())
        .sum();
    if market_gross <= 0.0 {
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
    if raw.len() > MAX_PORTFOLIO_POSITIONS {
        return (
            normalized,
            vec![format!(
                "Portfolio exceeds the maximum of {MAX_PORTFOLIO_POSITIONS} positions (got {}).",
                raw.len()
            )],
        );
    }

    for (ticker, &qty) in raw {
        let norm = normalize_ticker(ticker);
        if let Err(msg) = validate_ticker_symbol(&norm) {
            errors.push(msg);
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
            .filter(|(t, _)| !is_usd_cash_ticker(t))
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

        // Funded 130/30 long/short book (both decimal and percent forms)
        let mut ls_funded = IndexMap::new();
        ls_funded.insert("AAPL".to_string(), 1.3);
        ls_funded.insert("XOM".to_string(), -0.3);
        let (norm_ls, errs_ls) = validate_holdings(&ls_funded);
        assert!(errs_ls.is_empty());
        let p_ls = Portfolio::new("130/30", "funded L/S", norm_ls, None).unwrap();
        assert!((p_ls.net_exposure() - 1.0).abs() < 1e-12);
        assert!((p_ls.gross_exposure() - 1.6).abs() < 1e-12);
        assert!(p_ls.has_short_positions());

        // Dollar-neutral long/short book (percent form auto-scaled)
        let mut ls_neutral = IndexMap::new();
        ls_neutral.insert("NVDA".to_string(), 100.0);
        ls_neutral.insert("SPY".to_string(), -100.0);
        let (norm_mn, errs_mn) = validate_holdings(&ls_neutral);
        assert!(errs_mn.is_empty());
        assert!((norm_mn["NVDA"] - 1.0).abs() < 1e-12);
        assert!((norm_mn["SPY"] - (-1.0)).abs() < 1e-12);
        let p_mn = Portfolio::new("Neutral", "market neutral", norm_mn, None).unwrap();
        assert!(p_mn.net_exposure().abs() < 1e-12);
        assert!((p_mn.gross_exposure() - 2.0).abs() < 1e-12);

        // Excess gross leverage (> 5.0x) rejected
        let mut over_lev = IndexMap::new();
        over_lev.insert("AAPL".to_string(), 3.5);
        over_lev.insert("SPY".to_string(), -2.5);
        let (_, errs_lev) = validate_holdings(&over_lev);
        assert!(!errs_lev.is_empty());
    }
}
