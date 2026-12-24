use std::collections::{BTreeSet, HashMap};

use chrono::NaiveDate;
use indexmap::IndexMap;

use nami_core::errors::{NamiError, Result};
use nami_core::portfolio::CASH_TICKER;
use nami_core::schemas::MarkResult;
use nami_core::traits::MarketDataProvider;

use crate::fx::resolve_quote_units;
pub use crate::fx::{currency_for_ticker, fx_pair_for_currency, major_currency, minor_unit_scale};

pub const MARK_LOOKBACK_DAYS: i64 = 10;
pub const FX_LOOKBACK_DAYS: i64 = 10;
pub const MAX_STALENESS_DAYS: i64 = 7;

/// Fetch last valid daily close (`auto_adjust=false`) on or before `as_of` per ticker. The
/// close leaves dividends in but is restated for every later split, so it prices today's
/// share count, not the count held on a pre-split `as_of`.
/// Fails closed with `NamiError::MarkingUnavailable` on any missing or stale (`> 7d`) mark.
pub async fn fetch_marks(
    tickers: &[String],
    as_of: NaiveDate,
    market: &dyn MarketDataProvider,
) -> Result<IndexMap<String, (f64, NaiveDate)>> {
    let unique: Vec<String> = tickers
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique.is_empty() {
        return Ok(IndexMap::new());
    }

    let start = as_of
        .checked_sub_days(chrono::Days::new(MARK_LOOKBACK_DAYS as u64))
        .ok_or_else(|| NamiError::Validation(format!("Invalid as_of_date '{as_of}'.")))?;
    let end = as_of
        .checked_add_days(chrono::Days::new(1))
        .ok_or_else(|| NamiError::Validation(format!("Invalid as_of_date '{as_of}'.")))?; // exclusive end
    let prices = market
        .fetch_daily_prices(&unique, Some(start), Some(end), None, false)
        .await
        .map_err(|e| {
            NamiError::MarkingUnavailable(format!(
                "No price data to mark {unique:?} as-of {}: {e}",
                as_of.format("%Y-%m-%d")
            ))
        })?;

    let mut out = IndexMap::with_capacity(unique.len());
    for ticker in &unique {
        let Some(ci) = prices.col_index(ticker) else {
            return Err(NamiError::MarkingUnavailable(format!(
                "No price data to mark {ticker} as-of {}.",
                as_of.format("%Y-%m-%d")
            )));
        };

        let last_valid = prices
            .dates
            .iter()
            .zip(prices.rows.iter())
            .rev()
            .find_map(|(&d, row)| {
                if d <= as_of && row[ci].is_finite() {
                    Some((row[ci], d))
                } else {
                    None
                }
            });

        let Some((close, price_date)) = last_valid else {
            return Err(NamiError::MarkingUnavailable(format!(
                "No close for {ticker} on or before {}.",
                as_of.format("%Y-%m-%d")
            )));
        };

        if (as_of - price_date).num_days() > MAX_STALENESS_DAYS {
            return Err(NamiError::MarkingUnavailable(format!(
                "Stale mark for {ticker}: latest close {} is more than {MAX_STALENESS_DAYS} days before {}.",
                price_date.format("%Y-%m-%d"),
                as_of.format("%Y-%m-%d")
            )));
        }

        out.insert(ticker.clone(), (close, price_date));
    }

    Ok(out)
}

/// Fetch USD-per-unit FX rates (`auto_adjust=false`) on or before `as_of` for each major currency.
/// Always includes `"USD" => (1.0, as_of)`. Fails closed with `NamiError::MarkingUnavailable`
/// on unsupported currencies, missing closes, non-positive rates, or staleness `> 7` days.
pub async fn fetch_fx_to_usd(
    currencies: &[String],
    as_of: NaiveDate,
    market: &dyn MarketDataProvider,
) -> Result<IndexMap<String, (f64, NaiveDate)>> {
    let mut out = IndexMap::new();
    out.insert("USD".to_string(), (1.0, as_of));

    let need: Vec<String> = currencies
        .iter()
        .filter(|c| c.as_str() != "USD")
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if need.is_empty() {
        return Ok(out);
    }

    let mut unsupported = Vec::new();
    let mut pairs = Vec::with_capacity(need.len());
    for ccy in &need {
        match fx_pair_for_currency(ccy) {
            Ok(pair) => pairs.push((ccy.clone(), pair.0, pair.1)),
            Err(_) => unsupported.push(ccy.clone()),
        }
    }
    if !unsupported.is_empty() {
        return Err(NamiError::MarkingUnavailable(format!(
            "No FX pair configured for currencies: {unsupported:?}."
        )));
    }

    let symbols: Vec<String> = pairs.iter().map(|(_, sym, _)| (*sym).to_string()).collect();
    let start = as_of
        .checked_sub_days(chrono::Days::new(FX_LOOKBACK_DAYS as u64))
        .ok_or_else(|| NamiError::Validation(format!("Invalid as_of_date '{as_of}'.")))?;
    let end = as_of
        .checked_add_days(chrono::Days::new(1))
        .ok_or_else(|| NamiError::Validation(format!("Invalid as_of_date '{as_of}'.")))?;
    let prices = market
        .fetch_daily_prices(&symbols, Some(start), Some(end), None, false)
        .await
        .map_err(|e| {
            NamiError::MarkingUnavailable(format!(
                "FX rates unavailable for {need:?} as-of {}: {e}",
                as_of.format("%Y-%m-%d")
            ))
        })?;

    for (ccy, symbol, invert) in pairs {
        let Some(ci) = prices.col_index(symbol) else {
            return Err(NamiError::MarkingUnavailable(format!(
                "FX rate unavailable for {ccy} ({symbol}) as-of {}.",
                as_of.format("%Y-%m-%d")
            )));
        };

        let last_valid = prices
            .dates
            .iter()
            .zip(prices.rows.iter())
            .rev()
            .find_map(|(&d, row)| {
                if d <= as_of && row[ci].is_finite() {
                    Some((row[ci], d))
                } else {
                    None
                }
            });

        let Some((rate, fx_date)) = last_valid else {
            return Err(NamiError::MarkingUnavailable(format!(
                "No FX close for {ccy} on or before {}.",
                as_of.format("%Y-%m-%d")
            )));
        };

        if (as_of - fx_date).num_days() > MAX_STALENESS_DAYS {
            return Err(NamiError::MarkingUnavailable(format!(
                "Stale FX for {ccy}: latest rate {} is more than {MAX_STALENESS_DAYS} days before {}.",
                fx_date.format("%Y-%m-%d"),
                as_of.format("%Y-%m-%d")
            )));
        }

        if rate <= 0.0 || !rate.is_finite() {
            return Err(NamiError::MarkingUnavailable(format!(
                "Non-positive FX rate for {ccy}: {rate}."
            )));
        }

        let usd_per_unit = if invert { 1.0 / rate } else { rate };
        out.insert(ccy, (usd_per_unit, fx_date));
    }

    Ok(out)
}

/// Combine share quantities, marks, quote units, and USD-per-unit FX rates into a marked book.
/// Money is stated in `reporting_currency`, whose rate must be in `fx`; weights do not depend on it.
pub fn mark_positions(
    quantities: &IndexMap<String, f64>,
    marks: &IndexMap<String, (f64, NaiveDate)>,
    quote_units: &HashMap<String, String>,
    fx: &IndexMap<String, (f64, NaiveDate)>,
    reporting_currency: &str,
) -> Result<MarkResult> {
    let usd_per_reporting = if reporting_currency == "USD" {
        1.0
    } else {
        fx.get(reporting_currency)
            .map(|&(rate, _)| rate)
            .filter(|r| r.is_finite() && *r > 0.0)
            .ok_or_else(|| {
                NamiError::MarkingUnavailable(format!(
                    "Missing FX rate for reporting currency {reporting_currency}."
                ))
            })?
    };

    let mut position_values = IndexMap::with_capacity(quantities.len());
    let mut mark_prices = IndexMap::with_capacity(quantities.len());
    let mut price_date_by_ticker = IndexMap::with_capacity(quantities.len());
    let mut fx_rates = IndexMap::new();
    fx_rates.insert("USD".to_string(), 1.0);
    let mut fx_date_by_currency = IndexMap::new();

    for (ticker, &qty) in quantities {
        let Some(&(raw_close, price_date)) = marks.get(ticker) else {
            return Err(NamiError::MarkingUnavailable(format!(
                "Missing mark for {ticker}."
            )));
        };
        let (major, scale) = if ticker == CASH_TICKER {
            ("USD", 1.0)
        } else {
            let unit = quote_units.get(ticker).ok_or_else(|| {
                NamiError::MarkingUnavailable(format!("Missing quote currency for {ticker}."))
            })?;
            minor_unit_scale(unit)
        };
        let Some(&(usd_per_unit, fx_date)) = fx.get(major) else {
            return Err(NamiError::MarkingUnavailable(format!(
                "Missing FX rate for {major} (ticker {ticker})."
            )));
        };

        let mv = qty * raw_close * scale * usd_per_unit / usd_per_reporting;
        position_values.insert(ticker.clone(), mv);
        mark_prices.insert(ticker.clone(), raw_close);
        price_date_by_ticker.insert(ticker.clone(), price_date.format("%Y-%m-%d").to_string());
        fx_rates.insert(major.to_string(), usd_per_unit);
        fx_date_by_currency.insert(major.to_string(), fx_date.format("%Y-%m-%d").to_string());
    }

    if let Some(&(rate, date)) = fx.get(reporting_currency) {
        fx_rates.insert(reporting_currency.to_string(), rate);
        fx_date_by_currency
            .entry(reporting_currency.to_string())
            .or_insert_with(|| date.format("%Y-%m-%d").to_string());
    }

    let nav: f64 = position_values.values().sum();
    if !nav.is_finite() || nav <= 0.0 {
        return Err(NamiError::Validation(format!(
            "Portfolio NAV must be positive; got {nav}."
        )));
    }

    let mut weights = IndexMap::with_capacity(quantities.len());
    for ticker in quantities.keys() {
        weights.insert(ticker.clone(), position_values[ticker] / nav);
    }

    Ok(MarkResult {
        nav,
        weights,
        position_values,
        mark_prices,
        price_date_by_ticker,
        fx_rates,
        fx_date_by_currency,
        reporting_currency: reporting_currency.to_string(),
    })
}

/// End-to-end MTM valuation: fetches daily marks, the currency each is quoted in, and the as-of
/// FX rates those currencies need. Handles `CASH` natively at `1.0` on `as_of`; fails closed.
pub async fn mark_book(
    quantities: &IndexMap<String, f64>,
    as_of: NaiveDate,
    reporting_currency: &str,
    market: &dyn MarketDataProvider,
) -> Result<MarkResult> {
    let market_tickers: Vec<String> = quantities
        .keys()
        .filter(|t| t.as_str() != CASH_TICKER)
        .cloned()
        .collect();

    // Marks come first: the price response already names the quote currency, so the lookup
    // that follows normally costs nothing and FX is fetched only for currencies really used.
    let mut marks = fetch_marks(&market_tickers, as_of, market).await?;
    let quote_units = resolve_quote_units(&market_tickers, market).await?;
    let majors: Vec<String> = quote_units
        .values()
        .map(|unit| major_currency(unit).to_string())
        .chain((reporting_currency != "USD").then(|| reporting_currency.to_string()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let fx = fetch_fx_to_usd(&majors, as_of, market).await?;

    if quantities.contains_key(CASH_TICKER) {
        marks.insert(CASH_TICKER.to_string(), (1.0, as_of));
    }

    mark_positions(quantities, &marks, &quote_units, &fx, reporting_currency)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use nami_core::matrix::TimeSeriesMatrix;
    use std::sync::{Arc, Mutex};

    type DailyFetchFn = Box<
        dyn Fn(
                &[String],
                Option<NaiveDate>,
                Option<NaiveDate>,
                Option<usize>,
                bool,
            ) -> Result<TimeSeriesMatrix>
            + Send
            + Sync,
    >;

    struct StubDailyMarket {
        daily_fn: DailyFetchFn,
    }

    #[async_trait]
    impl MarketDataProvider for StubDailyMarket {
        async fn fetch_weekly_prices(
            &self,
            _tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            unreachable!("not used in marking tests")
        }

        async fn fetch_daily_prices(
            &self,
            tickers: &[String],
            start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            lookback_days: Option<usize>,
            auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            (self.daily_fn)(tickers, start, end, lookback_days, auto_adjust)
        }
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn mark_positions_handles_usd_cash_jpy_and_gbp_pence() {
        let as_of = d(2024, 1, 5);
        let mut qty = IndexMap::new();
        qty.insert("AAPL".to_string(), 10.0);
        qty.insert("7203.T".to_string(), 100.0);
        qty.insert("BP.L".to_string(), 10.0);
        qty.insert("CASH".to_string(), 500.0);

        let mut marks = IndexMap::new();
        marks.insert("AAPL".to_string(), (200.0, as_of));
        marks.insert("7203.T".to_string(), (3000.0, as_of));
        marks.insert("BP.L".to_string(), (500.0, as_of)); // 500p = £5.00
        marks.insert("CASH".to_string(), (1.0, as_of));

        let mut fx = IndexMap::new();
        fx.insert("USD".to_string(), (1.0, as_of));
        fx.insert("JPY".to_string(), (0.0064, as_of));
        fx.insert("GBP".to_string(), (1.25, as_of));

        let units = HashMap::from(
            [("AAPL", "USD"), ("7203.T", "JPY"), ("BP.L", "GBp")]
                .map(|(t, u)| (t.to_string(), u.to_string())),
        );
        let res = mark_positions(&qty, &marks, &units, &fx, "USD").unwrap();
        let expected_nav = 2000.0 + 1920.0 + 62.5 + 500.0;
        assert!((res.nav - expected_nav).abs() < 1e-9);
        assert!((res.position_values["BP.L"] - 62.5).abs() < 1e-9);
        assert!((res.position_values["CASH"] - 500.0).abs() < 1e-9);
        let w_sum: f64 = res.weights.values().sum();
        assert!((w_sum - 1.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn fetch_marks_uses_raw_close_and_rejects_stale_marks() {
        let seen_adjust = Arc::new(Mutex::new(None::<bool>));
        let sa = seen_adjust.clone();
        let market = StubDailyMarket {
            daily_fn: Box::new(move |_, _, _, _, auto_adjust| {
                *sa.lock().unwrap() = Some(auto_adjust);
                Ok(TimeSeriesMatrix {
                    dates: vec![d(2024, 1, 3), d(2024, 1, 5)],
                    columns: vec!["AAPL".to_string()],
                    rows: vec![vec![100.0], vec![102.0]],
                })
            }),
        };

        let marks = fetch_marks(&["AAPL".to_string()], d(2024, 1, 5), &market)
            .await
            .unwrap();
        assert_eq!(*seen_adjust.lock().unwrap(), Some(false));
        assert_eq!(marks["AAPL"], (102.0, d(2024, 1, 5)));

        // Staleness > 7 days fails closed
        let err = fetch_marks(&["AAPL".to_string()], d(2024, 1, 20), &market)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::MarkingUnavailable(_)));
        assert!(err.to_string().contains("Stale mark"));
    }

    #[tokio::test]
    async fn fetch_fx_inverts_jpy_and_rejects_non_positive() {
        let market = StubDailyMarket {
            daily_fn: Box::new(|_, _, _, _, auto_adjust| {
                assert!(!auto_adjust);
                Ok(TimeSeriesMatrix {
                    dates: vec![d(2024, 1, 5)],
                    columns: vec!["EURUSD=X".to_string(), "USDJPY=X".to_string()],
                    rows: vec![vec![1.09, 156.25]],
                })
            }),
        };
        let fx = fetch_fx_to_usd(
            &["JPY".to_string(), "EUR".to_string()],
            d(2024, 1, 5),
            &market,
        )
        .await
        .unwrap();
        assert!((fx["JPY"].0 - 1.0 / 156.25).abs() < 1e-12);
        assert!((fx["EUR"].0 - 1.09).abs() < 1e-12);
        assert!((fx["USD"].0 - 1.0).abs() < 1e-12);

        let bad_market = StubDailyMarket {
            daily_fn: Box::new(|_, _, _, _, _| {
                Ok(TimeSeriesMatrix {
                    dates: vec![d(2024, 1, 5)],
                    columns: vec!["USDJPY=X".to_string()],
                    rows: vec![vec![0.0]],
                })
            }),
        };
        let err = fetch_fx_to_usd(&["JPY".to_string()], d(2024, 1, 5), &bad_market)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::MarkingUnavailable(_)));
    }

    #[tokio::test]
    async fn mark_book_excludes_cash_and_marks_mixed_currencies_concurrently() {
        let seen_tickers = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let st = seen_tickers.clone();
        let market = StubDailyMarket {
            daily_fn: Box::new(move |tickers, _, _, _, _| {
                st.lock().unwrap().push(tickers.to_vec());
                let mut cols = Vec::new();
                let mut vals = Vec::new();
                for t in tickers {
                    cols.push(t.clone());
                    let v = match t.as_str() {
                        "AAPL" => 200.0,
                        "7203.T" => 3000.0,
                        "USDJPY=X" => 156.25,
                        other => panic!("unexpected ticker requested: {other}"),
                    };
                    vals.push(v);
                }
                Ok(TimeSeriesMatrix {
                    dates: vec![d(2024, 1, 5)],
                    columns: cols,
                    rows: vec![vals],
                })
            }),
        };

        let mut qty = IndexMap::new();
        qty.insert("AAPL".to_string(), 10.0);
        qty.insert("7203.T".to_string(), 100.0);
        qty.insert("CASH".to_string(), 1000.0);

        let mr = mark_book(&qty, d(2024, 1, 5), "USD", &market)
            .await
            .unwrap();
        let expected = 200.0 * 10.0 + 3000.0 * 100.0 / 156.25 + 1000.0;
        assert!((mr.nav - expected).abs() < 1e-9);
        assert!((mr.mark_prices["CASH"] - 1.0).abs() < 1e-12);
        // CASH must never be passed to market data provider
        for batch in seen_tickers.lock().unwrap().iter() {
            assert!(!batch.iter().any(|t| t == "CASH"));
        }
    }

    #[tokio::test]
    async fn mark_book_japan_plus_cash_and_stale_fx_guard() {
        let market = StubDailyMarket {
            daily_fn: Box::new(|tickers, _, _, _, _| {
                let mut cols = Vec::new();
                let mut vals = Vec::new();
                for t in tickers {
                    cols.push(t.clone());
                    vals.push(if t == "7203.T" { 3000.0 } else { 150.0 });
                }
                Ok(TimeSeriesMatrix {
                    dates: vec![d(2024, 1, 5)],
                    columns: cols,
                    rows: vec![vals],
                })
            }),
        };

        let mut qty = IndexMap::new();
        qty.insert("7203.T".to_string(), 100.0);
        qty.insert("CASH".to_string(), 500.0);
        let mr = mark_book(&qty, d(2024, 1, 5), "USD", &market)
            .await
            .unwrap();
        assert!((mr.nav - (100.0 * 3000.0 / 150.0 + 500.0)).abs() < 1e-9);
        assert!((mr.fx_rates["USD"] - 1.0).abs() < 1e-12);

        // Stale FX (> 7 days) fails closed
        let err = fetch_fx_to_usd(&["JPY".to_string()], d(2024, 1, 20), &market)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::MarkingUnavailable(_)));
        assert!(err.to_string().contains("Stale FX"));
    }

    #[tokio::test]
    async fn mark_book_prices_london_lines_in_the_currency_the_provider_quotes() {
        let london = || {
            crate::test_market::FactsMarket::default()
                .with_closes("BP.L", &[("2026-12-21", 557.6)])
                .with_closes("VUSA.L", &[("2026-12-21", 100.0)])
                .with_closes("CSPX.L", &[("2026-12-21", 774.0)])
                .with_closes("GBPUSD=X", &[("2026-12-21", 1.35)])
        };
        let named = london()
            .quoted_in("BP.L", "GBp")
            .quoted_in("VUSA.L", "GBP")
            .quoted_in("CSPX.L", "USD");
        let qty: IndexMap<String, f64> = ["BP.L", "VUSA.L", "CSPX.L"]
            .map(|t| (t.to_string(), 10.0))
            .into_iter()
            .collect();

        let marked = mark_book(&qty, d(2026, 12, 21), "USD", &named)
            .await
            .unwrap();
        for (ticker, usd) in [("BP.L", 75.276), ("VUSA.L", 1350.0), ("CSPX.L", 7740.0)] {
            let got = marked.position_values[ticker];
            assert!((got - usd).abs() < 1e-9, "{ticker}: {got}");
        }

        // The suffix still decides when the provider names no currency.
        let bp = IndexMap::from([("BP.L".to_string(), 10.0)]);
        let unnamed = mark_book(&bp, d(2026, 12, 21), "USD", &london())
            .await
            .unwrap();
        assert!((unnamed.nav - 75.276).abs() < 1e-9);

        let err = mark_book(&bp, d(2026, 12, 21), "USD", &named.unreachable("BP.L"))
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::MarkingUnavailable(_)), "{err}");
    }
}
