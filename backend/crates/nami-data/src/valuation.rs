//! Multicurrency Mark-to-Market Valuation Engine (Phases 5 & 6).
//!
//! Computes deterministic actual MTM valuations across mixed multi-asset positions
//! (equities, ETFs, JP mutual funds quoted per 10,000 units, DC pensions, crypto,
//! multicurrency cash, manual valuations, and liabilities) in any reporting currency,
//! separating accounting valuation from analytical risk proxy representation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{Duration, NaiveDate, Utc};
use indexmap::IndexMap;
use nami_core::errors::Result;
use nami_core::instruments::{
    builtin_instruments, lookup_verified_classification, resolve_instrument,
};
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::portfolio::ticker_metadata;
use nami_core::traits::{MarketDataProvider, SplitEvent};
use nami_core::wealth::{
    detect_legacy_fx_cash_workaround, is_operational_metadata_tag, split_normalized_tags,
    AggregationConflict, AllocationBucket, AssetClass, CoverageSummary, InstrumentRecord,
    LegacyReclassificationProposal, LiquidityBreakdown, LiquidityTier, PortfolioValuationResponse,
    PositionInputMode, PositionRecord, PricingStatus, RiskCoverageStatus, RiskProxyMode,
    RunManifest, StaleOrMissingMarkNote, TransactionKind, TransactionRecord, ValuationMethod,
    ValuedPosition,
};
use sha2::{Digest, Sha256};

use crate::fx::{
    cross_fx_rate, currency_for_ticker, fx_pair_for_currency, minor_unit_scale, quote_unit,
};
use crate::marking::{FX_LOOKBACK_DAYS, MARK_LOOKBACK_DAYS, MAX_STALENESS_DAYS};
use crate::splits::describe_split;

#[derive(Debug, Clone)]
pub struct PositionContext {
    pub portfolio_id: String,
    pub portfolio_name: String,
    pub portfolio_tags: Vec<String>,
    pub position: PositionRecord,
    pub lineage_note: Option<String>,
    /// Date the quantity was written down, when nothing says which share basis it uses: a split
    /// after it raises a warning. `None` when the units are known to be today's shares.
    pub units_recorded_on: Option<NaiveDate>,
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
    /// Optional caller-requested `as_of_date` prior to weekend/holiday resolution (`None` = default live).
    pub requested_as_of_date: Option<NaiveDate>,
    /// Explicit holdings basis label (`"current_units_live"`, `"current_units_revalued_historically"`,
    /// `"historical_snapshot_holdings"`, or `"hypothetical_weights"`).
    pub holdings_basis: Option<String>,
    /// Optional holdings snapshot identifier when valuing a saved snapshot rather than live units.
    pub holdings_snapshot_id: Option<String>,
    /// Optional date of the underlying holdings snapshot.
    pub holdings_as_of_date: Option<String>,
    /// Optional curated factor snapshot date if available in the active runtime.
    pub curated_snapshot_as_of: Option<String>,
    /// True when ambiguous legacy overlaps were detected during selector aggregation.
    pub valuation_unresolved: bool,
    /// Structured overlap conflicts surfaced during selector resolution.
    pub aggregation_conflicts: Vec<AggregationConflict>,
}

fn market_lookup_ticker(pos: &PositionRecord, inst: Option<&InstrumentRecord>) -> String {
    if let Some(i) = inst {
        let it = i.ticker.trim().to_ascii_uppercase();
        if !it.is_empty()
            && matches!(
                i.asset_class,
                AssetClass::CryptoBtc
                    | AssetClass::CryptoEth
                    | AssetClass::CryptoLst
                    | AssetClass::CryptoOther
                    | AssetClass::UsEquity
                    | AssetClass::JpEquity
                    | AssetClass::SgEquity
                    | AssetClass::HkEquity
                    | AssetClass::Etf
            )
        {
            return it;
        }
    }
    pos.ticker.trim().to_ascii_uppercase()
}

fn effective_unit_multiplier(pos: &PositionRecord, inst: Option<&InstrumentRecord>) -> f64 {
    if let Some(i) = inst {
        if (pos.unit_multiplier - 1.0).abs() < 1e-12
            && (i.unit_multiplier - 1.0).abs() > 1e-12
            && i.unit_multiplier > 0.0
            && i.unit_multiplier.is_finite()
        {
            return i.unit_multiplier;
        }
        if pos.unit_multiplier > 0.0 && pos.unit_multiplier.is_finite() {
            return pos.unit_multiplier;
        }
        if i.unit_multiplier > 0.0 && i.unit_multiplier.is_finite() {
            return i.unit_multiplier;
        }
    }
    if pos.unit_multiplier > 0.0 && pos.unit_multiplier.is_finite() {
        pos.unit_multiplier
    } else {
        1.0
    }
}

fn is_ring_fenced_wrapper(pos: &PositionRecord, liq_tier: LiquidityTier) -> bool {
    if matches!(
        liq_tier,
        LiquidityTier::Restricted | LiquidityTier::Retirement
    ) {
        return true;
    }
    pos.tax_wrapper.as_deref().is_some_and(|w| {
        let low = w.trim().to_ascii_lowercase();
        low.contains("nisa")
            || low.contains("retire")
            || low.contains("pension")
            || low.contains("ideco")
            || low.contains("dc")
            || low.contains("cpf")
            || low.contains("srs")
    })
}

/// True when the position is a share count priced from the market feed, so its value depends on
/// both the quote currency and the share basis of the close.
pub(crate) fn needs_market_price(pos: &PositionRecord) -> bool {
    let ticker = pos.ticker.trim();
    matches!(pos.valuation_method, ValuationMethod::DirectMarket)
        && !matches!(
            pos.input_mode,
            PositionInputMode::MonetaryBalance
                | PositionInputMode::ManualValuation
                | PositionInputMode::Weight
        )
        && !pos.asset_class.is_cash_like()
        && !pos.is_liability
        && pos.asset_class != AssetClass::Liability
        && pos.manual_price.is_none()
        && pos.manual_market_value.is_none()
        && !ticker.is_empty()
        && !ticker.eq_ignore_ascii_case("CASH")
        && !ticker.to_ascii_uppercase().starts_with("CASH-")
}

#[derive(Debug, Clone)]
struct PriceObs {
    latest: f64,
    latest_date: NaiveDate,
    prev: Option<f64>,
    stale: bool,
}

/// Latest usable observation on or before `as_of`, its date, and the one the day's change is
/// measured from. With no observation on `as_of` itself (the listing exchange was closed)
/// nothing moved that day, so the latest value is its own base; using the one before would
/// report the previous session's change again.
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
            if d < as_of {
                prev = Some(v);
                break;
            }
        } else {
            prev = Some(v);
            break;
        }
    }
    latest.map(|(v, d)| (v, d, prev))
}

/// Currency the position is kept in. The unit of its market close is the provider's to say.
fn position_currency_unit(pos: &PositionRecord, inst: Option<&InstrumentRecord>) -> String {
    if !pos.currency.trim().is_empty() {
        return pos.currency.trim().to_string();
    }
    if let Some(i) = inst {
        return i.currency.clone();
    }
    currency_for_ticker(&pos.ticker).to_string()
}

/// Minor unit a typed manual price is read in: the position's own if that is one, else the
/// quote unit when it is a fraction of the position's currency (pence for a GBP holding).
fn manual_price_unit(position_unit: &str, quote_unit: Option<&str>) -> Option<String> {
    let is_minor = |unit: &str| minor_unit_scale(unit).1 != 1.0;
    if is_minor(position_unit) {
        return Some(position_unit.to_string());
    }
    quote_unit
        .filter(|q| is_minor(q) && minor_unit_scale(q).0.eq_ignore_ascii_case(position_unit))
        .map(str::to_string)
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
    let mut manual_quote_tickers: BTreeSet<String> = BTreeSet::new();
    let mut recorded_units: BTreeMap<String, NaiveDate> = BTreeMap::new();
    let mut major_currencies: BTreeSet<String> = BTreeSet::new();
    major_currencies.insert(reporting_ccy.clone());
    major_currencies.insert("USD".to_string());
    for tx in transactions {
        major_currencies.insert(minor_unit_scale(&tx.currency).0.trim().to_ascii_uppercase());
    }

    for ctx in items {
        let pos = &ctx.position;
        let inst = resolve_instrument(
            pos.instrument_id.as_deref(),
            &pos.ticker,
            &pos.instrument_name,
            pos.isin.as_deref(),
            &catalog,
        );
        let pos_unit = position_currency_unit(pos, inst);
        major_currencies.insert(minor_unit_scale(&pos_unit).0.to_ascii_uppercase());

        let lookup_tk = market_lookup_ticker(pos, inst);
        if needs_market_price(pos) {
            if let Some(recorded) = ctx.units_recorded_on {
                recorded_units
                    .entry(lookup_tk.clone())
                    .and_modify(|d| *d = recorded.min(*d))
                    .or_insert(recorded);
            }
            market_tickers.insert(lookup_tk);
        } else if pos.manual_price.is_some()
            && minor_unit_scale(currency_for_ticker(&lookup_tk)).1 != 1.0
        {
            manual_quote_tickers.insert(lookup_tk);
        }
    }

    // 2. Fetch daily prices and daily FX concurrently in two deduplicated batches.
    let price_start = as_of - Duration::days(MARK_LOOKBACK_DAYS + 4);
    let price_end = as_of + Duration::days(1);
    let ticker_vec: Vec<String> = market_tickers.into_iter().collect();

    let mut fx_pairs_by_ccy: HashMap<String, (&'static str, bool)> = HashMap::new();
    let mut add_fx_pairs = |majors: &BTreeSet<String>, warnings: &mut Vec<String>| {
        let mut symbols: Vec<String> = Vec::new();
        for ccy in majors {
            if ccy == "USD" || opts.manual_fx_usd_per_unit.contains_key(ccy) {
                continue;
            }
            match fx_pair_for_currency(ccy) {
                Ok((sym, inv)) => {
                    fx_pairs_by_ccy.insert(ccy.clone(), (sym, inv));
                    if !symbols.iter().any(|s| s == sym) {
                        symbols.push(sym.to_string());
                    }
                }
                Err(_) => {
                    warnings.push(format!(
                        "No automatic FX pair configured for {ccy}; provide a manual FX override."
                    ));
                }
            }
        }
        symbols
    };
    let fx_symbols = add_fx_pairs(&major_currencies, &mut warnings);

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

    // The price response names each quote currency, so this normally costs nothing extra; FX for
    // a currency no position declared is the exception and is fetched on its own.
    let quote_tickers: Vec<String> = ticker_vec
        .iter()
        .cloned()
        .chain(manual_quote_tickers)
        .collect();
    let reported_units = market.fetch_quote_currencies(&quote_tickers).await;
    let quote_units: HashMap<String, String> = quote_tickers
        .iter()
        .filter_map(|t| Some((t.clone(), quote_unit(t, reported_units.get(t))?)))
        .collect();
    let undeclared_majors: BTreeSet<String> = quote_units
        .values()
        .map(|unit| minor_unit_scale(unit).0.to_ascii_uppercase())
        .filter(|major| !major_currencies.contains(major))
        .collect();
    let extra_fx_symbols = add_fx_pairs(&undeclared_majors, &mut warnings);
    let mut fx_results = vec![fx_res];
    if !extra_fx_symbols.is_empty() {
        fx_results.push(
            market
                .fetch_daily_prices(
                    &extra_fx_symbols,
                    Some(fx_start),
                    Some(price_end),
                    None,
                    false,
                )
                .await
                .map(Some),
        );
    }

    let mut splits_by_ticker: HashMap<String, Vec<SplitEvent>> = HashMap::new();
    if let Some(&earliest) = recorded_units.values().min() {
        let watched: Vec<String> = recorded_units.into_keys().collect();
        splits_by_ticker = market.fetch_splits(&watched, earliest).await;
        let unchecked: Vec<&str> = watched
            .iter()
            .filter(|t| !splits_by_ticker.contains_key(*t))
            .map(String::as_str)
            .collect();
        if !unchecked.is_empty() {
            warnings.push(format!(
                "Could not check for share splits since the quantities were recorded: {}.",
                unchecked.join(", ")
            ));
        }
    }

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

    let mut stale_fx: HashMap<String, NaiveDate> = HashMap::new();
    let mut fx_matrices: Vec<TimeSeriesMatrix> = Vec::new();
    for fx_res in fx_results {
        match fx_res {
            Ok(Some(mat)) => fx_matrices.push(mat),
            Ok(None) => {}
            Err(err) => warnings.push(format!("FX rate refresh degraded: {err}")),
        }
    }
    if !fx_matrices.is_empty() {
        for (ccy, (sym, inv)) in &fx_pairs_by_ccy {
            let Some((dates, vals)) = fx_matrices
                .iter()
                .find_map(|mat| Some((&mat.dates, mat.col_values(sym)?)))
            else {
                warnings.push(format!("Missing FX series {sym} for {ccy}."));
                continue;
            };
            let Some((latest, latest_date, prev)) = latest_two_finite(dates, &vals, as_of) else {
                warnings.push(format!("Missing FX rate for {ccy} as of {as_of}."));
                continue;
            };
            let rate = if *inv { 1.0 / latest } else { latest };
            fx_usd_per_unit.insert(ccy.clone(), rate);
            if let Some(p) = prev {
                let prev_rate = if *inv { 1.0 / p } else { p };
                prev_fx_usd_per_unit.insert(ccy.clone(), prev_rate);
            }
            fx_dates.insert(ccy.clone(), latest_date.format("%Y-%m-%d").to_string());
            if (as_of - latest_date).num_days() > MAX_STALENESS_DAYS {
                stale_fx.insert(ccy.clone(), latest_date);
                warnings.push(format!(
                    "Stale FX observation for {ccy}: latest close is {latest_date}."
                ));
            }
        }
    }

    // Aggregate realized P&L and income by (portfolio_id, ticker) from transactions.
    let mut income_by_key: HashMap<(String, String), f64> = HashMap::new();
    let mut realized_by_key: HashMap<(String, String), f64> = HashMap::new();
    for tx in transactions {
        let Some(rate) = cross_fx_rate(&tx.currency, &reporting_ccy, &fx_usd_per_unit) else {
            warnings.push(format!(
                "Skipped {} transaction for {} ({}): missing FX rate {} -> {}.",
                format!("{:?}", tx.kind).to_ascii_lowercase(),
                tx.ticker,
                tx.trade_date,
                tx.currency,
                reporting_ccy
            ));
            continue;
        };
        let key = (tx.portfolio_id.clone(), tx.ticker.to_ascii_uppercase());
        match tx.kind {
            TransactionKind::Dividend | TransactionKind::Interest => {
                *income_by_key.entry(key).or_insert(0.0) += (tx.gross_amount - tx.tax) * rate;
            }
            TransactionKind::Sell => {
                // Realized P&L is tracked in performance ledger once tax-lot cost basis is resolved;
                // ensure the key exists without fabricating an ungrounded cost basis here.
                let _ = realized_by_key.entry(key).or_insert(0.0);
            }
            _ => {}
        }
    }

    let mut lot_totals: HashMap<(String, String), (f64, usize)> = HashMap::new();
    for ctx in items {
        let key = (
            ctx.portfolio_id.clone(),
            ctx.position.ticker.trim().to_ascii_uppercase(),
        );
        let entry = lot_totals.entry(key).or_insert((0.0, 0));
        entry.0 += ctx.position.quantity.abs();
        entry.1 += 1;
    }

    // 3. Value every position deterministically.
    let mut valued_positions: Vec<ValuedPosition> = Vec::with_capacity(items.len());
    let mut member_portfolio_set: HashSet<String> = HashSet::new();
    let mut gross_assets = 0.0_f64;
    let mut gross_absolute = 0.0_f64;
    let mut total_liabilities = 0.0_f64;
    let mut cash_balance = 0.0_f64;
    let mut invested_balance = 0.0_f64;
    let mut daily_pnl_sum = 0.0_f64;
    let mut daily_local_pnl_sum = 0.0_f64;
    let mut daily_fx_pnl_sum = 0.0_f64;
    let mut daily_cross_pnl_sum = 0.0_f64;
    let mut daily_prev_nav_sum = 0.0_f64;
    let mut any_daily_pnl = false;
    let mut legacy_reclassification_proposals: Vec<LegacyReclassificationProposal> = Vec::new();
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
    let mut ring_fenced_cash_reporting = 0.0_f64;
    let mut tradable_value_reporting = 0.0_f64;
    let mut price_date_by_ticker: IndexMap<String, String> = IndexMap::new();
    let mut affected_instruments: Vec<StaleOrMissingMarkNote> = Vec::new();
    let mut split_notes: Vec<String> = Vec::new();
    let mut max_pricing_date: Option<NaiveDate> = None;
    let mut max_fx_date: Option<NaiveDate> = None;

    for (ccy, date_str) in &fx_dates {
        if ccy != "USD" {
            if let Ok(d) = NaiveDate::parse_from_str(
                date_str.split_whitespace().next().unwrap_or(date_str),
                "%Y-%m-%d",
            ) {
                max_fx_date = Some(max_fx_date.map_or(d, |cur| cur.max(d)));
            }
        }
    }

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
        let mut lookup_tk = market_lookup_ticker(pos, inst);
        if !price_map.contains_key(&lookup_tk) && price_map.contains_key(&ticker_up) {
            lookup_tk.clone_from(&ticker_up);
        }
        let pos_unit = position_currency_unit(pos, inst);
        let major_ccy = minor_unit_scale(&pos_unit).0.to_ascii_uppercase();
        let quote_unit = quote_units.get(&lookup_tk).map(String::as_str);
        let manual_unit = manual_price_unit(&pos_unit, quote_unit);
        let manual_scale = manual_unit
            .as_deref()
            .map_or(1.0, |unit| minor_unit_scale(unit).1);
        // Factors turning one quoted unit (latest, previous close) into the position's currency.
        let quote_to_position = quote_unit.and_then(|unit| {
            let (quote_major, scale) = minor_unit_scale(unit);
            Some((
                scale * cross_fx_rate(quote_major, &major_ccy, &fx_usd_per_unit)?,
                cross_fx_rate(quote_major, &major_ccy, &prev_fx_usd_per_unit).map(|r| scale * r),
            ))
        });

        let fx_rate = cross_fx_rate(&major_ccy, &reporting_ccy, &fx_usd_per_unit);
        let prev_fx_rate = cross_fx_rate(&major_ccy, &reporting_ccy, &prev_fx_usd_per_unit);
        let fx_date = fx_dates.get(&major_ccy).cloned();

        let unit_mult = effective_unit_multiplier(pos, inst);

        let (
            current_price_local,
            prev_price_local,
            local_mv,
            mut pricing_status,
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
                pos.manual_price
                    .filter(|v| v.is_finite())
                    .map(|v| v * manual_scale),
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
            let mv = pos.quantity * manual_px * manual_scale * unit_mult;
            (
                Some(manual_px * manual_scale),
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
        } else if let Some((obs, (to_position, prev_to_position))) =
            price_map.get(&lookup_tk).zip(quote_to_position)
        {
            let mv = pos.quantity * obs.latest * to_position * unit_mult;
            max_pricing_date =
                Some(max_pricing_date.map_or(obs.latest_date, |cur| cur.max(obs.latest_date)));
            price_date_by_ticker.insert(
                ticker_up.clone(),
                obs.latest_date.format("%Y-%m-%d").to_string(),
            );
            let status = if obs.stale {
                PricingStatus::Stale
            } else {
                PricingStatus::Priced
            };
            if obs.stale {
                let age_days = (as_of - obs.latest_date).num_days();
                warnings.push(format!(
                    "Stale price for {ticker_up} (last close {}).",
                    obs.latest_date
                ));
                affected_instruments.push(StaleOrMissingMarkNote {
                    ticker: ticker_up.clone(),
                    status: "stale_price".to_string(),
                    last_price_date: Some(obs.latest_date.format("%Y-%m-%d").to_string()),
                    age_calendar_days: Some(age_days),
                    currency: Some(major_ccy.clone()),
                    detail: format!(
                        "Latest close {} is {age_days} calendar days older than target {as_of}.",
                        obs.latest_date
                    ),
                });
            }
            (
                Some(obs.latest * to_position),
                obs.prev.zip(prev_to_position).map(|(p, scale)| p * scale),
                Some(mv),
                status,
                "market_close".to_string(),
                Some(obs.latest_date.format("%Y-%m-%d").to_string()),
            )
        } else if let Some(obs) = price_map.get(&lookup_tk) {
            let detail = match quote_unit {
                Some(unit) => format!(
                    "{ticker_up} is quoted in {unit} and no FX rate converts it into {major_ccy}; value left unknown."
                ),
                None => format!(
                    "The quote currency of {ticker_up} could not be confirmed; value left unknown."
                ),
            };
            warnings.push(detail.clone());
            affected_instruments.push(StaleOrMissingMarkNote {
                ticker: ticker_up.clone(),
                status: "missing_fx".to_string(),
                last_price_date: Some(obs.latest_date.format("%Y-%m-%d").to_string()),
                age_calendar_days: None,
                currency: quote_unit.map(str::to_string),
                detail,
            });
            (
                None,
                None,
                None,
                PricingStatus::Missing,
                "missing".to_string(),
                None,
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
            affected_instruments.push(StaleOrMissingMarkNote {
                ticker: ticker_up.clone(),
                status: "missing_price".to_string(),
                last_price_date: None,
                age_calendar_days: None,
                currency: Some(major_ccy.clone()),
                detail: format!(
                    "No market close available for {lookup_tk} on or before {as_of}; value left unknown."
                ),
            });
            (
                None,
                None,
                None,
                PricingStatus::Missing,
                "missing".to_string(),
                None,
            )
        };

        if let Some(recorded) = ctx.units_recorded_on.filter(|_| needs_market_price(pos)) {
            let later: Vec<String> = splits_by_ticker
                .get(&lookup_tk)
                .into_iter()
                .flatten()
                .filter(|s| s.date > recorded)
                .map(describe_split)
                .collect();
            if !later.is_empty() {
                let note = format!(
                    "{ticker_up}: {} took effect after these {} units were recorded on {recorded}. Prices are per post-split share and the quantity was left as recorded, so check it: a pre-split count is misvalued by the split ratio.",
                    later.join(" and "),
                    pos.quantity
                );
                if !split_notes.contains(&note) {
                    split_notes.push(note);
                }
            }
        }

        let is_liab = pos.is_liability || pos.asset_class == AssetClass::Liability;
        let reporting_mv = match (local_mv, fx_rate) {
            (Some(lmv), Some(fx)) => Some(if is_liab { -lmv.abs() * fx } else { lmv * fx }),
            (Some(_), None) => {
                // Local value exists, but FX conversion into reporting currency is unavailable:
                // keep reporting_market_value as None (unknown) and flag explicitly.
                pricing_status = PricingStatus::Missing;
                warnings.push(format!(
                    "Missing FX rate {major_ccy}/{reporting_ccy} for {ticker_up}; reporting value kept unknown."
                ));
                affected_instruments.push(StaleOrMissingMarkNote {
                    ticker: ticker_up.clone(),
                    status: "missing_fx".to_string(),
                    last_price_date: val_date.clone(),
                    age_calendar_days: None,
                    currency: Some(major_ccy.clone()),
                    detail: format!(
                        "Missing FX rate from {major_ccy} to {reporting_ccy} on or before {as_of}; value left unknown."
                    ),
                });
                None
            }
            _ => None,
        };
        if reporting_mv.is_none() {
            coverage.unknown_value_count += 1;
        } else if major_ccy != reporting_ccy {
            if let Some((ccy, date)) = [&major_ccy, &reporting_ccy]
                .into_iter()
                .find_map(|ccy| Some((ccy, stale_fx.get(ccy)?)))
            {
                if pricing_status == PricingStatus::Priced {
                    pricing_status = PricingStatus::Stale;
                }
                affected_instruments.push(StaleOrMissingMarkNote {
                    ticker: ticker_up.clone(),
                    status: "stale_fx".to_string(),
                    last_price_date: val_date.clone(),
                    age_calendar_days: Some((as_of - *date).num_days()),
                    currency: Some(ccy.clone()),
                    detail: format!(
                        "Latest {ccy} FX close {date} is more than {MAX_STALENESS_DAYS} days older than target {as_of}."
                    ),
                });
            }
        }

        // Daily P&L decomposition (3-term exact identity):
        //   local = sign * (LMV_t - LMV_{t-1}) * FX_{t-1}
        //   fx    = sign * LMV_{t-1} * (FX_t - FX_{t-1})
        //   cross = sign * (LMV_t - LMV_{t-1}) * (FX_t - FX_{t-1})
        //   total = local + fx + cross == sign * (LMV_t * FX_t - LMV_{t-1} * FX_{t-1})
        let (
            daily_pnl_rep,
            daily_local_pnl_rep,
            daily_fx_pnl_rep,
            daily_cross_pnl_rep,
            daily_ret_pct,
            local_ret_pct,
            fx_ret_pct,
        ) = match (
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
                let fx_delta = sign * prev_local_mv * (cur_fx - p_fx);
                let cross_delta = sign * (lmv - prev_local_mv) * (cur_fx - p_fx);
                let loc_r = (cur_px / prev_px) - 1.0;
                let fx_r = (cur_fx / p_fx) - 1.0;
                let comb_r = (1.0 + loc_r) * (1.0 + fx_r) - 1.0;
                daily_pnl_sum += total_delta;
                daily_local_pnl_sum += local_delta;
                daily_fx_pnl_sum += fx_delta;
                daily_cross_pnl_sum += cross_delta;
                daily_prev_nav_sum += prev_rep;
                any_daily_pnl = true;
                (
                    Some(total_delta),
                    Some(local_delta),
                    Some(fx_delta),
                    Some(cross_delta),
                    Some(comb_r),
                    Some(loc_r),
                    Some(fx_r),
                )
            }
            (Some(lmv), _, _, Some(cur_fx), Some(p_fx))
                if (cur_fx - p_fx).abs() > 1e-12 && p_fx > 0.0 =>
            {
                let sign = if is_liab { -1.0 } else { 1.0 };
                let prev_rep = sign * lmv * p_fx;
                let fx_delta = sign * lmv * (cur_fx - p_fx);
                let fx_r = (cur_fx / p_fx) - 1.0;
                daily_pnl_sum += fx_delta;
                daily_fx_pnl_sum += fx_delta;
                daily_prev_nav_sum += prev_rep;
                any_daily_pnl = true;
                (
                    Some(fx_delta),
                    Some(0.0),
                    Some(fx_delta),
                    Some(0.0),
                    Some(fx_r),
                    Some(0.0),
                    Some(fx_r),
                )
            }
            _ => (None, None, None, None, None, None, None),
        };

        let cost_basis_local = pos.local_cost_basis_with_multiplier(unit_mult);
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
        // Transactions are keyed by ticker, so several lots share one total.
        let lot_share = lot_totals.get(&tx_key).map_or(1.0, |&(quantity, lots)| {
            if quantity > 0.0 {
                pos.quantity.abs() / quantity
            } else {
                1.0 / lots as f64
            }
        });
        let pos_income = income_by_key.get(&tx_key).copied().unwrap_or(0.0) * lot_share;
        let pos_realized = realized_by_key.get(&tx_key).copied().unwrap_or(0.0) * lot_share;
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
                gross_absolute += mv.abs();
                if pos.asset_class.is_cash_like() {
                    cash_balance += mv;
                    if is_ring_fenced_wrapper(pos, liq_tier) {
                        ring_fenced_cash_reporting += mv;
                    }
                } else {
                    invested_balance += mv;
                }
                if !is_ring_fenced_wrapper(pos, liq_tier)
                    && matches!(
                        liq_tier,
                        LiquidityTier::Immediate | LiquidityTier::ShortTerm | LiquidityTier::Liquid
                    )
                {
                    tradable_value_reporting += mv;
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
                        if opts.include_proxies {
                            proxy_modeled_val += mv.abs();
                            for (pt, pw) in &proxy_map {
                                *proxy_risk_value_by_ticker.entry(pt.clone()).or_insert(0.0) +=
                                    mv * pw;
                            }
                        } else {
                            unmodeled_val += mv.abs();
                        }
                    }
                    RiskCoverageStatus::Unmodeled => {
                        unmodeled_val += mv.abs();
                    }
                }
            }
        }

        let meta_entry = ticker_meta.as_ref().ok().and_then(|m| m.get(&ticker_up));
        let verified_cls = lookup_verified_classification(&ticker_up);
        let (sector, country, classification_source, classification_date) =
            if let Some(i) = inst.filter(|i| i.sector.is_some() || i.country.is_some()) {
                (
                    i.sector.clone().or_else(|| {
                        verified_cls
                            .map(|v| v.sector.to_string())
                            .or_else(|| meta_entry.map(|m| m.sector.clone()))
                    }),
                    i.country.clone().or_else(|| {
                        verified_cls
                            .map(|v| v.country.to_string())
                            .or_else(|| meta_entry.map(|m| m.country.clone()))
                    }),
                    Some("instrument_registry".to_string()),
                    Some(i.updated_at.date_naive().format("%Y-%m-%d").to_string()),
                )
            } else if let Some(vc) = verified_cls {
                (
                    Some(vc.sector.to_string()),
                    Some(vc.country.to_string()),
                    Some(vc.source.to_string()),
                    Some(vc.verified_date.to_string()),
                )
            } else if let Some(me) = meta_entry {
                (
                    Some(me.sector.clone()),
                    Some(me.country.clone()),
                    Some("sample_ticker_metadata".to_string()),
                    None,
                )
            } else {
                // Preserve genuine unknowns instead of fabricating a sector, while keeping cash/fx/crypto clear.
                let fallback_sector = match pos.asset_class {
                    AssetClass::Cash | AssetClass::BankDeposit | AssetClass::MoneyMarketFund => {
                        Some("Cash".to_string())
                    }
                    AssetClass::Fx => Some("Foreign Exchange".to_string()),
                    AssetClass::Commodity => Some("Commodities".to_string()),
                    AssetClass::CryptoBtc
                    | AssetClass::CryptoEth
                    | AssetClass::CryptoLst
                    | AssetClass::CryptoOther => Some("Digital Assets".to_string()),
                    AssetClass::DcPension | AssetClass::RetirementAccount => {
                        Some("Retirement".to_string())
                    }
                    AssetClass::GovtBond | AssetClass::CorpBond => Some("Fixed Income".to_string()),
                    AssetClass::Liability => Some("Liabilities".to_string()),
                    _ => None,
                };
                let src = fallback_sector
                    .as_ref()
                    .map(|_| "asset_class_default".to_string());
                (fallback_sector, None, src, None)
            };

        if let Some(proposal) =
            detect_legacy_fx_cash_workaround(pos, &ctx.portfolio_id, &ctx.portfolio_name)
        {
            warnings.push(format!(
                "Legacy FX ticker '{}' in '{}' looks like a native {} cash balance ({:.2} {}); preview household migration before changing it.",
                proposal.current_ticker,
                proposal.portfolio_name,
                proposal.proposed_currency,
                proposal.proposed_quantity,
                proposal.proposed_currency
            ));
            legacy_reclassification_proposals.push(proposal);
        }

        let mut raw_tags: Vec<String> = pos.tags.clone();
        for pt in &ctx.portfolio_tags {
            raw_tags.push(pt.clone());
        }
        if let Some(i) = inst {
            for dt in &i.default_tags {
                raw_tags.push(dt.clone());
            }
        }
        let normalized_tags = split_normalized_tags(&raw_tags);
        let mut merged_tags: Vec<String> = Vec::new();
        let mut metadata_tags: Vec<String> = Vec::new();
        for tag in normalized_tags {
            if is_operational_metadata_tag(&tag) {
                metadata_tags.push(tag);
            } else {
                merged_tags.push(tag);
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
            manual_price_unit: manual_unit,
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
            daily_local_pnl_reporting: daily_local_pnl_rep,
            daily_fx_pnl_reporting: daily_fx_pnl_rep,
            daily_cross_pnl_reporting: daily_cross_pnl_rep,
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
            metadata_tags,
            sector,
            country,
            classification_source,
            classification_date,
            lineage_note: ctx.lineage_note.clone(),
            is_liability: is_liab,
            pricing_status,
            risk_coverage_status: risk_status,
            risk_proxy_summary: proxy_summary,
            risk_proxy_weights: proxy_map,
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
    let gross_denom = gross_absolute.max(1e-12);
    let nav_denom = if nav.abs() > 1e-12 { nav } else { gross_denom };

    if gross_absolute > 0.0 {
        coverage.directly_priced_weight = directly_priced_val / gross_denom;
        coverage.manually_valued_weight = manually_valued_val / gross_denom;
        coverage.cash_par_weight = cash_par_val / gross_denom;
        coverage.direct_modeled_weight = direct_modeled_val / gross_denom;
        coverage.proxy_modeled_weight = proxy_modeled_val / gross_denom;
        coverage.unmodeled_weight = unmodeled_val / gross_denom;
    }
    coverage.coverage_denominator_reporting = gross_absolute;
    coverage.coverage_denominator_basis =
        "gross_valued_assets_excluding_unknown_value_and_liabilities".to_string();
    coverage.ring_fenced_cash_reporting = ring_fenced_cash_reporting;
    coverage.tradable_value_reporting = tradable_value_reporting;
    coverage.accounting_net_assets_check_gap = (gross_assets - total_liabilities) - nav;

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
            // Divide by the magnitude: a net-short book must keep its shorts negative.
            let w = val / risk_total.abs();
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

    let daily_return_pct = if any_daily_pnl && daily_prev_nav_sum.abs() > 1e-9 {
        Some(daily_pnl_sum / daily_prev_nav_sum)
    } else if any_daily_pnl && (nav - daily_pnl_sum).abs() > 1e-9 {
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

    let effective_pricing_date_str = max_pricing_date
        .unwrap_or(as_of)
        .format("%Y-%m-%d")
        .to_string();
    let effective_fx_date_str = max_fx_date.unwrap_or(as_of).format("%Y-%m-%d").to_string();
    let holdings_basis = opts.holdings_basis.clone().unwrap_or_else(|| {
        if all_weight_mode {
            "hypothetical_weights".to_string()
        } else if opts.holdings_snapshot_id.is_some() {
            "historical_snapshot_holdings".to_string()
        } else if opts
            .requested_as_of_date
            .is_some_and(|d| d < nami_core::calendar::latest_market_date())
        {
            "current_units_revalued_historically".to_string()
        } else {
            "current_units_live".to_string()
        }
    });

    // Deterministic input pin hash over sorted positions, resolved marks/FX, currency & basis.
    let mut pin_rows: Vec<String> = valued_positions
        .iter()
        .map(|p| {
            format!(
                "{}|{}|{}|{:.10}|{:.10}|{:?}|{:?}|{:?}|{:?}|{}",
                p.portfolio_id,
                p.position_id,
                p.ticker,
                p.quantity,
                p.unit_multiplier,
                p.current_price_local.map(|v| (v * 1e6).round() as i64),
                p.valuation_date,
                p.fx_rate_to_reporting.map(|v| (v * 1e8).round() as i64),
                p.fx_date,
                p.original_currency
            )
        })
        .collect();
    pin_rows.sort();
    let mut hasher = Sha256::new();
    hasher.update(reporting_ccy.as_bytes());
    hasher.update(b"|");
    hasher.update(holdings_basis.as_bytes());
    hasher.update(b"|");
    hasher.update(if opts.include_proxies {
        b"proxies=1"
    } else {
        b"proxies=0"
    });
    hasher.update(b"|");
    hasher.update(effective_pricing_date_str.as_bytes());
    hasher.update(b"|");
    hasher.update(effective_fx_date_str.as_bytes());
    for row in &pin_rows {
        hasher.update(b"\n");
        hasher.update(row.as_bytes());
    }
    let input_pin_hash = hex::encode(hasher.finalize())[..16].to_string();

    let mut assumptions: Vec<String> = split_notes.clone();
    warnings.extend(split_notes);
    if holdings_basis == "current_units_revalued_historically" {
        assumptions.push(format!(
            "Current saved units revalued at historical {effective_pricing_date_str} daily closes and {effective_fx_date_str} FX (not historical holdings)."
        ));
    } else if holdings_basis == "historical_snapshot_holdings" {
        assumptions.push(format!(
            "Holdings loaded from snapshot {} (as of {}).",
            opts.holdings_snapshot_id.as_deref().unwrap_or("saved"),
            opts.holdings_as_of_date.as_deref().unwrap_or("n/a")
        ));
    }
    if !opts.include_proxies {
        assumptions.push(
            "Risk proxies explicitly excluded; proxied instruments counted as unmodeled risk."
                .to_string(),
        );
    }
    if coverage.unknown_value_count > 0 {
        assumptions.push(format!(
            "{} position(s) have unknown reporting value (missing price or FX) and are excluded from gross asset coverage denominator rather than substituted with zero.",
            coverage.unknown_value_count
        ));
    }

    if opts.valuation_unresolved {
        assumptions.push(
            "Valuation is flagged UNRESOLVED due to ambiguous legacy overlap between portfolios; resolve conflicts via household migration preview before trusting headline totals."
                .to_string(),
        );
        for c in &opts.aggregation_conflicts {
            warnings.push(format!("Unresolved aggregation conflict: {}", c.detail));
        }
    }

    let run_manifest = RunManifest {
        requested_as_of_date: opts
            .requested_as_of_date
            .map(|d| d.format("%Y-%m-%d").to_string()),
        effective_pricing_date: Some(effective_pricing_date_str.clone()),
        effective_fx_date: Some(effective_fx_date_str.clone()),
        effective_factor_date: None,
        holdings_basis,
        holdings_as_of_date: opts.holdings_as_of_date.clone(),
        market_timezone: "America/New_York".to_string(),
        valuation_currency: reporting_ccy.clone(),
        factor_universe_version: nami_core::universe::factor_universe_version().to_string(),
        regression_estimator: "ridge-rel-v4".to_string(),
        events_version: None,
        curated_snapshot_as_of: opts.curated_snapshot_as_of.clone(),
        holdings_snapshot_id: opts.holdings_snapshot_id.clone(),
        market_snapshot_id: Some(format!(
            "mkt-{effective_pricing_date_str}-{effective_fx_date_str}-{reporting_ccy}"
        )),
        input_pin_hash,
        pricing_coverage_pct: Some(
            coverage.directly_priced_weight
                + coverage.manually_valued_weight
                + coverage.cash_par_weight,
        ),
        risk_model_coverage_pct: Some(
            coverage.direct_modeled_weight + coverage.proxy_modeled_weight,
        ),
        proxy_coverage_pct: Some(coverage.proxy_modeled_weight),
        unmodeled_exposure_pct: Some(coverage.unmodeled_weight),
        unknown_value_count: coverage.unknown_value_count,
        price_date_by_ticker,
        fx_date_by_currency: fx_dates.clone(),
        affected_instruments,
        assumptions,
    };

    let data_complete = !opts.valuation_unresolved
        && opts.aggregation_conflicts.is_empty()
        && coverage.unknown_value_count == 0
        && coverage.missing_price_count == 0;
    let minor_scale = if reporting_ccy == "JPY" { 1.0 } else { 100.0 };
    let sum_rounded_pos: f64 = valued_positions
        .iter()
        .filter_map(|p| p.reporting_market_value)
        .map(|v| (v * minor_scale).round() / minor_scale)
        .sum();
    let nav_rounded = (nav * minor_scale).round() / minor_scale;
    let rounding_res = nav_rounded - sum_rounded_pos;
    let (display_rounding_residual, display_rounding_note) = if rounding_res.abs() > 1e-6 {
        (
                Some(rounding_res),
                Some(format!(
                    "Full-precision NAV ({:.2}) differs from sum of displayed rounded rows ({:.2}) by {:+.2} due to display rounding.",
                    nav_rounded, sum_rounded_pos, rounding_res
                )),
            )
    } else {
        (None, None)
    };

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
            gross_absolute / nav.abs()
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
        daily_cross_pnl: any_daily_pnl.then_some(daily_cross_pnl_sum),
        fx_pnl_convention: Some(
            "three_term_exact (local = dLMV*FX_prev, fx = LMV_prev*dFX, cross = dLMV*dFX)"
                .to_string(),
        ),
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
        modeled_value_reporting: (risk_total.abs() > 1e-12).then_some(risk_total),
        run_manifest: Some(run_manifest),
        valuation_unresolved: opts.valuation_unresolved,
        aggregation_conflicts: opts.aggregation_conflicts.clone(),
        legacy_reclassification_proposals,
        data_complete,
        excluded_snapshot_balance_count: 0,
        excluded_snapshot_note: None,
        display_rounding_residual,
        display_rounding_note,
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
            lineage_note: None,
            units_recorded_on: None,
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
                source_portfolio_id: None,
                source_portfolio_ids: Vec::new(),
                source_position_ids: Vec::new(),
                lineage_key: None,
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
                source_portfolio_id: None,
                source_portfolio_ids: Vec::new(),
                source_position_ids: Vec::new(),
                lineage_key: None,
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
                source_portfolio_id: None,
                source_portfolio_ids: Vec::new(),
                source_position_ids: Vec::new(),
                lineage_key: None,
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
                source_portfolio_id: None,
                source_portfolio_ids: Vec::new(),
                source_position_ids: Vec::new(),
                lineage_key: None,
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
                source_portfolio_id: None,
                source_portfolio_ids: Vec::new(),
                source_position_ids: Vec::new(),
                lineage_key: None,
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
                source_portfolio_id: None,
                source_portfolio_ids: Vec::new(),
                source_position_ids: Vec::new(),
                lineage_key: None,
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
                source_portfolio_id: None,
                source_portfolio_ids: Vec::new(),
                source_position_ids: Vec::new(),
                lineage_key: None,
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
                ..MtmOptions::default()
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
        assert!(resp.coverage.accounting_net_assets_check_gap.abs() < 1e-9);
        assert_eq!(resp.coverage.unknown_value_count, 0);
        // Risk proxy vector expanded Rakuten All Country -> ACWI and DC Foreign Eq -> SPY(73%)+EFA(27%)
        assert!(resp.risk_weights.contains_key("ACWI"));
        assert!(resp.risk_weights.contains_key("SPY"));
        assert!(resp.risk_weights.contains_key("EFA"));
        assert!(resp.risk_weights.contains_key("NVDA"));
        // NVDA has overlapping tags AI + Semiconductors, yet NAV is NOT double-counted!
        assert!(resp.tag_overlap_note.is_some());
        let manifest = resp.run_manifest.as_ref().expect("run_manifest populated");
        assert_eq!(
            manifest.effective_pricing_date.as_deref(),
            Some("2026-12-11")
        );
        assert_eq!(manifest.effective_fx_date.as_deref(), Some("2026-12-11"));
        assert_eq!(manifest.market_timezone, "America/New_York");
        assert!(!manifest.input_pin_hash.is_empty());
    }

    #[tokio::test]
    async fn jp_fund_inherits_catalog_unit_multiplier_crypto_aliases_resolve_and_missing_fx_is_unknown(
    ) {
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let mat = TimeSeriesMatrix {
            dates: vec![d1, d2],
            columns: vec![
                "BTC-USD".into(),
                "D05.SI".into(),
                "0700.HK".into(),
                "USDJPY=X".into(),
                "USDSGD=X".into(),
                "USDHKD=X".into(),
            ],
            rows: vec![
                vec![90_000.0, 40.0, 400.0, 150.0, 1.35, 7.80],
                vec![95_000.0, 42.0, 420.0, 155.0, 1.34, 7.78],
            ],
        };
        let market = StubMarket { matrix: mat };
        let now = Utc::now();
        let mk = |pos: PositionRecord| PositionContext {
            portfolio_id: "pf_fx".into(),
            portfolio_name: "Multi-CCY".into(),
            portfolio_tags: vec![],
            position: pos,
            lineage_note: None,
            units_recorded_on: None,
        };

        // 1. JP Mutual Fund with default unit_multiplier=1.0 MUST inherit 0.0001 from catalog
        //    1,000,000 units @ 25,000 JPY / 10,000 units = 2,500,000 JPY (NOT 25,000,000,000 JPY!)
        let jp_fund = mk(PositionRecord {
            position_id: "p_jp_default_mult".into(),
            instrument_id: Some("jp_fund_rakuten_plus_all_country".into()),
            instrument_name: "Rakuten Plus All Country".into(),
            ticker: "RAKUTEN-ALL-COUNTRY".into(),
            isin: None,
            exchange: None,
            asset_class: AssetClass::JpMutualFund,
            input_mode: PositionInputMode::FundUnits,
            quantity: 1_000_000.0,
            unit_multiplier: 1.0, // default on import -> must inherit 0.0001
            quotation_convention: None,
            currency: "JPY".into(),
            avg_acquisition_price: Some(20_000.0),
            original_investment_amount: None,
            acquisition_date: None,
            manual_price: Some(25_000.0),
            manual_market_value: None,
            manual_valuation_date: Some(d2),
            account: Some("JP-NISA".into()),
            brokerage: None,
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
            source_portfolio_id: None,
            source_portfolio_ids: Vec::new(),
            source_position_ids: Vec::new(),
            lineage_key: None,
            updated_at: now,
        });
        // 2. Crypto stored with short alias ticker "BTC" -> must look up "BTC-USD"
        let btc = mk(PositionRecord {
            position_id: "p_btc_alias".into(),
            instrument_id: None,
            instrument_name: "Bitcoin".into(),
            ticker: "BTC".into(),
            isin: None,
            exchange: None,
            asset_class: AssetClass::CryptoBtc,
            input_mode: PositionInputMode::CryptoQuantity,
            quantity: 0.2,
            unit_multiplier: 1.0,
            quotation_convention: None,
            currency: "USD".into(),
            avg_acquisition_price: None,
            original_investment_amount: None,
            acquisition_date: None,
            manual_price: None,
            manual_market_value: None,
            manual_valuation_date: None,
            account: Some("Wallet".into()),
            brokerage: None,
            owner_label: Some("Personal".into()),
            tax_wrapper: Some("Taxable".into()),
            liquidity_tier: None,
            tags: vec![],
            notes: String::new(),
            data_source: None,
            valuation_method: ValuationMethod::DirectMarket,
            risk_proxy: None,
            tax_lots: vec![],
            is_liability: false,
            source_portfolio_id: None,
            source_portfolio_ids: Vec::new(),
            source_position_ids: Vec::new(),
            lineage_key: None,
            updated_at: now,
        });
        // 3. Singapore equity in SGD & Hong Kong equity in HKD
        let sg = mk(PositionRecord {
            position_id: "p_sg".into(),
            instrument_id: None,
            instrument_name: "DBS".into(),
            ticker: "D05.SI".into(),
            isin: None,
            exchange: Some("SGX".into()),
            asset_class: AssetClass::SgEquity,
            input_mode: PositionInputMode::Shares,
            quantity: 100.0,
            unit_multiplier: 1.0,
            quotation_convention: None,
            currency: "SGD".into(),
            avg_acquisition_price: Some(38.0),
            original_investment_amount: None,
            acquisition_date: None,
            manual_price: None,
            manual_market_value: None,
            manual_valuation_date: None,
            account: Some("SG-Acct".into()),
            brokerage: None,
            owner_label: Some("Personal".into()),
            tax_wrapper: Some("Taxable".into()),
            liquidity_tier: None,
            tags: vec![],
            notes: String::new(),
            data_source: None,
            valuation_method: ValuationMethod::DirectMarket,
            risk_proxy: None,
            tax_lots: vec![],
            is_liability: false,
            source_portfolio_id: None,
            source_portfolio_ids: Vec::new(),
            source_position_ids: Vec::new(),
            lineage_key: None,
            updated_at: now,
        });
        let hk = mk(PositionRecord {
            position_id: "p_hk".into(),
            instrument_id: None,
            instrument_name: "Tencent".into(),
            ticker: "0700.HK".into(),
            isin: None,
            exchange: Some("HKEX".into()),
            asset_class: AssetClass::HkEquity,
            input_mode: PositionInputMode::Shares,
            quantity: 100.0,
            unit_multiplier: 1.0,
            quotation_convention: None,
            currency: "HKD".into(),
            avg_acquisition_price: None,
            original_investment_amount: None,
            acquisition_date: None,
            manual_price: None,
            manual_market_value: None,
            manual_valuation_date: None,
            account: Some("SG-Acct".into()),
            brokerage: None,
            owner_label: Some("Personal".into()),
            tax_wrapper: Some("Taxable".into()),
            liquidity_tier: None,
            tags: vec![],
            notes: String::new(),
            data_source: None,
            valuation_method: ValuationMethod::DirectMarket,
            risk_proxy: None,
            tax_lots: vec![],
            is_liability: false,
            source_portfolio_id: None,
            source_portfolio_ids: Vec::new(),
            source_position_ids: Vec::new(),
            lineage_key: None,
            updated_at: now,
        });
        // 4. Asset in currency missing FX (EUR missing from stub market) -> unknown_value_count == 1
        let missing_fx = mk(PositionRecord {
            position_id: "p_eur_missing_fx".into(),
            instrument_id: None,
            instrument_name: "Euro Deposit".into(),
            ticker: "CASH-EUR".into(),
            isin: None,
            exchange: None,
            asset_class: AssetClass::Cash,
            input_mode: PositionInputMode::MonetaryBalance,
            quantity: 1000.0,
            unit_multiplier: 1.0,
            quotation_convention: None,
            currency: "EUR".into(),
            avg_acquisition_price: None,
            original_investment_amount: None,
            acquisition_date: None,
            manual_price: None,
            manual_market_value: None,
            manual_valuation_date: None,
            account: Some("EU-Bank".into()),
            brokerage: None,
            owner_label: Some("Personal".into()),
            tax_wrapper: None,
            liquidity_tier: None,
            tags: vec![],
            notes: String::new(),
            data_source: None,
            valuation_method: ValuationMethod::CashPar,
            risk_proxy: None,
            tax_lots: vec![],
            is_liability: false,
            source_portfolio_id: None,
            source_portfolio_ids: Vec::new(),
            source_position_ids: Vec::new(),
            lineage_key: None,
            updated_at: now,
        });

        let items = vec![jp_fund, btc, sg, hk, missing_fx];
        // Test with include_proxies = false too!
        let resp_no_proxy = evaluate_positions_mtm(
            &items,
            &[],
            &[],
            &market,
            &MtmOptions {
                reporting_currency: "JPY".into(),
                as_of_date: d2,
                scope_label: "Multi-CCY".into(),
                scope_kind: "portfolio".into(),
                include_proxies: false,
                requested_as_of_date: Some(d2),
                ..MtmOptions::default()
            },
        )
        .await
        .unwrap();

        let jp_val = resp_no_proxy
            .positions
            .iter()
            .find(|p| p.position_id == "p_jp_default_mult")
            .unwrap();
        assert!((jp_val.unit_multiplier - 0.0001).abs() < 1e-12);
        assert!((jp_val.reporting_market_value.unwrap() - 2_500_000.0).abs() < 1e-4);
        assert!((jp_val.cost_basis_reporting.unwrap() - 2_000_000.0).abs() < 1e-4);
        assert!((jp_val.unrealized_pnl_reporting.unwrap() - 500_000.0).abs() < 1e-4);

        let btc_val = resp_no_proxy
            .positions
            .iter()
            .find(|p| p.position_id == "p_btc_alias")
            .unwrap();
        assert_eq!(btc_val.pricing_status, PricingStatus::Priced);
        assert!((btc_val.reporting_market_value.unwrap() - (0.2 * 95_000.0 * 155.0)).abs() < 1e-3);

        // SGD -> JPY = 155.0 / 1.34; HKD -> JPY = 155.0 / 7.78
        let sg_val = resp_no_proxy
            .positions
            .iter()
            .find(|p| p.position_id == "p_sg")
            .unwrap();
        let expected_sg = 100.0 * 42.0 * (155.0 / 1.34);
        assert!((sg_val.reporting_market_value.unwrap() - expected_sg).abs() < 1e-2);
        let hk_val = resp_no_proxy
            .positions
            .iter()
            .find(|p| p.position_id == "p_hk")
            .unwrap();
        let expected_hk = 100.0 * 420.0 * (155.0 / 7.78);
        assert!((hk_val.reporting_market_value.unwrap() - expected_hk).abs() < 1e-2);

        // Missing FX position MUST be unknown (None), never zero-substituted, and counted!
        let eur_val = resp_no_proxy
            .positions
            .iter()
            .find(|p| p.position_id == "p_eur_missing_fx")
            .unwrap();
        assert!(eur_val.reporting_market_value.is_none());
        assert_eq!(resp_no_proxy.coverage.unknown_value_count, 1);
        assert_eq!(resp_no_proxy.coverage.proxy_modeled_weight, 0.0);
        assert!(resp_no_proxy.coverage.unmodeled_weight > 0.0);
        let m = resp_no_proxy.run_manifest.as_ref().unwrap();
        assert!(m
            .affected_instruments
            .iter()
            .any(|n| n.ticker == "CASH-EUR" && n.status == "missing_fx"));

        // Reconcile same holdings in USD, SGD, and HKD reporting currencies:
        for (ccy, expected_fx_from_jpy) in [
            ("USD", 1.0 / 155.0),
            ("SGD", 1.34 / 155.0),
            ("HKD", 7.78 / 155.0),
        ] {
            let r = evaluate_positions_mtm(
                &items,
                &[],
                &[],
                &market,
                &MtmOptions {
                    reporting_currency: ccy.into(),
                    as_of_date: d2,
                    scope_label: "Multi-CCY".into(),
                    scope_kind: "portfolio".into(),
                    include_proxies: true,
                    ..MtmOptions::default()
                },
            )
            .await
            .unwrap();
            assert!(
                ((r.nav / resp_no_proxy.nav) - expected_fx_from_jpy).abs() < 1e-9,
                "NAV cross-currency reconciliation failed for {ccy}"
            );
            let diffs = nami_core::wealth::diff_run_manifests(
                resp_no_proxy.run_manifest.as_ref().unwrap(),
                r.run_manifest.as_ref().unwrap(),
            );
            assert!(diffs
                .iter()
                .any(|d| d.contains("Valuation currency changed")));
        }
    }

    #[tokio::test]
    async fn verified_sectors_metadata_tag_split_jpy_fx_cash_proposal_and_three_term_fx_pnl() {
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let mat = TimeSeriesMatrix {
            dates: vec![d1, d2],
            columns: vec![
                "PLTR".into(),
                "GOOG".into(),
                "CRWD".into(),
                "ARM".into(),
                "MU".into(),
                "ZZZZX".into(),
                "JPYUSD=X".into(),
                "USDJPY=X".into(),
            ],
            rows: vec![
                vec![60.0, 180.0, 350.0, 140.0, 100.0, 50.0, 0.0066666667, 150.0],
                vec![66.0, 189.0, 367.5, 154.0, 110.0, 52.0, 0.00625, 160.0],
            ],
        };
        let market = StubMarket { matrix: mat };
        let now = Utc::now();
        let mk_pos = |id: &str,
                      ticker: &str,
                      qty: f64,
                      ac: AssetClass,
                      tags: Vec<String>|
         -> PositionContext {
            PositionContext {
                portfolio_id: "pf_cls".into(),
                portfolio_name: "Classification & FX Test".into(),
                portfolio_tags: vec!["#Household#partial#actual-units#2026-12-12".into()],
                position: PositionRecord {
                    position_id: id.into(),
                    instrument_id: None,
                    instrument_name: ticker.into(),
                    ticker: ticker.into(),
                    isin: None,
                    exchange: None,
                    asset_class: ac,
                    input_mode: PositionInputMode::Shares,
                    quantity: qty,
                    unit_multiplier: 1.0,
                    quotation_convention: None,
                    currency: "USD".into(),
                    avg_acquisition_price: None,
                    original_investment_amount: None,
                    acquisition_date: None,
                    manual_price: None,
                    manual_market_value: None,
                    manual_valuation_date: None,
                    account: Some("Test Acct".into()),
                    brokerage: None,
                    owner_label: Some("Personal".into()),
                    tax_wrapper: Some("Taxable".into()),
                    liquidity_tier: None,
                    tags,
                    notes: String::new(),
                    data_source: None,
                    valuation_method: ValuationMethod::DirectMarket,
                    risk_proxy: None,
                    tax_lots: vec![],
                    is_liability: false,
                    source_portfolio_id: None,
                    source_portfolio_ids: Vec::new(),
                    source_position_ids: Vec::new(),
                    lineage_key: None,
                    updated_at: now,
                },
                lineage_note: None,
                units_recorded_on: None,
            }
        };

        let items = vec![
            mk_pos(
                "p_pltr",
                "PLTR",
                10.0,
                AssetClass::UsEquity,
                vec!["AI".into()],
            ),
            mk_pos(
                "p_goog",
                "GOOG",
                5.0,
                AssetClass::UsEquity,
                vec!["AI".into()],
            ),
            mk_pos(
                "p_crwd",
                "CRWD",
                2.0,
                AssetClass::UsEquity,
                vec!["Cybersecurity".into()],
            ),
            mk_pos(
                "p_arm",
                "ARM",
                4.0,
                AssetClass::UsEquity,
                vec!["Semiconductors".into()],
            ),
            mk_pos(
                "p_mu",
                "MU",
                8.0,
                AssetClass::UsEquity,
                vec!["Semiconductors".into()],
            ),
            mk_pos("p_unk", "ZZZZX", 3.0, AssetClass::UsEquity, vec![]),
            // Legacy JPYUSD=X cash workaround misclassified as UsEquity
            mk_pos(
                "p_jpy_workaround",
                "JPYUSD=X",
                500_000.0,
                AssetClass::UsEquity,
                vec![],
            ),
        ];

        let resp = evaluate_positions_mtm(
            &items,
            &[],
            &[],
            &market,
            &MtmOptions {
                reporting_currency: "JPY".into(),
                as_of_date: d2,
                scope_label: "Classification & FX Test".into(),
                scope_kind: "portfolio".into(),
                include_proxies: true,
                ..MtmOptions::default()
            },
        )
        .await
        .unwrap();

        // 1. Verified sectors populated for PLTR, GOOG, CRWD, ARM, MU with provenance; unknown preserved.
        for (tk, exp_sector, exp_country) in [
            ("PLTR", "Technology", "United States"),
            ("GOOG", "Communication Services", "United States"),
            ("CRWD", "Technology", "United States"),
            ("ARM", "Technology", "United Kingdom"),
            ("MU", "Technology", "United States"),
        ] {
            let vp = resp.positions.iter().find(|p| p.ticker == tk).unwrap();
            assert_eq!(vp.sector.as_deref(), Some(exp_sector), "sector for {tk}");
            assert_eq!(vp.country.as_deref(), Some(exp_country), "country for {tk}");
            assert_eq!(
                vp.classification_source.as_deref(),
                Some("verified_registry")
            );
            assert!(vp.classification_date.is_some());
        }
        let unk = resp.positions.iter().find(|p| p.ticker == "ZZZZX").unwrap();
        assert_eq!(unk.sector, None, "genuine unknown must not be fabricated");

        // 2. Operational metadata tags separated from investment themes
        let pltr = resp.positions.iter().find(|p| p.ticker == "PLTR").unwrap();
        assert_eq!(pltr.tags, vec!["AI".to_string()]);
        assert!(pltr.metadata_tags.iter().any(|t| t == "Household"));
        assert!(pltr.metadata_tags.iter().any(|t| t == "2026-12-12"));
        assert!(resp
            .by_tag_overlapping
            .iter()
            .all(|b| !b.key.contains('#') && b.key != "Household" && b.key != "2026-12-12"));

        // 3. Legacy JPYUSD=X workaround produces non-destructive CASH-JPY proposal
        assert_eq!(resp.legacy_reclassification_proposals.len(), 1);
        let prop = &resp.legacy_reclassification_proposals[0];
        assert_eq!(prop.current_ticker, "JPYUSD=X");
        assert_eq!(prop.proposed_ticker, "CASH-JPY");
        assert_eq!(prop.proposed_asset_class, AssetClass::Cash);
        assert_eq!(prop.proposed_currency, "JPY");
        assert_eq!(prop.proposed_input_mode, PositionInputMode::MonetaryBalance);

        // 4. Exact 3-term daily P&L reconciliation (PLTR: 10 sh $60->$66, USDJPY 150->160)
        //    local = 10*(66-60)*150 = +9,000 JPY
        //    fx    = 10*60*(160-150) = +6,000 JPY
        //    cross = 10*(66-60)*(160-150) = +600 JPY
        //    total = 10*66*160 - 10*60*150 = 105,600 - 90,000 = +15,600 JPY
        assert!((pltr.daily_local_pnl_reporting.unwrap() - 9_000.0).abs() < 1e-6);
        assert!((pltr.daily_fx_pnl_reporting.unwrap() - 6_000.0).abs() < 1e-6);
        assert!((pltr.daily_cross_pnl_reporting.unwrap() - 600.0).abs() < 1e-6);
        assert!((pltr.daily_pnl_reporting.unwrap() - 15_600.0).abs() < 1e-6);
        let tot = resp.daily_pnl.unwrap();
        let sum3 = resp.daily_local_pnl.unwrap()
            + resp.daily_fx_pnl.unwrap()
            + resp.daily_cross_pnl.unwrap();
        assert!(
            (tot - sum3).abs() < 1e-6,
            "portfolio 3-term identity: {tot} vs {sum3}"
        );
    }

    use crate::test_market::{day, FactsMarket};

    fn holding(ticker: &str, quantity: f64, currency: &str) -> PositionContext {
        let mut position = PositionRecord::from_legacy_entry(
            "pf",
            ticker,
            quantity,
            nami_core::schemas::PortfolioHoldingsMode::Shares,
            None,
            Some("Main"),
            Utc::now(),
        );
        position.position_id = format!("{ticker}:{quantity}");
        position.currency = currency.to_string();
        PositionContext {
            portfolio_id: "pf".to_string(),
            portfolio_name: "Main".to_string(),
            portfolio_tags: Vec::new(),
            position,
            lineage_note: None,
            units_recorded_on: None,
        }
    }

    async fn value_on(
        items: &[PositionContext],
        market: &FactsMarket,
        as_of: &str,
    ) -> PortfolioValuationResponse {
        let opts = MtmOptions {
            reporting_currency: "USD".to_string(),
            as_of_date: day(as_of),
            ..Default::default()
        };
        evaluate_positions_mtm(items, &[], &[], market, &opts)
            .await
            .unwrap()
    }

    fn london() -> FactsMarket {
        FactsMarket::default()
            .with_closes("BP.L", &[("2026-12-18", 550.0), ("2026-12-21", 560.0)])
            .with_closes("VUSA.L", &[("2026-12-18", 99.0), ("2026-12-21", 100.0)])
            .with_closes("CSPX.L", &[("2026-12-18", 770.0), ("2026-12-21", 774.0)])
            .with_closes("7203.T", &[("2026-12-18", 3000.0), ("2026-12-21", 3100.0)])
            .with_closes("GBPUSD=X", &[("2026-12-18", 1.30), ("2026-12-21", 1.35)])
            .with_closes("USDJPY=X", &[("2026-12-18", 150.0), ("2026-12-21", 155.0)])
            .quoted_in("BP.L", "GBp")
            .quoted_in("VUSA.L", "GBP")
            .quoted_in("CSPX.L", "USD")
    }

    #[tokio::test]
    async fn market_value_uses_the_provider_quote_currency_whatever_the_position_says() {
        // (ticker, position currency, price in that currency, USD value of 10 units, USD day P&L)
        let cases = [
            ("BP.L", "GBP", 5.6, 75.6, 75.6 - 71.5),
            ("VUSA.L", "GBP", 100.0, 1350.0, 1350.0 - 1287.0),
            ("CSPX.L", "USD", 774.0, 7740.0, 40.0),
            ("CSPX.L", "GBP", 774.0 / 1.35, 7740.0, 40.0),
            // A holding saved with the default currency is still priced in yen.
            ("7203.T", "USD", 20.0, 200.0, 0.0),
        ];
        for (ticker, currency, price, usd, day_pnl) in cases {
            let val = value_on(&[holding(ticker, 10.0, currency)], &london(), "2026-12-21").await;
            let pos = &val.positions[0];
            let near = |got: Option<f64>, want: f64| {
                assert!(
                    got.is_some_and(|g| (g - want).abs() < 1e-9),
                    "{ticker} held in {currency}: {got:?} vs {want}"
                );
            };
            near(pos.reporting_market_value, usd);
            near(pos.current_price_local, price);
            near(pos.daily_pnl_reporting, day_pnl);
            assert_eq!(pos.original_currency, currency);
            assert!(val.data_complete);
        }

        let unknown = value_on(
            &[holding("CSPX.L", 10.0, "GBP")],
            &london().unreachable("CSPX.L"),
            "2026-12-21",
        )
        .await;
        assert_eq!(unknown.positions[0].reporting_market_value, None);
        assert!(!unknown.data_complete);
    }

    #[tokio::test]
    async fn typed_price_of_a_pence_line_reports_its_local_price_in_pounds() {
        for (ticker, typed, unit, pounds) in [
            ("BP.L", 560.0, Some("GBp"), 5.6),
            ("VUSA.L", 100.0, None, 100.0),
            ("CSPX.L", 570.0, None, 570.0),
        ] {
            let mut item = holding(ticker, 10.0, "GBP");
            item.position.manual_price = Some(typed);
            let val = value_on(&[item], &london(), "2026-12-21").await;
            let pos = &val.positions[0];
            assert_eq!(pos.manual_price_unit.as_deref(), unit, "{ticker}");
            assert!((pos.current_price_local.unwrap() - pounds).abs() < 1e-9);
            let usd = pounds * 10.0 * 1.35;
            assert!((pos.reporting_market_value.unwrap() - usd).abs() < 1e-9);
        }
    }

    #[tokio::test]
    async fn a_local_holiday_does_not_repeat_the_previous_sessions_gain() {
        // Tokyo was shut on Monday 2026-11-23 while New York traded.
        let market = FactsMarket::default()
            .with_closes(
                "7203.T",
                &[
                    ("2026-11-19", 3000.0),
                    ("2026-11-20", 3150.0),
                    ("2026-11-24", 3150.0),
                ],
            )
            .with_closes(
                "USDJPY=X",
                &[
                    ("2026-11-19", 150.0),
                    ("2026-11-20", 150.0),
                    ("2026-11-23", 140.0),
                    ("2026-11-24", 140.0),
                ],
            );
        for (as_of, price_pnl, fx_pnl) in [
            ("2026-11-20", 100.0, 0.0),
            ("2026-11-23", 0.0, 315_000.0 / 140.0 - 2100.0),
            ("2026-11-24", 0.0, 0.0),
        ] {
            let val = value_on(&[holding("7203.T", 100.0, "JPY")], &market, as_of).await;
            let pos = &val.positions[0];
            let price = pos.daily_local_pnl_reporting.unwrap();
            let fx = pos.daily_fx_pnl_reporting.unwrap();
            assert!((price - price_pnl).abs() < 1e-9, "{as_of}: price {price}");
            assert!((fx - fx_pnl).abs() < 1e-9, "{as_of}: fx {fx}");
        }
    }

    #[tokio::test]
    async fn split_after_the_recorded_date_is_named_and_the_quantity_left_alone() {
        let market = FactsMarket::default()
            .with_closes("NVDA", &[("2024-07-01", 124.0)])
            .with_split("NVDA", "2024-06-10", 10.0, 1.0);
        for (recorded, warned) in [
            (Some("2024-05-31"), true),
            (Some("2024-06-10"), false),
            (None, false),
        ] {
            let mut item = holding("NVDA", 100.0, "USD");
            item.units_recorded_on = recorded.map(day);
            let val = value_on(&[item], &market, "2024-07-01").await;
            assert_eq!(val.nav, 12_400.0, "the number itself never changes");
            let note = val.warnings.iter().find(|w| w.contains("NVDA"));
            assert_eq!(note.is_some(), warned, "{recorded:?}: {:?}", val.warnings);
            if let Some(note) = note {
                assert!(
                    note.contains("10-for-1") && note.contains("2024-06-10"),
                    "{note}"
                );
                assert!(val.run_manifest.unwrap().assumptions.contains(note));
            }
        }

        let mut item = holding("NVDA", 100.0, "USD");
        item.units_recorded_on = Some(day("2024-05-31"));
        let val = value_on(&[item], &market.unreachable("NVDA"), "2024-07-01").await;
        assert!(val.warnings.iter().any(|w| w.contains("Could not check")));
    }

    #[tokio::test]
    async fn position_valued_through_an_old_fx_rate_counts_as_stale() {
        let market = FactsMarket::default()
            .with_closes("7203.T", &[("2026-12-21", 3000.0)])
            .with_closes("USDJPY=X", &[("2026-12-10", 150.0)]);
        let val = value_on(&[holding("7203.T", 100.0, "JPY")], &market, "2026-12-21").await;
        assert_eq!(val.positions[0].pricing_status, PricingStatus::Stale);
        assert_eq!(val.coverage.stale_price_count, 1);
        let affected = val.run_manifest.unwrap().affected_instruments;
        assert_eq!(affected[0].status, "stale_fx");
    }
}
