//! Offline provider double that also answers for quote currencies and splits.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::NaiveDate;

use nami_core::errors::Result;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::traits::{MarketDataProvider, SplitEvent};

#[derive(Default)]
pub(crate) struct FactsMarket {
    pub closes: HashMap<String, Vec<(NaiveDate, f64)>>,
    pub units: HashMap<String, String>,
    pub splits: HashMap<String, Vec<SplitEvent>>,
    /// Tickers whose metadata lookup fails while their prices still load.
    pub unreachable: HashSet<String>,
}

pub(crate) fn day(date: &str) -> NaiveDate {
    date.parse().expect("ISO test date")
}

impl FactsMarket {
    pub fn with_closes(mut self, ticker: &str, closes: &[(&str, f64)]) -> Self {
        let series = closes.iter().map(|&(d, px)| (day(d), px)).collect();
        self.closes.insert(ticker.to_string(), series);
        self
    }

    pub fn quoted_in(mut self, ticker: &str, unit: &str) -> Self {
        self.units.insert(ticker.to_string(), unit.to_string());
        self
    }

    pub fn with_split(mut self, ticker: &str, date: &str, new: f64, old: f64) -> Self {
        self.splits
            .entry(ticker.to_string())
            .or_default()
            .push(SplitEvent {
                date: day(date),
                numerator: new,
                denominator: old,
            });
        self
    }

    pub fn unreachable(mut self, ticker: &str) -> Self {
        self.unreachable.insert(ticker.to_string());
        self
    }

    fn matrix(&self, tickers: &[String], end: Option<NaiveDate>) -> TimeSeriesMatrix {
        let columns: Vec<String> = tickers
            .iter()
            .filter(|t| self.closes.contains_key(*t))
            .cloned()
            .collect();
        let mut dates: Vec<NaiveDate> = columns
            .iter()
            .flat_map(|t| self.closes[t].iter().map(|(d, _)| *d))
            .filter(|d| end.is_none_or(|e| *d < e))
            .collect();
        dates.sort();
        dates.dedup();
        let rows = dates
            .iter()
            .map(|d| {
                columns
                    .iter()
                    .map(|t| {
                        let hit = self.closes[t].iter().find(|(cd, _)| cd == d);
                        hit.map_or(f64::NAN, |(_, px)| *px)
                    })
                    .collect()
            })
            .collect();
        TimeSeriesMatrix {
            dates,
            columns,
            rows,
        }
    }
}

#[async_trait]
impl MarketDataProvider for FactsMarket {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        _start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        _lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix> {
        Ok(self.matrix(tickers, end))
    }

    async fn fetch_daily_prices(
        &self,
        tickers: &[String],
        _start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        _lookback_days: Option<usize>,
        _auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix> {
        Ok(self.matrix(tickers, end))
    }

    async fn fetch_quote_currencies(&self, tickers: &[String]) -> HashMap<String, Option<String>> {
        tickers
            .iter()
            .filter(|t| !self.unreachable.contains(*t))
            .map(|t| (t.clone(), self.units.get(t).cloned()))
            .collect()
    }

    async fn fetch_splits(
        &self,
        tickers: &[String],
        since: NaiveDate,
    ) -> HashMap<String, Vec<SplitEvent>> {
        tickers
            .iter()
            .filter(|t| !self.unreachable.contains(*t))
            .map(|t| {
                let mut splits = self.splits.get(t).cloned().unwrap_or_default();
                splits.retain(|s| s.date > since);
                (t.clone(), splits)
            })
            .collect()
    }
}
