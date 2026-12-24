use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{Duration, NaiveDate};

use nami_core::errors::{NamiError, Result};
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::traits::MarketDataProvider;

/// Supported baseline reporting & holding currencies (extensible via manual FX overrides).
pub const SUPPORTED_CURRENCIES: [&str; 9] = [
    "USD", "JPY", "SGD", "HKD", "EUR", "GBP", "CAD", "AUD", "CHF",
];

/// Infer quote-currency unit from a Yahoo exchange suffix. A fallback only: use
/// [`resolve_quote_units`] wherever a market data provider is at hand.
/// Returns `"GBp"` (London pence = 0.01 GBP) for `.L`, major codes for known exchanges,
/// and `"USD"` for no suffix or unknown suffixes (logging a warning on unknown suffixes).
pub fn currency_for_ticker(ticker: &str) -> &'static str {
    if let Some((_, raw_suffix)) = ticker.rsplit_once('.') {
        let suffix = raw_suffix.to_ascii_uppercase();
        match suffix.as_str() {
            "T" => "JPY",
            "HK" => "HKD",
            "SI" => "SGD",
            "TO" => "CAD",
            "AX" => "AUD",
            "SW" => "CHF",
            "PA" | "DE" | "AS" | "MI" => "EUR",
            "L" => "GBp",
            other => {
                tracing::warn!("Unknown exchange suffix '.{other}' for {ticker}; assuming USD.");
                "USD"
            }
        }
    } else {
        "USD"
    }
}

/// Unit each ticker is quoted in. The provider's own answer wins, because one exchange lists
/// pounds, pence and dollars side by side (`.L`); the suffix decides only when it names none.
/// Fails closed when a ticker could not be looked up.
pub async fn resolve_quote_units(
    tickers: &[String],
    market: &dyn MarketDataProvider,
) -> Result<HashMap<String, String>> {
    let reported = market.fetch_quote_currencies(tickers).await;
    tickers
        .iter()
        .map(|t| {
            let unit = quote_unit(t, reported.get(t)).ok_or_else(|| {
                NamiError::MarkingUnavailable(format!(
                    "The quote currency of {t} could not be confirmed with the market data provider."
                ))
            })?;
            Ok((t.clone(), unit))
        })
        .collect()
}

/// `reported` is the ticker's entry in `fetch_quote_currencies`; `None` when it had none.
pub(crate) fn quote_unit(ticker: &str, reported: Option<&Option<String>>) -> Option<String> {
    Some(match reported? {
        Some(unit) => unit.clone(),
        None => currency_for_ticker(ticker).to_string(),
    })
}

/// Resolve a quote unit into `(major_currency, price_scale_to_major)`.
/// `"GBp"` maps to `("GBP", 0.01)`; all other units map to `(unit, 1.0)`.
pub fn minor_unit_scale(unit: &str) -> (&str, f64) {
    if unit == "GBp" {
        ("GBP", 0.01)
    } else {
        (unit, 1.0)
    }
}

/// Major currency for a quote unit (`"GBp"` -> `"GBP"`, identity otherwise).
pub fn major_currency(unit: &str) -> &str {
    minor_unit_scale(unit).0
}

/// Yahoo FX symbol and invert flag for a major currency to convert into USD per 1 unit.
/// `invert == true` means Yahoo quotes units-per-USD (e.g. `USDJPY=X`), so USD-per-unit is `1.0 / px`.
pub fn fx_pair_for_currency(major: &str) -> Result<(&'static str, bool)> {
    match major {
        "JPY" => Ok(("USDJPY=X", true)),
        "HKD" => Ok(("USDHKD=X", true)),
        "SGD" => Ok(("USDSGD=X", true)),
        "CAD" => Ok(("USDCAD=X", true)),
        "CHF" => Ok(("USDCHF=X", true)),
        "EUR" => Ok(("EURUSD=X", false)),
        "GBP" => Ok(("GBPUSD=X", false)),
        "AUD" => Ok(("AUDUSD=X", false)),
        other => Err(NamiError::MarkingUnavailable(format!(
            "No FX pair configured for currency: {other}."
        ))),
    }
}

/// Cross-currency conversion factor converting 1 unit of `from_ccy` into `to_ccy`,
/// given a map of `major_currency -> usd_per_unit` (with `"USD" => 1.0`).
pub fn cross_fx_rate(
    from_ccy: &str,
    to_ccy: &str,
    usd_per_unit: &HashMap<String, f64>,
) -> Option<f64> {
    let from = major_currency(from_ccy).to_ascii_uppercase();
    let to = major_currency(to_ccy).to_ascii_uppercase();
    if from == to {
        return Some(1.0);
    }
    let from_usd = if from == "USD" {
        1.0
    } else {
        *usd_per_unit.get(&from)?
    };
    let to_usd = if to == "USD" {
        1.0
    } else {
        *usd_per_unit.get(&to)?
    };
    if from_usd.is_finite() && from_usd > 0.0 && to_usd.is_finite() && to_usd > 0.0 {
        Some(from_usd / to_usd)
    } else {
        None
    }
}

/// Convert local-currency weekly ticker returns into USD weekly returns by compounding:
/// `r_usd = (1 + r_local) * (1 + r_fx) - 1`.
///
/// - Zero FX calls when the matrix is empty or every ticker is USD.
/// - Batches all needed FX pairs into a single `fetch_weekly_prices` call.
/// - Aligns FX returns by exact `NaiveDate` with NO forward-fill (missing FX bars become `NaN`).
/// - Fails closed with `NamiError::MarkingUnavailable` if any needed FX series is unavailable.
pub async fn convert_weekly_returns_to_usd(
    local_returns: &TimeSeriesMatrix,
    market: &dyn MarketDataProvider,
    end: Option<NaiveDate>,
) -> Result<TimeSeriesMatrix> {
    if local_returns.is_empty() {
        return Ok(local_returns.clone());
    }

    let units = resolve_quote_units(&local_returns.columns, market).await?;
    let majors_by_col: Vec<String> = local_returns
        .columns
        .iter()
        .map(|t| major_currency(&units[t]).to_string())
        .collect();

    let needed: BTreeSet<String> = majors_by_col
        .iter()
        .filter(|m| m.as_str() != "USD")
        .cloned()
        .collect();

    if needed.is_empty() {
        return Ok(local_returns.clone());
    }

    let mut pairs: BTreeMap<String, (&'static str, bool)> = BTreeMap::new();
    let mut symbols: Vec<String> = Vec::with_capacity(needed.len());
    for major in &needed {
        let pair = fx_pair_for_currency(major)?;
        symbols.push(pair.0.to_string());
        pairs.insert(major.clone(), pair);
    }

    let min_date = *local_returns
        .dates
        .iter()
        .min()
        .expect("non-empty matrix has dates");
    let start = Some(min_date - Duration::days(7));

    let fx_prices = market
        .fetch_weekly_prices(&symbols, start, end, None)
        .await
        .map_err(|e| {
            let needed_list: Vec<&str> = needed.iter().map(String::as_str).collect();
            NamiError::MarkingUnavailable(format!(
                "FX series unavailable for {needed_list:?}; cannot convert weekly returns to USD: {e}"
            ))
        })?;

    let mut fx_returns_by_major: HashMap<String, HashMap<NaiveDate, f64>> =
        HashMap::with_capacity(needed.len());

    for (major, (symbol, invert)) in &pairs {
        let col_vals = fx_prices.col_values(symbol);
        let Some(raw_vals) = col_vals else {
            let mut affected: Vec<String> = local_returns
                .columns
                .iter()
                .zip(majors_by_col.iter())
                .filter(|(_, m)| m.as_str() == major.as_str())
                .map(|(t, _)| t.clone())
                .collect();
            affected.sort();
            return Err(NamiError::MarkingUnavailable(format!(
                "FX series unavailable for {major} ({symbol}); cannot convert {affected:?} weekly returns to USD."
            )));
        };

        if !raw_vals.iter().any(|v| v.is_finite()) {
            let mut affected: Vec<String> = local_returns
                .columns
                .iter()
                .zip(majors_by_col.iter())
                .filter(|(_, m)| m.as_str() == major.as_str())
                .map(|(t, _)| t.clone())
                .collect();
            affected.sort();
            return Err(NamiError::MarkingUnavailable(format!(
                "FX series unavailable for {major} ({symbol}); cannot convert {affected:?} weekly returns to USD."
            )));
        }

        // Convert to USD-per-unit series, then compute weekly pct_change (no ffill).
        let rate_rows: Vec<Vec<f64>> = raw_vals
            .into_iter()
            .map(|px| {
                let rate = if !px.is_finite() {
                    f64::NAN
                } else if *invert {
                    if px == 0.0 {
                        f64::NAN
                    } else {
                        1.0 / px
                    }
                } else {
                    px
                };
                vec![rate]
            })
            .collect();

        let rate_matrix = TimeSeriesMatrix {
            dates: fx_prices.dates.clone(),
            columns: vec![(*symbol).to_string()],
            rows: rate_rows,
        };
        let fx_ret_matrix = rate_matrix.pct_change_weekly();
        let mut by_date: HashMap<NaiveDate, f64> = HashMap::with_capacity(fx_ret_matrix.n_rows());
        for (d, row) in fx_ret_matrix.dates.iter().zip(fx_ret_matrix.rows.iter()) {
            if row[0].is_finite() {
                by_date.insert(*d, row[0]);
            }
        }
        fx_returns_by_major.insert(major.clone(), by_date);
    }

    let mut out_rows = local_returns.rows.clone();
    for (ri, date) in local_returns.dates.iter().enumerate() {
        for (ci, major) in majors_by_col.iter().enumerate() {
            if major == "USD" {
                continue;
            }
            let r_local = out_rows[ri][ci];
            let r_fx = fx_returns_by_major
                .get(major)
                .and_then(|m| m.get(date).copied())
                .unwrap_or(f64::NAN);
            out_rows[ri][ci] = if r_local.is_finite() && r_fx.is_finite() {
                (1.0 + r_local) * (1.0 + r_fx) - 1.0
            } else {
                f64::NAN
            };
        }
    }

    Ok(TimeSeriesMatrix {
        dates: local_returns.dates.clone(),
        columns: local_returns.columns.clone(),
        rows: out_rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};

    type WeeklyFetchFn = Box<
        dyn Fn(
                &[String],
                Option<NaiveDate>,
                Option<NaiveDate>,
                Option<usize>,
            ) -> Result<TimeSeriesMatrix>
            + Send
            + Sync,
    >;

    struct StubMarket {
        weekly_fn: WeeklyFetchFn,
    }

    #[async_trait]
    impl MarketDataProvider for StubMarket {
        async fn fetch_weekly_prices(
            &self,
            tickers: &[String],
            start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            (self.weekly_fn)(tickers, start, end, lookback_weeks)
        }

        async fn fetch_daily_prices(
            &self,
            _tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_days: Option<usize>,
            _auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            unreachable!("not used in fx tests")
        }
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn suffix_minor_unit_and_fx_pair_maps_match_spec() {
        assert_eq!(currency_for_ticker("AAPL"), "USD");
        assert_eq!(currency_for_ticker("7203.T"), "JPY");
        assert_eq!(currency_for_ticker("0700.HK"), "HKD");
        assert_eq!(currency_for_ticker("D05.SI"), "SGD");
        assert_eq!(currency_for_ticker("RY.TO"), "CAD");
        assert_eq!(currency_for_ticker("NESN.SW"), "CHF");
        assert_eq!(currency_for_ticker("AIR.PA"), "EUR");
        assert_eq!(currency_for_ticker("SAP.DE"), "EUR");
        assert_eq!(currency_for_ticker("ASML.AS"), "EUR");
        assert_eq!(currency_for_ticker("ENI.MI"), "EUR");
        assert_eq!(currency_for_ticker("BP.L"), "GBp");
        assert_eq!(currency_for_ticker("FOO.ZZ"), "USD");

        assert_eq!(minor_unit_scale("GBp"), ("GBP", 0.01));
        assert_eq!(minor_unit_scale("JPY"), ("JPY", 1.0));
        assert_eq!(major_currency("GBp"), "GBP");

        assert_eq!(fx_pair_for_currency("JPY").unwrap(), ("USDJPY=X", true));
        assert_eq!(fx_pair_for_currency("HKD").unwrap(), ("USDHKD=X", true));
        assert_eq!(fx_pair_for_currency("SGD").unwrap(), ("USDSGD=X", true));
        assert_eq!(fx_pair_for_currency("CAD").unwrap(), ("USDCAD=X", true));
        assert_eq!(fx_pair_for_currency("CHF").unwrap(), ("USDCHF=X", true));
        assert_eq!(fx_pair_for_currency("EUR").unwrap(), ("EURUSD=X", false));
        assert_eq!(fx_pair_for_currency("GBP").unwrap(), ("GBPUSD=X", false));
        assert!(matches!(
            fx_pair_for_currency("BRL"),
            Err(NamiError::MarkingUnavailable(_))
        ));
    }

    #[tokio::test]
    async fn all_usd_book_makes_zero_fx_calls() {
        let market = StubMarket {
            weekly_fn: Box::new(|_, _, _, _| panic!("FX fetch must not run for all-USD book")),
        };
        let local = TimeSeriesMatrix {
            dates: vec![d(2024, 1, 8)],
            columns: vec!["AAPL".to_string(), "MSFT".to_string()],
            rows: vec![vec![0.01, -0.02]],
        };
        let out = convert_weekly_returns_to_usd(&local, &market, None)
            .await
            .unwrap();
        assert_eq!(out.rows, local.rows);
    }

    #[tokio::test]
    async fn jpy_and_gbp_batch_compound_correctly_and_missing_bar_is_nan() {
        let captured = Arc::new(Mutex::new(
            None::<(Vec<String>, Option<NaiveDate>, Option<NaiveDate>)>,
        ));
        let cap_clone = captured.clone();

        let market = StubMarket {
            weekly_fn: Box::new(move |tickers, start, end, _| {
                *cap_clone.lock().unwrap() = Some((tickers.to_vec(), start, end));
                Ok(TimeSeriesMatrix {
                    dates: vec![d(2024, 1, 1), d(2024, 1, 8)],
                    columns: vec!["GBPUSD=X".to_string(), "USDJPY=X".to_string()],
                    rows: vec![vec![1.25, 100.0], vec![1.25 * 0.98, 1.0 / 0.0098]],
                })
            }),
        };

        let local = TimeSeriesMatrix {
            dates: vec![d(2024, 1, 8), d(2024, 1, 15)],
            columns: vec!["AAPL".to_string(), "7203.T".to_string(), "BP.L".to_string()],
            rows: vec![vec![0.03, 0.01, 0.01], vec![0.04, 0.02, 0.02]],
        };

        let end = Some(d(2024, 2, 1));
        let out = convert_weekly_returns_to_usd(&local, &market, end)
            .await
            .unwrap();

        let (syms, req_start, req_end) = captured.lock().unwrap().clone().unwrap();
        assert_eq!(syms, vec!["GBPUSD=X", "USDJPY=X"]);
        assert_eq!(req_start, Some(d(2024, 1, 1)));
        assert_eq!(req_end, end);

        // Week 1: AAPL unchanged, 7203.T = (1+0.01)*(1-0.02)-1 = -0.0102, BP.L = 1.01*0.98-1
        assert!((out.rows[0][0] - 0.03).abs() < 1e-12);
        assert!((out.rows[0][1] - (-0.0102)).abs() < 1e-12);
        assert!((out.rows[0][2] - (1.01 * 0.98 - 1.0)).abs() < 1e-12);

        // Week 2: no FX bar -> USD unchanged, non-USD becomes NaN (no ffill)
        assert!((out.rows[1][0] - 0.04).abs() < 1e-12);
        assert!(out.rows[1][1].is_nan());
        assert!(out.rows[1][2].is_nan());
    }

    #[tokio::test]
    async fn missing_fx_series_fails_closed_with_marking_unavailable() {
        let market = StubMarket {
            weekly_fn: Box::new(|_, _, _, _| Ok(TimeSeriesMatrix::empty())),
        };
        let local = TimeSeriesMatrix {
            dates: vec![d(2024, 1, 8)],
            columns: vec!["7203.T".to_string()],
            rows: vec![vec![0.01]],
        };
        let err = convert_weekly_returns_to_usd(&local, &market, None)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::MarkingUnavailable(_)));
        assert!(err.to_string().contains("FX series unavailable for JPY"));
    }

    /// One exchange lists pence, pound and dollar lines side by side, so only a line the provider
    /// quotes in sterling may pick up GBPUSD moves.
    #[tokio::test]
    async fn weekly_returns_convert_from_the_quoted_currency_not_the_suffix() {
        let weeks = [("2026-11-02", 1.0), ("2026-11-09", 1.1)];
        let market = crate::test_market::FactsMarket::default()
            .with_closes("GBPUSD=X", &weeks)
            .quoted_in("BP.L", "GBp")
            .quoted_in("VUSA.L", "GBP")
            .quoted_in("CSPX.L", "USD");
        let tickers = ["BP.L", "VUSA.L", "CSPX.L", "UNNAMED.L"].map(str::to_string);
        let local = TimeSeriesMatrix {
            dates: vec![crate::test_market::day("2026-11-09")],
            columns: tickers.to_vec(),
            rows: vec![vec![0.02; 4]],
        };
        let usd = convert_weekly_returns_to_usd(&local, &market, None)
            .await
            .unwrap();
        let with_fx = 1.02 * 1.1 - 1.0;
        for (got, want) in usd.rows[0].iter().zip([with_fx, with_fx, 0.02, with_fx]) {
            assert!((got - want).abs() < 1e-12, "{:?}", usd.rows[0]);
        }

        let err = convert_weekly_returns_to_usd(&local, &market.unreachable("CSPX.L"), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("CSPX.L"), "{err}");
    }
}
