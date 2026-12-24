//! Built-in verified instrument registry & analytical risk proxy mappings (Phase 6).
//!
//! Strictly separates actual accounting valuation (units, NAV, quotation convention, currency)
//! from analytical risk representation (ETF / composite / currency-hedged proxy). A proxy
//! NEVER replaces actual instrument quantities or MTM balances in valuation reporting.

use chrono::Utc;
use indexmap::IndexMap;

use crate::wealth::{AssetClass, InstrumentRecord, LiquidityTier, RiskProxyConfig, RiskProxyMode};

/// Return the curated built-in multi-asset instrument registry covering Japanese mutual funds,
/// DC pension funds, crypto / liquid staking tokens, and multicurrency cash sleeves.
pub fn builtin_instruments() -> Vec<InstrumentRecord> {
    let now = Utc::now();
    let mut items = Vec::new();

    let mut add = |id: &str,
                   name: &str,
                   aliases: &[&str],
                   ticker: &str,
                   asset_class: AssetClass,
                   currency: &str,
                   unit_multiplier: f64,
                   quotation_convention: &str,
                   benchmark: Option<&str>,
                   hedged_currency: Option<&str>,
                   liquidity: LiquidityTier,
                   tags: &[&str],
                   proxy_mode: RiskProxyMode,
                   proxy_weights: &[(&str, f64)],
                   provenance: &str,
                   sector: Option<&str>,
                   country: Option<&str>| {
        let mut pw = IndexMap::new();
        for &(k, v) in proxy_weights {
            pw.insert(k.to_string(), v);
        }
        items.push(InstrumentRecord {
            instrument_id: id.to_string(),
            name: name.to_string(),
            aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
            ticker: ticker.to_string(),
            isin: None,
            exchange: None,
            asset_class,
            currency: currency.to_string(),
            unit_multiplier,
            quotation_convention: quotation_convention.to_string(),
            benchmark: benchmark.map(str::to_string),
            hedged_currency: hedged_currency.map(str::to_string),
            default_liquidity: liquidity,
            default_tags: tags.iter().map(|s| (*s).to_string()).collect(),
            risk_proxy: RiskProxyConfig {
                mode: proxy_mode,
                proxy_weights: pw,
                currency_hedged: hedged_currency.is_some(),
                hedge_currency: hedged_currency.map(str::to_string),
                unhedged_proxies: Vec::new(),
                benchmark: benchmark.map(str::to_string),
                custom_factor_betas: IndexMap::new(),
                confidence: "high".to_string(),
                provenance: provenance.to_string(),
                tracking_diff_bps: None,
            },
            sector: sector.map(str::to_string),
            country: country.map(str::to_string),
            custom: false,
            notes: String::new(),
            updated_at: now,
        });
    };

    // 1. Rakuten Plus All Country Equity Index Fund (JPY unhedged, quoted per 10,000 units)
    add(
        "jp_fund_rakuten_plus_all_country",
        "Rakuten Plus All Country Equity Index Fund",
        &[
            "Rakuten Plus All Country",
            "楽天・プラス・オールカントリー",
            "楽天・オールカントリー株式インデックス・ファンド",
            "楽天オルカン",
        ],
        "RAKUTEN-ALL-COUNTRY",
        AssetClass::JpMutualFund,
        "JPY",
        0.0001,
        "JPY per 10,000 units (unhedged global equities)",
        Some("All Country World Index (net dividends, JPY converted, unhedged)"),
        None,
        LiquidityTier::Liquid,
        &["Core", "Global Equity", "Japan Brokerage"],
        RiskProxyMode::EtfProxy,
        &[("ACWI", 1.0)],
        "Official fund prospectus: unhedged developed + emerging global equity tracker quoted per 10,000 units; modeled via ACWI.",
        Some("Broad Equity"),
        Some("Global"),
    );

    // 2. Rakuten Plus S&P 500 Index Fund (JPY unhedged, quoted per 10,000 units)
    add(
        "jp_fund_rakuten_plus_sp500",
        "Rakuten Plus US Large-Cap 500 Index Fund",
        &[
            "Rakuten Plus S&P 500",
            "楽天・プラス・S&P500",
            "楽天・S&P500インデックス・ファンド",
        ],
        "RAKUTEN-SP500",
        AssetClass::JpMutualFund,
        "JPY",
        0.0001,
        "JPY per 10,000 units (unhedged US large-cap equities)",
        Some("US Large-Cap 500 Index (net dividends, JPY converted, unhedged)"),
        None,
        LiquidityTier::Liquid,
        &["Core", "US Equity", "Japan Brokerage"],
        RiskProxyMode::EtfProxy,
        &[("SPY", 1.0)],
        "Official fund prospectus: unhedged US large-cap index tracker quoted per 10,000 units; modeled via SPY.",
        Some("Broad Equity"),
        Some("United States"),
    );

    // 3. Rakuten Index Balance Bond-Focused Fund (30% unhedged global eq / 70% JPY-hedged global IG bonds)
    add(
        "jp_fund_rakuten_balance_bond",
        "Rakuten Index Balance Fund (Bond-Focused)",
        &[
            "Rakuten Index Balance Bond-Focused Fund",
            "楽天・インデックス・バランス・ファンド（債券重視型）",
            "楽天バランス債券重視",
        ],
        "RAKUTEN-BAL-BOND",
        AssetClass::JpMutualFund,
        "JPY",
        0.0001,
        "JPY per 10,000 units (30% global equity unhedged / 70% global IG bonds JPY-hedged)",
        Some("30% Global Equity (unhedged) + 70% Global Aggregate Bond (JPY-hedged)"),
        Some("JPY"),
        LiquidityTier::Liquid,
        &["Defensive", "Balanced", "Fixed Income"],
        RiskProxyMode::CompositeProxy,
        &[("ACWI", 0.30), ("TLT", 0.35), ("SHY", 0.35)],
        "Official fund prospectus: 30/70 equity/bond target mix with JPY-hedged bond sleeve; modeled via 30% ACWI + 35% TLT + 35% SHY.",
        Some("Multi-Asset"),
        Some("Global"),
    );

    // 4. Rakuten USD Money Market Fund (USD par NAV ~1.00, short-term US Treasury/CP money market)
    add(
        "usd_mmf_rakuten",
        "Rakuten USD Money Market Fund",
        &["Rakuten USD Money Market Fund", "楽天・米ドルMMF", "USD MMF"],
        "RAKUTEN-USD-MMF",
        AssetClass::MoneyMarketFund,
        "USD",
        1.0,
        "USD per unit (floating/stable ~1.00 USD NAV; FX-exposed to JPY investors)",
        Some("USD short-term money market / T-bill yield"),
        None,
        LiquidityTier::ShortTerm,
        &["Cash Equivalent", "USD", "Defensive"],
        RiskProxyMode::EtfProxy,
        &[("SHY", 1.0)],
        "Short-duration USD money market sleeve; USD principal near-zero duration with full USD/reporting FX exposure, modeled conservatively via SHY.",
        Some("Cash & Short Duration"),
        Some("United States"),
    );

    // 5. DC Foreign Equity Index Open (Defined Contribution Pension — Developed ex-Japan Equities, unhedged)
    add(
        "jp_dc_foreign_equity_index_open",
        "DC Foreign Equity Index Open",
        &[
            "DC Foreign Equity Index Open",
            "DC外国株式インデックスファンド",
            "DC外国株式インデックス・オープン",
            "外国株式インデックスオープン",
        ],
        "DC-FOREIGN-EQ",
        AssetClass::DcPension,
        "JPY",
        0.0001,
        "JPY per 10,000 units (unhedged Developed ex-Japan equities)",
        Some("Developed Markets ex-Japan Equity Index (JPY converted, unhedged)"),
        None,
        LiquidityTier::Retirement,
        &["Retirement", "Core", "Global Equity"],
        RiskProxyMode::CompositeProxy,
        &[("SPY", 0.73), ("EFA", 0.27)],
        "Defined-contribution pension developed ex-Japan equity index fund (~73% US / ~27% developed ex-US, unhedged JPY); modeled via 73% SPY + 27% EFA.",
        Some("Broad Equity"),
        Some("Global"),
    );

    // 6. Tawara No-Load Nikkei 225 (Japanese equities, quoted per 10,000 units)
    add(
        "jp_fund_tawara_nikkei225",
        "Tawara No-Load Nikkei 225",
        &[
            "Tawara No-Load Nikkei 225",
            "たわらノーロード 日経225",
            "たわら日経225",
        ],
        "TAWARA-N225",
        AssetClass::JpMutualFund,
        "JPY",
        0.0001,
        "JPY per 10,000 units (Japanese large-cap equities, JPY)",
        Some("Nikkei 225 Total Return Index (JPY)"),
        None,
        LiquidityTier::Liquid,
        &["Core", "Japan", "Japan Equity"],
        RiskProxyMode::EtfProxy,
        &[("EWJ", 1.0)],
        "Official fund prospectus: domestic Nikkei 225 index fund quoted per 10,000 units; modeled in USD-basis factor engine via EWJ.",
        Some("Broad Equity"),
        Some("Japan"),
    );

    // 7. Bitcoin (BTC)
    add(
        "crypto_btc",
        "Bitcoin",
        &["Bitcoin", "BTC", "BTC-USD"],
        "BTC-USD",
        AssetClass::CryptoBtc,
        "USD",
        1.0,
        "USD per 1 BTC (spot 24/7)",
        Some("Bitcoin spot USD"),
        None,
        LiquidityTier::Liquid,
        &["Digital Assets", "Crypto", "Speculative"],
        RiskProxyMode::DirectMarket,
        &[("BTC-USD", 1.0)],
        "Direct spot market price & weekly return series via BTC-USD.",
        Some("Digital Assets"),
        Some("Global"),
    );

    // 8. Ethereum (ETH)
    add(
        "crypto_eth",
        "Ethereum",
        &["Ethereum", "ETH", "ETH-USD"],
        "ETH-USD",
        AssetClass::CryptoEth,
        "USD",
        1.0,
        "USD per 1 ETH (spot 24/7)",
        Some("Ethereum spot USD"),
        None,
        LiquidityTier::Liquid,
        &["Digital Assets", "Crypto", "Speculative"],
        RiskProxyMode::DirectMarket,
        &[("ETH-USD", 1.0)],
        "Direct spot market price & weekly return series via ETH-USD.",
        Some("Digital Assets"),
        Some("Global"),
    );

    // 9. Stader ETHx (Liquid Staking Token tracking staked ETH)
    add(
        "crypto_stader_ethx",
        "Stader ETHx",
        &["Stader ETHx", "ETHx", "ETHX", "ETHX-USD"],
        "ETHX-USD",
        AssetClass::CryptoLst,
        "USD",
        1.0,
        "USD per 1 ETHx (accruing staked-ETH exchange rate)",
        Some("Staked Ethereum (ETH + staking yield accrual)"),
        None,
        LiquidityTier::Liquid,
        &["Digital Assets", "Crypto", "Liquid Staking"],
        RiskProxyMode::EtfProxy,
        &[("ETH-USD", 1.0)],
        "Liquid staking token redeemable for staked ETH; actual valuation uses ETHx spot/manual NAV while factor/volatility risk is proxied 1:1 via ETH-USD.",
        Some("Digital Assets"),
        Some("Global"),
    );

    // 10. Multicurrency Cash Sleeves
    for (code, label) in [
        ("USD", "US Dollar Cash"),
        ("JPY", "Japanese Yen Cash"),
        ("SGD", "Singapore Dollar Cash"),
        ("HKD", "Hong Kong Dollar Cash"),
        ("EUR", "Euro Cash"),
        ("GBP", "British Pound Cash"),
        ("CAD", "Canadian Dollar Cash"),
        ("AUD", "Australian Dollar Cash"),
        ("CHF", "Swiss Franc Cash"),
    ] {
        let ticker = if code == "USD" {
            "CASH".to_string()
        } else {
            format!("CASH-{code}")
        };
        add(
            &format!("cash_{}", code.to_ascii_lowercase()),
            label,
            &[&ticker, &format!("{code} Cash"), &format!("{code} Deposit")],
            &ticker,
            AssetClass::Cash,
            code,
            1.0,
            &format!("1.00 {code} par value"),
            None,
            None,
            LiquidityTier::Immediate,
            &["Cash", "Immediate", code],
            RiskProxyMode::DirectMarket,
            &[("CASH", 1.0)],
            "Cash balance valued at par in native currency and FX-converted to reporting currency; zero equity factor beta.",
            Some("Cash"),
            Some("Global"),
        );
    }

    // The bond sleeve is hedged to JPY; the global equity sleeve is not.
    if let Some(fund) = items
        .iter_mut()
        .find(|i| i.instrument_id == "jp_fund_rakuten_balance_bond")
    {
        fund.risk_proxy.unhedged_proxies = vec!["ACWI".to_string()];
    }

    items
}

/// Authoritative classification entry for listed equities, ETFs, and commodities with provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedClassification {
    pub sector: &'static str,
    pub country: &'static str,
    pub asset_class: AssetClass,
    pub source: &'static str,
    pub verified_date: &'static str,
}

/// Verified equity / ETF / commodity classification registry used ahead of sample-portfolio
/// fallback metadata while still allowing custom instrument overrides and preserving genuine
/// unknowns as `"Unclassified"`.
pub fn lookup_verified_classification(ticker: &str) -> Option<VerifiedClassification> {
    let up = ticker.trim().to_ascii_uppercase();
    let (sector, country, asset_class) = match up.as_str() {
        // Explicit review tickers & major tech / semiconductor / software equities
        "PLTR" => ("Technology", "United States", AssetClass::UsEquity),
        "GOOG" | "GOOGL" => (
            "Communication Services",
            "United States",
            AssetClass::UsEquity,
        ),
        "CRWD" => ("Technology", "United States", AssetClass::UsEquity),
        "ARM" => ("Technology", "United Kingdom", AssetClass::UsEquity),
        "MU" => ("Technology", "United States", AssetClass::UsEquity),
        "NVDA" | "AMD" | "AVGO" | "INTC" | "QCOM" | "TXN" | "AMAT" | "LRCX" | "KLAC" | "SMCI"
        | "MSFT" | "AAPL" | "ORCL" | "CRM" | "ADBE" | "PANW" | "NOW" | "SNOW" | "DDOG" | "NET"
        | "APP" | "MDB" | "ZS" | "FTNT" => ("Technology", "United States", AssetClass::UsEquity),
        "TSM" => ("Technology", "Taiwan", AssetClass::UsEquity),
        "ASML" => ("Technology", "Netherlands", AssetClass::UsEquity),
        "AMZN" | "TSLA" | "HD" | "MCD" | "NKE" | "BKNG" => (
            "Consumer Discretionary",
            "United States",
            AssetClass::UsEquity,
        ),
        "META" | "NFLX" | "DIS" | "TMUS" => (
            "Communication Services",
            "United States",
            AssetClass::UsEquity,
        ),
        "VRT" | "GE" | "CAT" | "RTX" | "HON" | "UBER" | "BA" => {
            ("Industrials", "United States", AssetClass::UsEquity)
        }
        "SOFI" | "JPM" | "BAC" | "GS" | "MS" | "V" | "MA" | "BRK-B" | "SCHW" | "COIN" => {
            ("Financials", "United States", AssetClass::UsEquity)
        }
        "UNH" | "LLY" | "JNJ" | "ABBV" | "MRK" | "TMO" | "ISRG" | "HIMS" => {
            ("Health Care", "United States", AssetClass::UsEquity)
        }
        "NVO" => ("Health Care", "Denmark", AssetClass::UsEquity),
        "XOM" | "CVX" => ("Energy", "United States", AssetClass::UsEquity),
        "WMT" | "COST" | "PG" | "KO" | "PEP" => {
            ("Consumer Staples", "United States", AssetClass::UsEquity)
        }
        // Japan / Singapore / Hong Kong major listings
        "7203.T" | "6758.T" => ("Consumer Discretionary", "Japan", AssetClass::JpEquity),
        "8035.T" | "6857.T" | "6861.T" | "9984.T" => ("Technology", "Japan", AssetClass::JpEquity),
        "8306.T" | "8316.T" | "8411.T" => ("Financials", "Japan", AssetClass::JpEquity),
        "D05.SI" | "O39.SI" | "U11.SI" => ("Financials", "Singapore", AssetClass::SgEquity),
        "0700.HK" | "9988.HK" => ("Communication Services", "China", AssetClass::HkEquity),
        // Broad ETFs, fixed income ETFs, and commodities
        "SPY" | "VOO" | "VTI" | "QQQ" | "USMV" | "QUAL" | "MTUM" | "VLUE" | "SIZE" => {
            ("Broad Market ETF", "United States", AssetClass::Etf)
        }
        "ACWI" | "VT" | "URTH" | "EFA" => ("Global Equity ETF", "Global", AssetClass::Etf),
        "EWJ" => ("Country Equity ETF", "Japan", AssetClass::Etf),
        "EWY" => ("Country Equity ETF", "South Korea", AssetClass::Etf),
        "SMH" | "XLK" => ("Technology ETF", "United States", AssetClass::Etf),
        "TLT" | "SHY" | "IEF" | "SGOV" | "BIL" => {
            ("Government Bond ETF", "United States", AssetClass::GovtBond)
        }
        "HYG" | "LQD" => ("Corporate Bond ETF", "United States", AssetClass::CorpBond),
        "GLD" | "IAU" | "SLV" | "USO" | "DBC" => ("Commodities", "Global", AssetClass::Commodity),
        "UUP" => ("Currency / FX", "United States", AssetClass::Fx),
        _ => return None,
    };
    Some(VerifiedClassification {
        sector,
        country,
        asset_class,
        source: "verified_registry",
        verified_date: "2026-12-13",
    })
}

/// Find an instrument matching an explicit `instrument_id`, ticker, ISIN, or case-insensitive name/alias.
pub fn resolve_instrument<'a>(
    query_id: Option<&str>,
    ticker: &str,
    name: &str,
    isin: Option<&str>,
    catalog: &'a [InstrumentRecord],
) -> Option<&'a InstrumentRecord> {
    if let Some(id) = query_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = catalog.iter().find(|i| i.instrument_id == id) {
            return Some(found);
        }
    }
    if let Some(code) = isin.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = catalog.iter().find(|i| {
            i.isin
                .as_deref()
                .is_some_and(|x| x.eq_ignore_ascii_case(code))
        }) {
            return Some(found);
        }
    }
    let t_norm = ticker.trim();
    if !t_norm.is_empty() {
        if let Some(found) = catalog
            .iter()
            .find(|i| i.ticker.eq_ignore_ascii_case(t_norm))
        {
            return Some(found);
        }
    }
    let n_low = name.trim().to_ascii_lowercase();
    if !n_low.is_empty() {
        if let Some(found) = catalog.iter().find(|i| {
            i.name.to_ascii_lowercase() == n_low
                || i.aliases.iter().any(|a| a.to_ascii_lowercase() == n_low)
        }) {
            return Some(found);
        }
        // Substring fallback for Japanese/English fund name variants
        if let Some(found) = catalog.iter().find(|i| {
            i.aliases
                .iter()
                .any(|a| !a.is_empty() && n_low.contains(&a.to_ascii_lowercase()))
        }) {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_contains_all_required_funds_crypto_and_cash() {
        let catalog = builtin_instruments();
        assert!(
            resolve_instrument(None, "", "楽天・プラス・オールカントリー", None, &catalog)
                .is_some()
        );
        assert!(resolve_instrument(None, "", "Rakuten Plus S&P 500", None, &catalog).is_some());
        assert!(resolve_instrument(
            None,
            "",
            "Rakuten Index Balance Bond-Focused Fund",
            None,
            &catalog
        )
        .is_some());
        assert!(
            resolve_instrument(None, "", "Rakuten USD Money Market Fund", None, &catalog).is_some()
        );
        assert!(
            resolve_instrument(None, "", "DC Foreign Equity Index Open", None, &catalog).is_some()
        );
        assert!(
            resolve_instrument(None, "", "Tawara No-Load Nikkei 225", None, &catalog).is_some()
        );
        assert!(resolve_instrument(None, "BTC-USD", "", None, &catalog).is_some());
        assert!(resolve_instrument(None, "ETH-USD", "", None, &catalog).is_some());
        assert!(resolve_instrument(None, "ETHX", "Stader ETHx", None, &catalog).is_some());
        assert!(resolve_instrument(None, "CASH-JPY", "", None, &catalog).is_some());

        let rakuten_ac =
            resolve_instrument(None, "RAKUTEN-ALL-COUNTRY", "", None, &catalog).unwrap();
        assert!((rakuten_ac.unit_multiplier - 0.0001).abs() < 1e-12);
        assert_eq!(rakuten_ac.risk_proxy.proxy_weights.get("ACWI"), Some(&1.0));
    }
}
