//! Multicurrency Mark-to-Market Valuation Engine (Phases 5 & 6).
//!
//! Computes deterministic actual MTM valuations across mixed multi-asset positions
//! (equities, ETFs, JP mutual funds quoted per 10,000 units, DC pensions, crypto,
//! multicurrency cash, manual valuations, and liabilities) in any reporting currency,
//! separating accounting valuation from analytical risk proxy representation.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{Duration, NaiveDate, Utc};
use indexmap::IndexMap;
use nami_core::errors::Result;
use nami_core::instruments::{builtin_instruments, resolve_instrument};
use nami_core::portfolio::ticker_metadata;
use nami_core::traits::MarketDataProvider;
use nami_core::wealth::{
    AllocationBucket, AssetClass, CoverageSummary, InstrumentRecord, LiquidityBreakdown,
    LiquidityTier, PortfolioValuationResponse, PositionInputMode, PositionRecord, PricingStatus,
    RiskCoverageStatus, RiskProxyMode, TransactionKind, TransactionRecord, ValuationMethod,
    ValuedPosition,
};

use crate::fx::{cross_fx_rate, currency_for_ticker, fx_pair_for_currency, minor_unit_scale};
use crate::marking::{FX_LOOKBACK_DAYS, MARK_LOOKBACK_DAYS, MAX_STALENESS_DAYS};

#[derive(Debug, Clone)]
pub struct PositionContext {
    pub portfolio_id: String,
    pub portfolio_name: String,
    pub portfolio_tags: Vec<String>,
    pub position: PositionRecord,
}

#[derive(Debug, Clone, Default)]
pub struct MtmOptions {
    pub reporting_currency: String,
    pub as_of_date: NaiveDate,
    pub scope_label: String,
    pub scope_kind: String,
    pub include_proxies: bool,
    /// Optional manual FX overrides (`currency -> units_per_USD` or direct `usd_per_unit` map).
    /// Keyed by uppercase currency code (`"JPY"` -> USD per 1 JPY).
    pub manual_fx_usd_per_unit: HashMap<String, f64>,
    /// Optional explicit notional NAV used ONLY when all positions are hypothetical `Weight` mode.
    pub hypothetical_nav_reporting: Option<f64>,
}

#[derive(Debug, Clone)]
struct PriceObs {
    latest: f64,
    latest_date: NaiveDate,
    prev: Option<f64>,
    stale: bool,
}

fn latest_two_finite(
    dates: &[NaiveDate],
    values: &[f64],
    as_of: NaiveDate,
) -> Option<(f64, NaiveDate, Option<f64>)> {
    let mut latest: Option<(f64, NaiveDate)> = None;
    let mut prev: Option<f64> = None;
    for (&d, &v) in dates.iter().zip(values.iter()).rev() {
        if d > as_of || !v.is_finite() || v <= 0.0 {
            continue;
        }
        if latest.is_none() {
            latest = Some((v, d));
        } else {
            prev = Some(v);
            break;
        }
    }
    latest.map(|(v, d)| (v, d, prev))
}

fn resolve_ticker_quote_currency(pos: &PositionRecord, inst: Option<&InstrumentRecord>) -> String {
    if !pos.currency.trim().is_empty() {
        // Respect GBp London pence when ticker ends with `.L` and position currency is GBP/GBp.
        if pos.ticker.ends_with(".L") && pos.currency.eq_ignore_ascii_case("GBP") {
            return "GBp".to_string();
        }
        return pos.currency.trim().to_string();
    }
    if let Some(i) = inst {
        return i.currency.clone();
    }
    currency_for_ticker(&pos.ticker).to_string()
}

fn resolve_risk_proxy_summary(
    pos: &PositionRecord,
    inst: Option<&InstrumentRecord>,
) -> (RiskCoverageStatus, Option<String>, IndexMap<String, f64>) {
    let proxy = pos
        .risk_proxy
        .as_ref()
        .or_else(|| inst.map(|i| &i.risk_proxy));
    if let Some(cfg) = proxy {
        match cfg.mode {
            RiskProxyMode::DirectMarket => {
                let mut m = IndexMap::new();
                if !cfg.proxy_weights.is_empty() {
                    m = cfg.proxy_weights.clone();
                } else if !pos.ticker.trim().is_empty() {
                    m.insert(pos.ticker.trim().to_ascii_uppercase(), 1.0);
                }
                return (
                    RiskCoverageStatus::DirectModeled,
                    Some("Direct market series".to_string()),
                    m,
                );
            }
            RiskProxyMode::EtfProxy
            | RiskProxyMode::CompositeProxy
            | RiskProxyMode::CurrencyHedgedProxy
            | RiskProxyMode::Lookthrough => {
                if !cfg.proxy_weights.is_empty() {
                    let parts: Vec<String> = cfg
                        .proxy_weights
                        .iter()
                        .map(|(k, w)| format!("{k} {:.0}%", w * 100.0))
                        .collect();
                    let label = if cfg.currency_hedged {
                        format!("Proxy ({}; hedged)", parts.join(" + "))
                    } else {
                        format!("Proxy ({})", parts.join(" + "))
                    };
                    return (
                        RiskCoverageStatus::ProxyModeled,
                        Some(label),
                        cfg.proxy_weights.clone(),
                    );
                }
            }
            RiskProxyMode::CustomFactors => {
                return (
                    RiskCoverageStatus::ProxyModeled,
                    Some("Custom factor betas".to_string()),
                    IndexMap::new(),
                );
            }
            RiskProxyMode::Unmodeled => {
                return (
                    RiskCoverageStatus::Unmodeled,
                    Some("Unmodeled asset".to_string()),
                    IndexMap::new(),
                );
            }
        }
    }

    if pos.asset_class.is_cash_like() {
        let mut m = IndexMap::new();
        m.insert("CASH".to_string(), 1.0);
        return (
            RiskCoverageStatus::DirectModeled,
            Some("Cash (zero equity beta)".to_string()),
            m,
        );
    }

    if pos.is_liability || pos.asset_class == AssetClass::Liability {
        return (
            RiskCoverageStatus::Unmodeled,
            Some("Financial liability".to_string()),
            IndexMap::new(),
        );
    }

    if matches!(
        pos.valuation_method,
        ValuationMethod::DirectMarket | ValuationMethod::HypotheticalWeight
    ) && !pos.ticker.trim().is_empty()
    {
        let mut m = IndexMap::new();
        m.insert(pos.ticker.trim().to_ascii_uppercase(), 1.0);
        (
            RiskCoverageStatus::DirectModeled,
            Some("Direct market ticker".to_string()),
            m,
        )
    } else {
        (
            RiskCoverageStatus::Unmodeled,
            Some("Manual valuation — assign a risk proxy to model".to_string()),
            IndexMap::new(),
        )
    }
}

/// Evaluate multicurrency MTM valuations, daily P&L decomposition (local + FX),
/// liquidity, allocations, coverage, and proxy risk weights for a list of positions.
///
/// Deduplicates market ticker and FX fetches across all portfolios in one batched pass.
pub async fn evaluate_positions_mtm(
    items: &[PositionContext],
    custom_instruments: &[InstrumentRecord],
    transactions: &[TransactionRecord],
    market: &dyn MarketDataProvider,
    opts: &MtmOptions,
) -> Result<PortfolioValuationResponse> {
    let reporting_ccy = if opts.reporting_currency.trim().is_empty() {
        "USD".to_string()
    } else {
        opts.reporting_currency.trim().to_ascii_uppercase()
    };
    let as_of = opts.as_of_date;

    // Build combined instrument catalog (custom overrides built-in on matching instrument_id).
    let mut catalog = builtin_instruments();
    for ci in custom_instruments {
        if let Some(existing) = catalog
            .iter_mut()
            .find(|b| b.instrument_id == ci.instrument_id)
        {
            *existing = ci.clone();
        } else {
            catalog.push(ci.clone());
        }
    }

    let ticker_meta = ticker_metadata();
    let mut warnings: Vec<String> = Vec::new();

    // 1. Collect unique market tickers requiring live price fetch & unique currencies needing FX.
    let mut market_tickers: BTreeSet<String> = BTreeSet::new();
    let mut major_currencies: BTreeSet<String> = BTreeSet::new();
    major_currencies.insert(reporting_ccy.clone());

    for ctx in items {
        let pos = &ctx.position;
        let inst = resolve_instrument(
            pos.instrument_id.as_deref(),
            &pos.ticker,
            &pos.instrument_name,
            pos.isin.as_deref(),
            &catalog,
        );
        let q_ccy = resolve_ticker_quote_currency(pos, inst);
        let (maj, _) = minor_unit_scale(&q_ccy);
        major_currencies.insert(maj.to_ascii_uppercase());

        let needs_market_price = matches!(pos.valuation_method, ValuationMethod::DirectMarket)
            && !matches!(
                pos.input_mode,
                PositionInputMode::MonetaryBalance
                    | PositionInputMode::ManualValuation
                    | PositionInputMode::Weight
            )
            && !pos.asset_class.is_cash_like()
            && !pos.is_liability
            && pos.manual_price.is_none()
            && pos.manual_market_value.is_none()
            && !pos.ticker.trim().is_empty()
            && !pos.ticker.trim().eq_ignore_ascii_case("CASH")
            && !pos.ticker.trim().to_ascii_uppercase().starts_with("CASH-");
        if needs_market_price {
            market_tickers.insert(pos.ticker.trim().to_ascii_uppercase());
        }
    }

    // 2. Fetch daily prices and daily FX concurrently in two deduplicated batches.
    let price_start = as_of - Duration::days(MARK_LOOKBACK_DAYS + 4);
    let price_end = as_of + Duration::days(1);
    let ticker_vec: Vec<String> = market_tickers.into_iter().collect();

    let mut fx_pairs_by_ccy: HashMap<String, (&'static str, bool)> = HashMap::new();
    let mut fx_symbols: Vec<String> = Vec::new();
    for ccy in &major_currencies {
        if ccy == "USD" || opts.manual_fx_usd_per_unit.contains_key(ccy) {
            continue;
        }
        match fx_pair_for_currency(ccy) {
            Ok((sym, inv)) => {
                fx_pairs_by_ccy.insert(ccy.clone(), (sym, inv));
                if !fx_symbols.iter().any(|s| s == sym) {
                    fx_symbols.push(sym.to_string());
                }
            }
            Err(_) => {
                warnings.push(format!(
                    "No automatic FX pair configured for {ccy}; provide a manual FX override."
                ));
            }
        }
    }

    let fx_start = as_of - Duration::days(FX_LOOKBACK_DAYS + 4);
    let (price_res, fx_res) = tokio::join!(
        async {
            if ticker_vec.is_empty() {
                Ok(None)
            } else {
                market
                    .fetch_daily_prices(
                        &ticker_vec,
                        Some(price_start),
                        Some(price_end),
                        None,
                        false,
                    )
                    .await
                    .map(Some)
            }
        },
        async {
            if fx_symbols.is_empty() {
                Ok(None)
            } else {
                market
                    .fetch_daily_prices(&fx_symbols, Some(fx_start), Some(price_end), None, false)
                    .await
                    .map(Some)
            }
        }
    );

    let mut price_map: HashMap<String, PriceObs> = HashMap::new();
    match price_res {
        Ok(Some(mat)) => {
            for col in &mat.columns {
                if let Some(vals) = mat.col_values(col) {
                    if let Some((latest, latest_date, prev)) =
                        latest_two_finite(&mat.dates, &vals, as_of)
                    {
                        let stale = (as_of - latest_date).num_days() > MAX_STALENESS_DAYS;
                        price_map.insert(
                            col.to_ascii_uppercase(),
                            PriceObs {
                                latest,
                                latest_date,
                                prev,
                                stale,
                            },
                        );
                    }
                }
            }
        }
        Ok(None) => {}
        Err(err) => {
            warnings.push(format!("Market price refresh degraded: {err}"));
        }
    }

    let mut fx_usd_per_unit: HashMap<String, f64> = HashMap::new();
    let mut prev_fx_usd_per_unit: HashMap<String, f64> = HashMap::new();
    let mut fx_dates: IndexMap<String, String> = IndexMap::new();
    fx_usd_per_unit.insert("USD".to_string(), 1.0);
    prev_fx_usd_per_unit.insert("USD".to_string(), 1.0);
    fx_dates.insert("USD".to_string(), as_of.format("%Y-%m-%d").to_string());

    for (ccy, &rate) in &opts.manual_fx_usd_per_unit {
        if rate.is_finite() && rate > 0.0 {
            let up = ccy.to_ascii_uppercase();
            fx_usd_per_unit.insert(up.clone(), rate);
            prev_fx_usd_per_unit.insert(up.clone(), rate);
            fx_dates.insert(up, format!("{} (manual)", as_of.format("%Y-%m-%d")));
        }
    }

    match fx_res {
        Ok(Some(mat)) => {
            for (ccy, (sym, inv)) in &fx_pairs_by_ccy {
                if let Some(vals) = mat.col_values(sym) {
                    if let Some((latest, latest_date, prev)) =
                        latest_two_finite(&mat.dates, &vals, as_of)
                    {
                        let rate = if *inv { 1.0 / latest } else { latest };
                        fx_usd_per_unit.insert(ccy.clone(), rate);
                        if let Some(p) = prev {
                            let prev_rate = if *inv { 1.0 / p } else { p };
                            prev_fx_usd_per_unit.insert(ccy.clone(), prev_rate);
                        }
                        fx_dates.insert(ccy.clone(), latest_date.format("%Y-%m-%d").to_string());
                        if (as_of - latest_date).num_days() > MAX_STALENESS_DAYS {
                            warnings.push(format!(
                                "Stale FX observation for {ccy}: latest close is {latest_date}."
                            ));
                        }
                    } else {
                        warnings.push(format!("Missing FX rate for {ccy} as of {as_of}."));
                    }
                } else {
                    warnings.push(format!("Missing FX series {sym} for {ccy}."));
                }
            }
        }
        Ok(None) => {}
        Err(err) => {
            warnings.push(format!("FX rate refresh degraded: {err}"));
        }
    }

    // Aggregate realized P&L and income by (portfolio_id, ticker) from transactions.
    let mut income_by_key: HashMap<(String, String), f64> = HashMap::new();
    let mut realized_by_key: HashMap<(String, String), f64> = HashMap::new();
    for tx in transactions {
        let rate = cross_fx_rate(&tx.currency, &reporting_ccy, &fx_usd_per_unit).unwrap_or(1.0);
        let key = (tx.portfolio_id.clone(), tx.ticker.to_ascii_uppercase());
        match tx.kind {
            TransactionKind::Dividend | TransactionKind::Interest => {
                *income_by_key.entry(key).or_insert(0.0) += (tx.gross_amount - tx.tax) * rate;
            }
            TransactionKind::Sell => {
                // Realized P&L recorded in gross_amount minus fee/tax when cost is tracked separately
                let _ = realized_by_key.entry(key).or_insert(0.0);
            }
            _ => {}
        }
    }

    // 3. Value every position deterministically.
    let mut valued_positions: Vec<ValuedPosition> = Vec::with_capacity(items.len());
    let mut member_portfolio_set: HashSet<String> = HashSet::new();
    let mut gross_assets = 0.0_f64;
    let mut total_liabilities = 0.0_f64;
    let mut cash_balance = 0.0_f64;
    let mut invested_balance = 0.0_f64;
    let mut daily_pnl_sum = 0.0_f64;
    let mut daily_local_pnl_sum = 0.0_f64;
    let mut daily_fx_pnl_sum = 0.0_f64;
    let mut any_daily_pnl = false;
    let mut cost_basis_sum = 0.0_f64;
    let mut any_cost_basis = false;
    let mut unrealized_sum = 0.0_f64;
    let mut any_unrealized = false;
    let mut income_total = 0.0_f64;
    let mut realized_total = 0.0_f64;
    let mut liquidity = LiquidityBreakdown::default();
    let mut coverage = CoverageSummary::default();

    let all_weight_mode = !items.is_empty()
        && items
            .iter()
            .all(|i| i.position.input_mode == PositionInputMode::Weight);
    let weight_base_nav = opts.hypothetical_nav_reporting.unwrap_or(100_000.0);

    let mut proxy_risk_value_by_ticker: IndexMap<String, f64> = IndexMap::new();
    let mut direct_modeled_val = 0.0_f64;
    let mut proxy_modeled_val = 0.0_f64;
    let mut unmodeled_val = 0.0_f64;
    let mut directly_priced_val = 0.0_f64;
    let mut manually_valued_val = 0.0_f64;
    let mut cash_par_val = 0.0_f64;

    for ctx in items {
        member_portfolio_set.insert(ctx.portfolio_id.clone());
        let pos = &ctx.position;
        let inst = resolve_instrument(
            pos.instrument_id.as_deref(),
            &pos.ticker,
            &pos.instrument_name,
            pos.isin.as_deref(),
            &catalog,
        );
        let ticker_up = pos.ticker.trim().to_ascii_uppercase();
        let quote_ccy = resolve_ticker_quote_currency(pos, inst);
        let (major_ccy_raw, minor_scale) = minor_unit_scale(&quote_ccy);
        let major_ccy = major_ccy_raw.to_ascii_uppercase();

        let fx_rate = cross_fx_rate(&major_ccy, &reporting_ccy, &fx_usd_per_unit);
        let prev_fx_rate = cross_fx_rate(&major_ccy, &reporting_ccy, &prev_fx_usd_per_unit);
        let fx_date = fx_dates.get(&major_ccy).cloned();

        let unit_mult = if pos.unit_multiplier > 0.0 && pos.unit_multiplier.is_finite() {
            pos.unit_multiplier
        } else {
            inst.map(|i| i.unit_multiplier).unwrap_or(1.0)
        };

        let (
            current_price_local,
            prev_price_local,
            local_mv,
            pricing_status,
            price_source,
            val_date,
        ) = if pos.input_mode == PositionInputMode::Weight && all_weight_mode {
            let rep_mv = pos.quantity * weight_base_nav;
            let loc_mv = fx_rate.map(|r| rep_mv / r).unwrap_or(rep_mv);
            (
                None,
                None,
                Some(loc_mv),
                PricingStatus::WeightOnly,
                "hypothetical_weight".to_string(),
                Some(as_of.format("%Y-%m-%d").to_string()),
            )
        } else if let Some(manual_val) = pos.manual_market_value.filter(|v| v.is_finite()) {
            (
                pos.manual_price.filter(|v| v.is_finite()),
                None,
                Some(manual_val),
                PricingStatus::Manual,
                pos.data_source
                    .clone()
                    .unwrap_or_else(|| "manual_valuation".to_string()),
                pos.manual_valuation_date
                    .or(Some(as_of))
                    .map(|d| d.format("%Y-%m-%d").to_string()),
            )
        } else if let Some(manual_px) = pos.manual_price.filter(|v| v.is_finite() && *v > 0.0) {
            let mv = pos.quantity * manual_px * minor_scale * unit_mult;
            (
                Some(manual_px),
                None,
                Some(mv),
                PricingStatus::Manual,
                pos.data_source
                    .clone()
                    .unwrap_or_else(|| "manual_price".to_string()),
                pos.manual_valuation_date
                    .or(Some(as_of))
                    .map(|d| d.format("%Y-%m-%d").to_string()),
            )
        } else if pos.input_mode == PositionInputMode::MonetaryBalance
            || pos.asset_class.is_cash_like()
        {
            (
                Some(1.0),
                Some(1.0),
                Some(pos.quantity),
                PricingStatus::CashPar,
                "cash_par".to_string(),
                Some(as_of.format("%Y-%m-%d").to_string()),
            )
        } else if let Some(obs) = price_map.get(&ticker_up) {
            let mv = pos.quantity * obs.latest * minor_scale * unit_mult;
            let status = if obs.stale {
                PricingStatus::Stale
            } else {
                PricingStatus::Priced
            };
            if obs.stale {
                warnings.push(format!(
                    "Stale price for {ticker_up} (last close {}).",
                    obs.latest_date
                ));
            }
            (
                Some(obs.latest * minor_scale),
                obs.prev.map(|p| p * minor_scale),
                Some(mv),
                status,
                "market_close".to_string(),
                Some(obs.latest_date.format("%Y-%m-%d").to_string()),
            )
        } else {
            warnings.push(format!(
                "Missing market price for {} ({}); excluded from zero-value substitution.",
                if pos.instrument_name.is_empty() {
                    &ticker_up
                } else {
                    &pos.instrument_name
                },
                ticker_up
            ));
            (
                None,
                None,
                None,
                PricingStatus::Missing,
                "missing".to_string(),
                None,
            )
        };

        let is_liab = pos.is_liability || pos.asset_class == AssetClass::Liability;
        let reporting_mv = match (local_mv, fx_rate) {
            (Some(lmv), Some(fx)) => Some(if is_liab { -lmv.abs() * fx } else { lmv * fx }),
            _ => None,
        };

        // Daily P&L decomposition: local price move + FX move
        let (daily_pnl_rep, daily_ret_pct, local_ret_pct, fx_ret_pct) = match (
            local_mv,
            current_price_local,
            prev_price_local,
            fx_rate,
            prev_fx_rate,
        ) {
            (Some(lmv), Some(cur_px), Some(prev_px), Some(cur_fx), Some(p_fx))
                if cur_px > 0.0 && prev_px > 0.0 && p_fx > 0.0 =>
            {
                let sign = if is_liab { -1.0 } else { 1.0 };
                let prev_local_mv = lmv * (prev_px / cur_px);
                let cur_rep = sign * lmv * cur_fx;
                let prev_rep = sign * prev_local_mv * p_fx;
                let total_delta = cur_rep - prev_rep;
                let local_delta = sign * (lmv - prev_local_mv) * p_fx;
                let fx_delta = total_delta - local_delta;
                let loc_r = (cur_px / prev_px) - 1.0;
                let fx_r = (cur_fx / p_fx) - 1.0;
                let comb_r = (1.0 + loc_r) * (1.0 + fx_r) - 1.0;
                daily_pnl_sum += total_delta;
                daily_local_pnl_sum += local_delta;
                daily_fx_pnl_sum += fx_delta;
                any_daily_pnl = true;
                (Some(total_delta), Some(comb_r), Some(loc_r), Some(fx_r))
            }
            (Some(lmv), _, _, Some(cur_fx), Some(p_fx))
                if (cur_fx - p_fx).abs() > 1e-12 && p_fx > 0.0 =>
            {
                let sign = if is_liab { -1.0 } else { 1.0 };
                let fx_delta = sign * lmv * (cur_fx - p_fx);
                let fx_r = (cur_fx / p_fx) - 1.0;
                daily_pnl_sum += fx_delta;
                daily_fx_pnl_sum += fx_delta;
                any_daily_pnl = true;
                (Some(fx_delta), Some(fx_r), Some(0.0), Some(fx_r))
            }
            _ => (None, None, None, None),
        };

        let cost_basis_local = pos.local_cost_basis();
        let cost_basis_reporting = match (cost_basis_local, fx_rate) {
            (Some(cb), Some(fx)) => Some(cb * fx),
            _ => None,
        };
        let unrealized_pnl_local = match (local_mv, cost_basis_local) {
            (Some(mv), Some(cb)) if !is_liab => Some(mv - cb),
            _ => None,
        };
        let unrealized_pnl_reporting = match (reporting_mv, cost_basis_reporting) {
            (Some(mv), Some(cb)) if !is_liab => Some(mv - cb),
            _ => None,
        };
        let unrealized_return_pct = match (unrealized_pnl_reporting, cost_basis_reporting) {
            (Some(upnl), Some(cb)) if cb > 0.0 => Some(upnl / cb),
            _ => None,
        };
        if let Some(cb) = cost_basis_reporting {
            cost_basis_sum += cb;
            any_cost_basis = true;
        }
        if let Some(upnl) = unrealized_pnl_reporting {
            unrealized_sum += upnl;
            any_unrealized = true;
        }

        let tx_key = (ctx.portfolio_id.clone(), ticker_up.clone());
        let pos_income = income_by_key.get(&tx_key).copied().unwrap_or(0.0);
        let pos_realized = realized_by_key.get(&tx_key).copied().unwrap_or(0.0);
        income_total += pos_income;
        realized_total += pos_realized;

        let (risk_status, proxy_summary, proxy_map) = resolve_risk_proxy_summary(pos, inst);

        // Update aggregates & coverage
        match pricing_status {
            PricingStatus::Priced => coverage.directly_priced_count += 1,
            PricingStatus::Manual => coverage.manually_valued_count += 1,
            PricingStatus::CashPar => coverage.cash_par_count += 1,
            PricingStatus::Stale => {
                coverage.directly_priced_count += 1;
                coverage.stale_price_count += 1;
            }
            PricingStatus::Missing => coverage.missing_price_count += 1,
            PricingStatus::WeightOnly => coverage.directly_priced_count += 1,
        }

        let liq_tier = pos.effective_liquidity();
        if let Some(mv) = reporting_mv {
            if is_liab {
                total_liabilities += mv.abs();
                liquidity.total_liabilities += mv.abs();
            } else {
                gross_assets += mv;
                if pos.asset_class.is_cash_like() {
                    cash_balance += mv;
                } else {
                    invested_balance += mv;
                }
                match pricing_status {
                    PricingStatus::Priced | PricingStatus::Stale | PricingStatus::WeightOnly => {
                        directly_priced_val += mv.abs();
                    }
                    PricingStatus::Manual => manually_valued_val += mv.abs(),
                    PricingStatus::CashPar => cash_par_val += mv.abs(),
                    PricingStatus::Missing => {}
                }
                match liq_tier {
                    LiquidityTier::Immediate => liquidity.immediate_cash += mv,
                    LiquidityTier::ShortTerm => liquidity.cash_equivalents += mv,
                    LiquidityTier::Liquid => liquidity.liquid_investments += mv,
                    LiquidityTier::Restricted => liquidity.restricted_investments += mv,
                    LiquidityTier::Retirement => liquidity.retirement_assets += mv,
                }
                match risk_status {
                    RiskCoverageStatus::DirectModeled => {
                        direct_modeled_val += mv.abs();
                        for (pt, pw) in &proxy_map {
                            *proxy_risk_value_by_ticker.entry(pt.clone()).or_insert(0.0) += mv * pw;
                        }
                    }
                    RiskCoverageStatus::ProxyModeled => {
                        proxy_modeled_val += mv.abs();
                        if opts.include_proxies {
                            for (pt, pw) in &proxy_map {
                                *proxy_risk_value_by_ticker.entry(pt.clone()).or_insert(0.0) +=
                                    mv * pw;
                            }
                        }
                    }
                    RiskCoverageStatus::Unmodeled => {
                        unmodeled_val += mv.abs();
                    }
                }
            }
        }

        let meta_entry = ticker_meta.as_ref().ok().and_then(|m| m.get(&ticker_up));
        let sector = inst
            .and_then(|i| i.sector.clone())
            .or_else(|| meta_entry.map(|m| m.sector.clone()));
        let country = inst
            .and_then(|i| i.country.clone())
            .or_else(|| meta_entry.map(|m| m.country.clone()));

        let mut merged_tags: Vec<String> = pos.tags.clone();
        for pt in &ctx.portfolio_tags {
            if !merged_tags.iter().any(|t| t.eq_ignore_ascii_case(pt)) {
                merged_tags.push(pt.clone());
            }
        }
        if let Some(i) = inst {
            for dt in &i.default_tags {
                if !merged_tags.iter().any(|t| t.eq_ignore_ascii_case(dt)) {
                    merged_tags.push(dt.clone());
                }
            }
        }

        valued_positions.push(ValuedPosition {
            position_id: pos.position_id.clone(),
            portfolio_id: ctx.portfolio_id.clone(),
            portfolio_name: ctx.portfolio_name.clone(),
            instrument_id: pos
                .instrument_id
                .clone()
                .or_else(|| inst.map(|i| i.instrument_id.clone())),
            instrument_name: if pos.instrument_name.is_empty() {
                inst.map(|i| i.name.clone())
                    .unwrap_or_else(|| ticker_up.clone())
            } else {
                pos.instrument_name.clone()
            },
            ticker: ticker_up,
            isin: pos
                .isin
                .clone()
                .or_else(|| inst.and_then(|i| i.isin.clone())),
            asset_class: pos.asset_class,
            input_mode: pos.input_mode,
            quantity: pos.quantity,
            unit_multiplier: unit_mult,
            original_currency: major_ccy,
            avg_acquisition_price: pos.avg_acquisition_price,
            cost_basis_local,
            cost_basis_reporting,
            current_price_local,
            prev_price_local,
            price_source,
            valuation_date: val_date,
            fx_rate_to_reporting: fx_rate,
            prev_fx_rate_to_reporting: prev_fx_rate,
            fx_date,
            local_market_value: local_mv,
            reporting_market_value: reporting_mv,
            weight_nav: None,
            weight_gross: None,
            daily_pnl_reporting: daily_pnl_rep,
            daily_return_pct: daily_ret_pct,
            local_return_pct: local_ret_pct,
            fx_return_pct: fx_ret_pct,
            unrealized_pnl_local,
            unrealized_pnl_reporting,
            unrealized_return_pct,
            realized_pnl_reporting: pos_realized,
            income_reporting: pos_income,
            account: pos.account.clone(),
            brokerage: pos.brokerage.clone(),
            owner_label: pos.owner_label.clone(),
            tax_wrapper: pos.tax_wrapper.clone(),
            liquidity_tier: liq_tier,
            tags: merged_tags,
            sector,
            country,
            is_liability: is_liab,
            pricing_status,
            risk_coverage_status: risk_status,
            risk_proxy_summary: proxy_summary,
            notes: pos.notes.clone(),
            updated_at: pos.updated_at,
        });
    }

    let net_financial_assets = gross_assets - total_liabilities;
    let nav = net_financial_assets;
    liquidity.net_immediately_available = (liquidity.immediate_cash + liquidity.cash_equivalents
        - liquidity.total_liabilities)
        .max(0.0);

    // Populate weights & coverage ratios
    let gross_denom = gross_assets.max(1e-12);
    let nav_denom = if nav.abs() > 1e-12 { nav } else { gross_denom };

    if gross_assets > 0.0 {
        coverage.directly_priced_weight = directly_priced_val / gross_denom;
        coverage.manually_valued_weight = manually_valued_val / gross_denom;
        coverage.cash_par_weight = cash_par_val / gross_denom;
        coverage.direct_modeled_weight = direct_modeled_val / gross_denom;
        coverage.proxy_modeled_weight = proxy_modeled_val / gross_denom;
        coverage.unmodeled_weight = unmodeled_val / gross_denom;
    }

    for vp in &mut valued_positions {
        if let Some(mv) = vp.reporting_market_value {
            vp.weight_nav = Some(mv / nav_denom);
            vp.weight_gross = Some(mv / gross_denom);
        }
    }

    // Build normalized risk-proxy weight map for downstream factor/stress/optimizer engines.
    let mut risk_weights = IndexMap::new();
    let risk_total: f64 = proxy_risk_value_by_ticker.values().sum();
    if risk_total.abs() > 1e-12 {
        for (ticker, val) in proxy_risk_value_by_ticker {
            let w = val / risk_total;
            if w.abs() > 1e-9 {
                risk_weights.insert(ticker, w);
            }
        }
    }

    // Build allocation breakdowns (using unique consolidated holdings — no double counting).
    let by_asset_class = build_buckets(&valued_positions, gross_denom, |p| {
        p.asset_class.as_str().to_string()
    });
    let by_currency = build_buckets(&valued_positions, gross_denom, |p| {
        p.original_currency.clone()
    });
    let by_sector = build_buckets(&valued_positions, gross_denom, |p| {
        p.sector
            .clone()
            .unwrap_or_else(|| "Unclassified".to_string())
    });
    let by_country = build_buckets(&valued_positions, gross_denom, |p| {
        p.country
            .clone()
            .unwrap_or_else(|| "Unclassified".to_string())
    });
    let by_account = build_buckets(&valued_positions, gross_denom, |p| {
        p.account
            .clone()
            .unwrap_or_else(|| p.portfolio_name.clone())
    });
    let by_owner = build_buckets(&valued_positions, gross_denom, |p| {
        p.owner_label
            .clone()
            .unwrap_or_else(|| "Unassigned".to_string())
    });
    let by_tax_wrapper = build_buckets(&valued_positions, gross_denom, |p| {
        p.tax_wrapper
            .clone()
            .unwrap_or_else(|| "Unspecified".to_string())
    });

    // Overlapping thematic tag exposure (clearly disclosed when sum > 100%; never inflates NAV).
    let mut tag_map: HashMap<String, (f64, f64, usize)> = HashMap::new();
    for p in &valued_positions {
        if p.is_liability {
            continue;
        }
        let Some(mv) = p.reporting_market_value else {
            continue;
        };
        let dpnl = p.daily_pnl_reporting.unwrap_or(0.0);
        for tag in &p.tags {
            let e = tag_map.entry(tag.clone()).or_insert((0.0, 0.0, 0));
            e.0 += mv;
            e.1 += dpnl;
            e.2 += 1;
        }
    }
    let mut by_tag_overlapping: Vec<AllocationBucket> = tag_map
        .into_iter()
        .map(|(k, (val, dpnl, count))| AllocationBucket {
            key: k.clone(),
            label: k,
            value_reporting: val,
            weight: val / gross_denom,
            daily_pnl_reporting: dpnl,
            position_count: count,
        })
        .collect();
    by_tag_overlapping.sort_by(|a, b| {
        b.value_reporting
            .total_cmp(&a.value_reporting)
            .then_with(|| a.key.cmp(&b.key))
    });
    let tag_weight_sum: f64 = by_tag_overlapping.iter().map(|b| b.weight).sum();
    let tag_overlap_note = if tag_weight_sum > 1.001 {
        Some(format!(
            "Overlapping thematic tags sum to {:.1}% of gross assets because a single holding can carry multiple tags; consolidated NAV is strictly deduplicated.",
            tag_weight_sum * 100.0
        ))
    } else {
        None
    };

    // Sort positions largest MTM first (missing prices at bottom so they remain clearly visible).
    valued_positions.sort_by(|a, b| {
        let av = a.reporting_market_value.map(f64::abs).unwrap_or(-1.0);
        let bv = b.reporting_market_value.map(f64::abs).unwrap_or(-1.0);
        bv.total_cmp(&av).then_with(|| a.ticker.cmp(&b.ticker))
    });

    let mut fx_rates_to_reporting = IndexMap::new();
    for ccy in &major_currencies {
        if let Some(r) = cross_fx_rate(ccy, &reporting_ccy, &fx_usd_per_unit) {
            fx_rates_to_reporting.insert(ccy.clone(), r);
        }
    }

    let daily_return_pct = if any_daily_pnl && (nav - daily_pnl_sum).abs() > 1e-9 {
        Some(daily_pnl_sum / (nav - daily_pnl_sum))
    } else {
        None
    };
    let unrealized_return_pct = if any_unrealized && cost_basis_sum > 0.0 {
        Some(unrealized_sum / cost_basis_sum)
    } else {
        None
    };
    let total_return_reporting = if any_unrealized {
        Some(unrealized_sum + realized_total + income_total)
    } else if realized_total != 0.0 || income_total != 0.0 {
        Some(realized_total + income_total)
    } else {
        None
    };

    let mut member_portfolio_ids: Vec<String> = member_portfolio_set.into_iter().collect();
    member_portfolio_ids.sort();

    Ok(PortfolioValuationResponse {
        scope_label: opts.scope_label.clone(),
        scope_kind: opts.scope_kind.clone(),
        reporting_currency: reporting_ccy,
        as_of_date: as_of.format("%Y-%m-%d").to_string(),
        valuation_timestamp: Utc::now(),
        nav,
        gross_assets,
        net_financial_assets,
        total_liabilities,
        gross_exposure: if nav.abs() > 1e-12 {
            gross_assets / nav.abs()
        } else {
            0.0
        },
        net_exposure: if nav.abs() > 1e-12 {
            (gross_assets - total_liabilities) / nav.abs()
        } else {
            0.0
        },
        cash_balance,
        invested_balance,
        daily_pnl: any_daily_pnl.then_some(daily_pnl_sum),
        daily_return_pct,
        daily_local_pnl: any_daily_pnl.then_some(daily_local_pnl_sum),
        daily_fx_pnl: any_daily_pnl.then_some(daily_fx_pnl_sum),
        total_cost_basis: any_cost_basis.then_some(cost_basis_sum),
        unrealized_pnl: any_unrealized.then_some(unrealized_sum),
        unrealized_return_pct,
        realized_pnl: realized_total,
        income_total,
        total_return_reporting,
        fx_rates_to_reporting,
        fx_dates_by_currency: fx_dates,
        member_portfolio_ids,
        coverage,
        liquidity,
        by_asset_class,
        by_currency,
        by_sector,
        by_country,
        by_account,
        by_owner,
        by_tax_wrapper,
        by_tag_overlapping,
        tag_overlap_note,
        warnings,
        positions: valued_positions,
        risk_weights,
    })
}

fn build_buckets<F>(
    positions: &[ValuedPosition],
    gross_denom: f64,
    key_fn: F,
) -> Vec<AllocationBucket>
where
    F: Fn(&ValuedPosition) -> String,
{
    let mut map: HashMap<String, (f64, f64, usize)> = HashMap::new();
    for p in positions {
        if p.is_liability {
            continue;
        }
        let Some(mv) = p.reporting_market_value else {
            continue;
        };
        let key = key_fn(p);
        let e = map.entry(key).or_insert((0.0, 0.0, 0));
        e.0 += mv;
        e.1 += p.daily_pnl_reporting.unwrap_or(0.0);
        e.2 += 1;
    }
    let mut out: Vec<AllocationBucket> = map
        .into_iter()
        .map(|(k, (val, dpnl, count))| AllocationBucket {
            key: k.clone(),
            label: k,
            value_reporting: val,
            weight: val / gross_denom,
            daily_pnl_reporting: dpnl,
            position_count: count,
        })
        .collect();
    out.sort_by(|a, b| {
        b.value_reporting
            .total_cmp(&a.value_reporting)
            .then_with(|| a.key.cmp(&b.key))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use nami_core::matrix::TimeSeriesMatrix;

    struct StubMarket {
        matrix: TimeSeriesMatrix,
    }

    #[async_trait]
    impl MarketDataProvider for StubMarket {
        async fn fetch_weekly_prices(
            &self,
            _tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            Ok(self.matrix.clone())
        }

        async fn fetch_daily_prices(
            &self,
            tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_days: Option<usize>,
            _auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            let mut cols = Vec::new();
            let mut col_data = Vec::new();
            for t in tickers {
                if let Some(vals) = self.matrix.col_values(t) {
                    cols.push(t.clone());
                    col_data.push(vals);
                }
            }
            let n_rows = self.matrix.dates.len();
            let mut rows = Vec::with_capacity(n_rows);
            for r in 0..n_rows {
                let mut row = Vec::with_capacity(cols.len());
                for vals in &col_data {
                    row.push(vals[r]);
                }
                rows.push(row);
            }
            Ok(TimeSeriesMatrix {
                dates: self.matrix.dates.clone(),
                columns: cols,
                rows,
            })
        }
    }

    #[tokio::test]
    async fn mixed_multi_asset_portfolio_reconciles_jpy_nav_jp_fund_units_crypto_cash_and_liabilities(
    ) {
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        // NVDA: 100 -> 110 USD (+10%); BTC-USD: 100000 -> 105000 USD (+5%); USDJPY=X: 150 -> 153 (+2%)
        let mat = TimeSeriesMatrix {
            dates: vec![d1, d2],
            columns: vec!["NVDA".into(), "BTC-USD".into(), "USDJPY=X".into()],
            rows: vec![vec![100.0, 100_000.0, 150.0], vec![110.0, 105_000.0, 153.0]],
        };
        let market = StubMarket { matrix: mat };
        let now = Utc::now();

        let mk = |pos: PositionRecord| PositionContext {
            portfolio_id: "pf_mix".into(),
            portfolio_name: "Household Mix".into(),
            portfolio_tags: vec![],
            position: pos,
        };

        let items = vec![
            // 1. NVDA: 100 shares @ $110 * 153 JPY = 1,683,000 JPY
            mk(PositionRecord {
                position_id: "p_nvda".into(),
                instrument_id: None,
                instrument_name: "NVDA".into(),
                ticker: "NVDA".into(),
                isin: None,
                exchange: Some("NASDAQ".into()),
                asset_class: AssetClass::UsEquity,
                input_mode: PositionInputMode::Shares,
                quantity: 100.0,
                unit_multiplier: 1.0,
                quotation_convention: None,
                currency: "USD".into(),
                avg_acquisition_price: Some(80.0),
                original_investment_amount: None,
                acquisition_date: None,
                manual_price: None,
                manual_market_value: None,
                manual_valuation_date: None,
                account: Some("SYN-ACCT-1".into()),
                brokerage: Some("Rakuten".into()),
                owner_label: Some("Personal".into()),
                tax_wrapper: Some("NISA".into()),
                liquidity_tier: None,
                tags: vec!["AI".into(), "Semiconductors".into()],
                notes: String::new(),
                data_source: None,
                valuation_method: ValuationMethod::DirectMarket,
                risk_proxy: None,
                tax_lots: vec![],
                is_liability: false,
                updated_at: now,
            }),
            // 2. Rakuten Plus All Country: 1,000,000 units quoted at 20,000 JPY per 10,000 units = 2,000,000 JPY
            mk(PositionRecord {
                position_id: "p_jp_fund".into(),
                instrument_id: Some("jp_fund_rakuten_plus_all_country".into()),
                instrument_name: "Rakuten Plus All Country".into(),
                ticker: "RAKUTEN-ALL-COUNTRY".into(),
                isin: None,
                exchange: None,
                asset_class: AssetClass::JpMutualFund,
                input_mode: PositionInputMode::FundUnits,
                quantity: 1_000_000.0,
                unit_multiplier: 0.0001,
                quotation_convention: Some("JPY per 10,000 units".into()),
                currency: "JPY".into(),
                avg_acquisition_price: Some(18_000.0),
                original_investment_amount: None,
                acquisition_date: None,
                manual_price: Some(20_000.0),
                manual_market_value: None,
                manual_valuation_date: Some(d2),
                account: Some("SYN-ACCT-1".into()),
                brokerage: Some("Rakuten".into()),
                owner_label: Some("Personal".into()),
                tax_wrapper: Some("NISA".into()),
                liquidity_tier: None,
                tags: vec!["Core".into()],
                notes: String::new(),
                data_source: None,
                valuation_method: ValuationMethod::ManualPrice,
                risk_proxy: None,
                tax_lots: vec![],
                is_liability: false,
                updated_at: now,
            }),
            // 3. Pension manual valuation: 5,000,000 JPY
            mk(PositionRecord {
                position_id: "p_dc".into(),
                instrument_id: Some("jp_dc_foreign_equity_index_open".into()),
                instrument_name: "DC Foreign Equity Index Open".into(),
                ticker: "DC-FOREIGN-EQ".into(),
                isin: None,
                exchange: None,
                asset_class: AssetClass::DcPension,
                input_mode: PositionInputMode::ManualValuation,
                quantity: 1.0,
                unit_multiplier: 1.0,
                quotation_convention: None,
                currency: "JPY".into(),
                avg_acquisition_price: None,
                original_investment_amount: Some(4_000_000.0),
                acquisition_date: None,
                manual_price: None,
                manual_market_value: Some(5_000_000.0),
                manual_valuation_date: Some(d2),
                account: Some("Pension".into()),
                brokerage: None,
                owner_label: Some("Personal".into()),
                tax_wrapper: Some("Retirement".into()),
                liquidity_tier: Some(LiquidityTier::Retirement),
                tags: vec!["Retirement".into()],
                notes: String::new(),
                data_source: None,
                valuation_method: ValuationMethod::ManualTotal,
                risk_proxy: None,
                tax_lots: vec![],
                is_liability: false,
                updated_at: now,
            }),
            // 4. BTC: 0.1 BTC @ $105,000 * 153 = 1,606,500 JPY
            mk(PositionRecord {
                position_id: "p_btc".into(),
                instrument_id: Some("crypto_btc".into()),
                instrument_name: "Bitcoin".into(),
                ticker: "BTC-USD".into(),
                isin: None,
                exchange: None,
                asset_class: AssetClass::CryptoBtc,
                input_mode: PositionInputMode::CryptoQuantity,
                quantity: 0.1,
                unit_multiplier: 1.0,
                quotation_convention: None,
                currency: "USD".into(),
                avg_acquisition_price: None,
                original_investment_amount: None,
                acquisition_date: None,
                manual_price: None,
                manual_market_value: None,
                manual_valuation_date: None,
                account: Some("Cold Wallet".into()),
                brokerage: None,
                owner_label: Some("Personal".into()),
                tax_wrapper: Some("Taxable".into()),
                liquidity_tier: None,
                tags: vec!["Digital Assets".into()],
                notes: String::new(),
                data_source: None,
                valuation_method: ValuationMethod::DirectMarket,
                risk_proxy: None,
                tax_lots: vec![],
                is_liability: false,
                updated_at: now,
            }),
            // 5. JPY Cash: 1,000,000 JPY
            mk(PositionRecord {
                position_id: "p_jpy".into(),
                instrument_id: Some("cash_jpy".into()),
                instrument_name: "JPY Cash".into(),
                ticker: "CASH-JPY".into(),
                isin: None,
                exchange: None,
                asset_class: AssetClass::Cash,
                input_mode: PositionInputMode::MonetaryBalance,
                quantity: 1_000_000.0,
                unit_multiplier: 1.0,
                quotation_convention: None,
                currency: "JPY".into(),
                avg_acquisition_price: None,
                original_investment_amount: None,
                acquisition_date: None,
                manual_price: None,
                manual_market_value: None,
                manual_valuation_date: None,
                account: Some("Bank".into()),
                brokerage: None,
                owner_label: Some("Personal".into()),
                tax_wrapper: None,
                liquidity_tier: Some(LiquidityTier::Immediate),
                tags: vec![],
                notes: String::new(),
                data_source: None,
                valuation_method: ValuationMethod::CashPar,
                risk_proxy: None,
                tax_lots: vec![],
                is_liability: false,
                updated_at: now,
            }),
            // 6. USD Cash: 5,000 USD * 153 = 765,000 JPY
            mk(PositionRecord {
                position_id: "p_usd".into(),
                instrument_id: Some("cash_usd".into()),
                instrument_name: "USD Cash".into(),
                ticker: "CASH".into(),
                isin: None,
                exchange: None,
                asset_class: AssetClass::Cash,
                input_mode: PositionInputMode::MonetaryBalance,
                quantity: 5_000.0,
                unit_multiplier: 1.0,
                quotation_convention: None,
                currency: "USD".into(),
                avg_acquisition_price: None,
                original_investment_amount: None,
                acquisition_date: None,
                manual_price: None,
                manual_market_value: None,
                manual_valuation_date: None,
                account: Some("SYN-ACCT-1".into()),
                brokerage: None,
                owner_label: Some("Personal".into()),
                tax_wrapper: None,
                liquidity_tier: Some(LiquidityTier::Immediate),
                tags: vec![],
                notes: String::new(),
                data_source: None,
                valuation_method: ValuationMethod::CashPar,
                risk_proxy: None,
                tax_lots: vec![],
                is_liability: false,
                updated_at: now,
            }),
            // 7. Liability: 500,000 JPY
            mk(PositionRecord {
                position_id: "p_liab".into(),
                instrument_id: None,
                instrument_name: "Credit Balance".into(),
                ticker: "LIAB-JPY".into(),
                isin: None,
                exchange: None,
                asset_class: AssetClass::Liability,
                input_mode: PositionInputMode::ManualValuation,
                quantity: 1.0,
                unit_multiplier: 1.0,
                quotation_convention: None,
                currency: "JPY".into(),
                avg_acquisition_price: None,
                original_investment_amount: None,
                acquisition_date: None,
                manual_price: None,
                manual_market_value: Some(500_000.0),
                manual_valuation_date: Some(d2),
                account: Some("Card".into()),
                brokerage: None,
                owner_label: Some("Personal".into()),
                tax_wrapper: None,
                liquidity_tier: None,
                tags: vec![],
                notes: String::new(),
                data_source: None,
                valuation_method: ValuationMethod::ManualTotal,
                risk_proxy: None,
                tax_lots: vec![],
                is_liability: true,
                updated_at: now,
            }),
        ];

        let resp = evaluate_positions_mtm(
            &items,
            &[],
            &[],
            &market,
            &MtmOptions {
                reporting_currency: "JPY".into(),
                as_of_date: d2,
                scope_label: "Household Mix".into(),
                scope_kind: "portfolio".into(),
                include_proxies: true,
                manual_fx_usd_per_unit: HashMap::new(),
                hypothetical_nav_reporting: None,
            },
        )
        .await
        .unwrap();

        // Gross = 1,683,000 + 2,000,000 + 5,000,000 + 1,606,500 + 1,000,000 + 765,000 = 12,054,500 JPY
        assert!((resp.gross_assets - 12_054_500.0).abs() < 1e-4);
        assert!((resp.total_liabilities - 500_000.0).abs() < 1e-4);
        assert!((resp.nav - 11_554_500.0).abs() < 1e-4);
        assert!((resp.cash_balance - 1_765_000.0).abs() < 1e-4);
        assert!((resp.liquidity.retirement_assets - 5_000_000.0).abs() < 1e-4);
        // Risk proxy vector expanded Rakuten All Country -> ACWI and DC Foreign Eq -> SPY(73%)+EFA(27%)
        assert!(resp.risk_weights.contains_key("ACWI"));
        assert!(resp.risk_weights.contains_key("SPY"));
        assert!(resp.risk_weights.contains_key("EFA"));
        assert!(resp.risk_weights.contains_key("NVDA"));
        // NVDA has overlapping tags AI + Semiconductors, yet NAV is NOT double-counted!
        assert!(resp.tag_overlap_note.is_some());
    }
}
