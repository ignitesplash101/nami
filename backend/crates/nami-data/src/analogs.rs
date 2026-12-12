use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use chrono::Duration;
use futures_util::future::try_join_all;
use indexmap::IndexMap;
use tokio::sync::Semaphore;

use nami_core::errors::{NamiError, Result};
use nami_core::events::HistoricalEvent;
use nami_core::matrix::EventReturnsMatrix;
use nami_core::traits::MarketDataProvider;
use nami_core::universe::{factor_names, factor_tickers, FACTORS};

pub const EVENT_FETCH_MAX_CONCURRENCY: usize = 8;
/// Maximum calendar-day gap allowed between an event boundary and a factor's first/last
/// finite bar inside the window (absorbs futures/FX/equity holiday offsets while still
/// rejecting ETFs that launched mid-event).
pub const EVENT_BOUNDARY_MAX_GAP_DAYS: i64 = 7;

/// Fetch realized factor moves over a historical event's exact-day window.
/// Returns a vector ordered identically to `nami_core::universe::FACTORS`, computing each
/// column's period change from its own first and last finite trading bar inside the window
/// (preventing futures/FX/holiday outer-join rows from zeroing out equity ETFs) and using
/// each factor's configured [`nami_core::universe::FactorReturnUnit`].
pub async fn fetch_event_returns(
    event: &HistoricalEvent,
    market: &dyn MarketDataProvider,
) -> Result<Vec<f64>> {
    let tickers = factor_tickers();
    let yf_end = event.end_date + Duration::days(1); // exclusive end -> inclusive event.end_date
    let prices = market
        .fetch_daily_prices(&tickers, Some(event.start_date), Some(yf_end), None, true)
        .await?;

    if prices.is_empty() {
        return Ok(vec![f64::NAN; FACTORS.len()]);
    }

    let mut out = Vec::with_capacity(FACTORS.len());
    for factor in FACTORS {
        let ret = match prices.col_index(factor.ticker) {
            Some(ci) => {
                let first_obs = prices
                    .dates
                    .iter()
                    .zip(prices.rows.iter())
                    .find(|(_, row)| row[ci].is_finite())
                    .map(|(&dt, row)| (dt, row[ci]));
                let last_obs = prices
                    .dates
                    .iter()
                    .zip(prices.rows.iter())
                    .rev()
                    .find(|(_, row)| row[ci].is_finite())
                    .map(|(&dt, row)| (dt, row[ci]));

                match (first_obs, last_obs) {
                    (Some((d0, p0)), Some((d1, p1)))
                        if d0 < d1
                            && (d0 - event.start_date).num_days()
                                <= EVENT_BOUNDARY_MAX_GAP_DAYS
                            && (event.end_date - d1).num_days() <= EVENT_BOUNDARY_MAX_GAP_DAYS =>
                    {
                        factor.unit.period_change(p0, p1)
                    }
                    _ => f64::NAN,
                }
            }
            None => f64::NAN,
        };
        out.push(ret);
    }

    Ok(out)
}

/// Validate `event_ids` against non-empty, no-duplicate, and registry-membership invariants.
pub(crate) fn validate_event_ids(
    event_ids: &[String],
    registry: &IndexMap<String, HistoricalEvent>,
) -> Result<()> {
    if event_ids.is_empty() {
        return Err(NamiError::Validation(
            "event_ids must be non-empty".to_string(),
        ));
    }

    let mut seen: HashSet<&str> = HashSet::with_capacity(event_ids.len());
    let mut duplicates: BTreeSet<&str> = BTreeSet::new();
    for eid in event_ids {
        if !seen.insert(eid.as_str()) {
            duplicates.insert(eid.as_str());
        }
    }
    if !duplicates.is_empty() {
        let dups: Vec<&str> = duplicates.into_iter().collect();
        return Err(NamiError::Validation(format!(
            "duplicate event_ids: {dups:?}"
        )));
    }

    let unknown: Vec<&str> = event_ids
        .iter()
        .filter(|eid| !registry.contains_key(eid.as_str()))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(NamiError::Validation(format!(
            "unknown event_ids: {unknown:?}"
        )));
    }

    Ok(())
}

/// Fetch an `event_ids x factors` matrix of realized total returns across events.
/// Validates non-empty, no duplicates, and registry membership, then fetches up to 8
/// events concurrently while preserving exact input order.
pub async fn fetch_event_returns_matrix(
    event_ids: &[String],
    registry: &IndexMap<String, HistoricalEvent>,
    market: &dyn MarketDataProvider,
) -> Result<EventReturnsMatrix> {
    validate_event_ids(event_ids, registry)?;

    let concurrency = event_ids.len().clamp(1, EVENT_FETCH_MAX_CONCURRENCY);
    let sem = Arc::new(Semaphore::new(concurrency));
    let futs = event_ids.iter().map(|eid| {
        let ev = &registry[eid.as_str()];
        let sem = Arc::clone(&sem);
        async move {
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|e| NamiError::Internal(format!("Event fetch semaphore closed: {e}")))?;
            fetch_event_returns(ev, market).await
        }
    });
    let rows = try_join_all(futs).await?;

    Ok(EventReturnsMatrix {
        event_ids: event_ids.to_vec(),
        factors: factor_names(),
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::NaiveDate;
    use nami_core::matrix::TimeSeriesMatrix;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn make_event(id: &str, start: NaiveDate, end: NaiveDate) -> HistoricalEvent {
        HistoricalEvent {
            id: id.to_string(),
            name: id.to_string(),
            start_date: start,
            end_date: end,
            tags: vec!["pandemic".to_string()],
            description: "desc".to_string(),
        }
    }

    struct AnalogStubMarket {
        in_flight: Arc<AtomicUsize>,
        max_in_flight: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl MarketDataProvider for AnalogStubMarket {
        async fn fetch_weekly_prices(
            &self,
            _tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            unreachable!()
        }

        async fn fetch_daily_prices(
            &self,
            _tickers: &[String],
            start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            _lookback_days: Option<usize>,
            auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            assert!(auto_adjust);
            let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);

            let s = start.unwrap();
            let e = end.unwrap();
            assert!(e > s);
            // Return SPY, ^VIX, and ^TNX (with a holiday boundary row where SPY is NaN on row 0
            // to verify per-column boundary alignment + native unit transforms).
            let spy_end = if s == d(2020, 2, 19) { 70.0 } else { 90.0 };
            let vix_end = if s == d(2020, 2, 19) { 60.0 } else { 30.0 };
            let tnx_end = if s == d(2020, 2, 19) { 0.80 } else { 2.80 };
            let end_inclusive = e - Duration::days(1);
            Ok(TimeSeriesMatrix {
                dates: vec![s, s + Duration::days(1), end_inclusive],
                columns: vec!["SPY".to_string(), "^VIX".to_string(), "^TNX".to_string()],
                rows: vec![
                    vec![f64::NAN, 20.0, 1.80],
                    vec![100.0, 20.0, 1.80],
                    vec![spy_end, vix_end, tnx_end],
                ],
            })
        }
    }

    #[tokio::test]
    async fn fetches_event_matrix_preserving_order_and_uniform_returns() {
        let mut reg = IndexMap::new();
        reg.insert(
            "e1".to_string(),
            make_event("e1", d(2020, 2, 19), d(2020, 3, 23)),
        );
        reg.insert(
            "e2".to_string(),
            make_event("e2", d(2018, 10, 1), d(2018, 12, 24)),
        );

        let market = AnalogStubMarket {
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: Arc::new(AtomicUsize::new(0)),
        };

        // Pass in reverse order to verify exact order preservation
        let ids = vec!["e2".to_string(), "e1".to_string()];
        let mat = fetch_event_returns_matrix(&ids, &reg, &market)
            .await
            .unwrap();
        assert_eq!(mat.event_ids, ids);
        assert_eq!(mat.factors.len(), 28);

        let spy_idx = mat.factors.iter().position(|f| f == "SPY").unwrap();
        let vix_idx = mat.factors.iter().position(|f| f == "VIX").unwrap();
        let tnx_idx = mat.factors.iter().position(|f| f == "TNX").unwrap();
        let xlc_idx = mat.factors.iter().position(|f| f == "XLC").unwrap();

        // e2 (index 0): SPY 100->90 (-0.10, surviving row-0 holiday NaN),
        // VIX ln(30/20), TNX (2.80-1.80)/100 (+0.0100 = +100 bps), XLC missing (NaN)
        assert!((mat.rows[0][spy_idx] - (-0.10)).abs() < 1e-12);
        assert!((mat.rows[0][vix_idx] - (30.0_f64 / 20.0).ln()).abs() < 1e-12);
        assert!((mat.rows[0][tnx_idx] - 0.01).abs() < 1e-12);
        assert!(mat.rows[0][xlc_idx].is_nan());

        // e1 (index 1): SPY 100->70 (-0.30), VIX ln(60/20), TNX (0.80-1.80)/100 (-0.0100)
        assert!((mat.rows[1][spy_idx] - (-0.30)).abs() < 1e-12);
        assert!((mat.rows[1][vix_idx] - (60.0_f64 / 20.0).ln()).abs() < 1e-12);
        assert!((mat.rows[1][tnx_idx] - (-0.01)).abs() < 1e-12);
    }

    #[tokio::test]
    async fn validates_empty_duplicate_and_unknown_event_ids() {
        let mut reg = IndexMap::new();
        reg.insert(
            "e1".to_string(),
            make_event("e1", d(2020, 2, 19), d(2020, 3, 23)),
        );
        let market = AnalogStubMarket {
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: Arc::new(AtomicUsize::new(0)),
        };

        assert!(matches!(
            fetch_event_returns_matrix(&[], &reg, &market).await,
            Err(NamiError::Validation(_))
        ));
        assert!(matches!(
            fetch_event_returns_matrix(&["e1".to_string(), "e1".to_string()], &reg, &market).await,
            Err(NamiError::Validation(_))
        ));
        assert!(matches!(
            fetch_event_returns_matrix(&["nope".to_string()], &reg, &market).await,
            Err(NamiError::Validation(_))
        ));
    }

    #[tokio::test]
    async fn concurrency_is_bounded_at_8_and_order_preserved_across_12_events() {
        let mut reg = IndexMap::new();
        let mut ids = Vec::new();
        for i in 0..12_u32 {
            let id = format!("evt-{i:02}");
            let start = d(2020, 1, 1) + Duration::days(i64::from(i) * 10);
            let end = start + Duration::days(5);
            reg.insert(id.clone(), make_event(&id, start, end));
            ids.push(id);
        }
        let max_seen = Arc::new(AtomicUsize::new(0));
        let market = AnalogStubMarket {
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: max_seen.clone(),
        };
        let mat = fetch_event_returns_matrix(&ids, &reg, &market)
            .await
            .unwrap();
        assert_eq!(mat.event_ids, ids);
        assert!(max_seen.load(Ordering::SeqCst) <= EVENT_FETCH_MAX_CONCURRENCY);
        assert!(max_seen.load(Ordering::SeqCst) > 1);
    }

    #[test]
    fn fetch_event_returns_matrix_future_is_send() {
        fn assert_send<T: Send>(_: &T) {}

        let reg = IndexMap::new();
        let ids = vec!["e1".to_string()];
        let market = AnalogStubMarket {
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: Arc::new(AtomicUsize::new(0)),
        };
        let fut = fetch_event_returns_matrix(&ids, &reg, &market);
        assert_send(&fut);
    }

    #[tokio::test]
    async fn fetch_event_returns_matrix_spawns_cleanly_over_dyn_trait() {
        let mut reg = IndexMap::new();
        reg.insert(
            "e1".to_string(),
            make_event("e1", d(2020, 2, 19), d(2020, 3, 23)),
        );
        let ids = vec!["e1".to_string()];
        let market: Arc<dyn MarketDataProvider> = Arc::new(AnalogStubMarket {
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: Arc::new(AtomicUsize::new(0)),
        });
        let handle =
            tokio::spawn(
                async move { fetch_event_returns_matrix(&ids, &reg, market.as_ref()).await },
            );
        let mat = handle.await.unwrap().unwrap();
        assert_eq!(mat.event_ids, vec!["e1".to_string()]);
    }
}
