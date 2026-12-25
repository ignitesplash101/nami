use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::universe::factor_unit_for_column;

/// Dense 2D time-series table (`dates` x `columns`), storing `f64::NAN` for missing observations.
/// Serializes cleanly to JSON using `Option<f64>` (`null` for `NaN`) for GCS caching.
#[derive(Debug, Clone)]
pub struct TimeSeriesMatrix {
    pub dates: Vec<NaiveDate>,
    pub columns: Vec<String>,
    /// Row-major: `rows[row_idx][col_idx]`.
    pub rows: Vec<Vec<f64>>,
}

impl TimeSeriesMatrix {
    pub fn empty() -> Self {
        Self {
            dates: Vec::new(),
            columns: Vec::new(),
            rows: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.dates.is_empty() || self.columns.is_empty()
    }

    pub fn n_rows(&self) -> usize {
        self.dates.len()
    }

    pub fn n_cols(&self) -> usize {
        self.columns.len()
    }

    pub fn col_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    pub fn col_values(&self, name: &str) -> Option<Vec<f64>> {
        let ci = self.col_index(name)?;
        Some(self.rows.iter().map(|r| r[ci]).collect())
    }

    pub fn rename_columns(&self, map: &HashMap<String, String>) -> Self {
        let columns = self
            .columns
            .iter()
            .map(|c| map.get(c).cloned().unwrap_or_else(|| c.clone()))
            .collect();
        Self {
            dates: self.dates.clone(),
            columns,
            rows: self.rows.clone(),
        }
    }

    /// Subset columns in requested order (skipping absent ones unless `keep_missing` fills NaN).
    pub fn select_columns(&self, names: &[String], keep_missing: bool) -> Self {
        let mut out_cols = Vec::new();
        let mut indices: Vec<Option<usize>> = Vec::new();
        for name in names {
            match self.col_index(name) {
                Some(idx) => {
                    out_cols.push(name.clone());
                    indices.push(Some(idx));
                }
                None if keep_missing => {
                    out_cols.push(name.clone());
                    indices.push(None);
                }
                None => {}
            }
        }
        let rows = self
            .rows
            .iter()
            .map(|r| {
                indices
                    .iter()
                    .map(|idx| idx.map(|i| r[i]).unwrap_or(f64::NAN))
                    .collect()
            })
            .collect();
        Self {
            dates: self.dates.clone(),
            columns: out_cols,
            rows,
        }
    }

    /// Drop rows where ALL entries are NaN.
    pub fn dropna_all_rows(&self) -> Self {
        let mut dates = Vec::with_capacity(self.dates.len());
        let mut rows = Vec::with_capacity(self.rows.len());
        for (d, r) in self.dates.iter().zip(self.rows.iter()) {
            if r.iter().any(|v| v.is_finite()) {
                dates.push(*d);
                rows.push(r.clone());
            }
        }
        Self {
            dates,
            columns: self.columns.clone(),
            rows,
        }
    }

    /// Drop rows where ANY entry is NaN.
    pub fn dropna_any_rows(&self) -> Self {
        let mut dates = Vec::with_capacity(self.dates.len());
        let mut rows = Vec::with_capacity(self.rows.len());
        for (d, r) in self.dates.iter().zip(self.rows.iter()) {
            if r.iter().all(|v| v.is_finite()) {
                dates.push(*d);
                rows.push(r.clone());
            }
        }
        Self {
            dates,
            columns: self.columns.clone(),
            rows,
        }
    }

    /// Drop columns where ALL entries are NaN.
    pub fn dropna_all_cols(&self) -> Self {
        let mut keep = Vec::new();
        for ci in 0..self.columns.len() {
            if self.rows.iter().any(|r| r[ci].is_finite()) {
                keep.push(ci);
            }
        }
        let columns = keep.iter().map(|&ci| self.columns[ci].clone()).collect();
        let rows = self
            .rows
            .iter()
            .map(|r| keep.iter().map(|&ci| r[ci]).collect())
            .collect();
        Self {
            dates: self.dates.clone(),
            columns,
            rows,
        }
    }

    /// Sort rows ascending by date.
    pub fn sort_by_date(&mut self) {
        let mut order: Vec<usize> = (0..self.dates.len()).collect();
        order.sort_by_key(|&i| self.dates[i]);
        let new_dates = order.iter().map(|&i| self.dates[i]).collect();
        let new_rows = order.iter().map(|&i| self.rows[i].clone()).collect();
        self.dates = new_dates;
        self.rows = new_rows;
    }

    /// Exact equivalent of `prices.pct_change(fill_method=None).dropna(how="all")`.
    pub fn pct_change_weekly(&self) -> Self {
        if self.n_rows() < 2 || self.n_cols() == 0 {
            return Self {
                dates: Vec::new(),
                columns: self.columns.clone(),
                rows: Vec::new(),
            };
        }
        let mut dates = Vec::with_capacity(self.n_rows() - 1);
        let mut rows = Vec::with_capacity(self.n_rows() - 1);
        for i in 1..self.n_rows() {
            let mut row = Vec::with_capacity(self.n_cols());
            let mut any_valid = false;
            for c in 0..self.n_cols() {
                let prev = self.rows[i - 1][c];
                let curr = self.rows[i][c];
                let r = if prev.is_finite() && curr.is_finite() && prev != 0.0 {
                    any_valid = true;
                    curr / prev - 1.0
                } else {
                    f64::NAN
                };
                row.push(r);
            }
            if any_valid {
                dates.push(self.dates[i]);
                rows.push(row);
            }
        }
        Self {
            dates,
            columns: self.columns.clone(),
            rows,
        }
    }

    /// Compute weekly factor changes using each column's configured [`crate::universe::FactorReturnUnit`]
    /// (`SimpleReturn` for equity/bond ETFs, `YieldChange` for `TNX`/`^TNX`, `LogReturn` for
    /// `VIX`/`OIL`/`DXY`/`USDJPY`). Drops rows where all columns are `NaN`.
    pub fn compute_factor_returns_weekly(&self) -> Self {
        if self.n_rows() < 2 || self.n_cols() == 0 {
            return Self {
                dates: Vec::new(),
                columns: self.columns.clone(),
                rows: Vec::new(),
            };
        }
        let units: Vec<_> = self
            .columns
            .iter()
            .map(|c| factor_unit_for_column(c))
            .collect();
        let mut dates = Vec::with_capacity(self.n_rows() - 1);
        let mut rows = Vec::with_capacity(self.n_rows() - 1);
        for i in 1..self.n_rows() {
            let mut row = Vec::with_capacity(self.n_cols());
            let mut any_valid = false;
            for (c, &unit) in units.iter().enumerate() {
                let prev = self.rows[i - 1][c];
                let curr = self.rows[i][c];
                let r = unit.period_change(prev, curr);
                if r.is_finite() {
                    any_valid = true;
                }
                row.push(r);
            }
            if any_valid {
                dates.push(self.dates[i]);
                rows.push(row);
            }
        }
        Self {
            dates,
            columns: self.columns.clone(),
            rows,
        }
    }

    /// JSON-safe serialization payload for GCS market cache.
    pub fn to_cache_payload(&self) -> CachedTimeSeries {
        CachedTimeSeries {
            dates: self
                .dates
                .iter()
                .map(|d| d.format("%Y-%m-%d").to_string())
                .collect(),
            columns: self.columns.clone(),
            rows: self
                .rows
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|&v| if v.is_finite() { Some(v) } else { None })
                        .collect()
                })
                .collect(),
            quote_currencies: BTreeMap::new(),
        }
    }

    pub fn from_cache_payload(c: CachedTimeSeries) -> Option<Self> {
        let mut dates = Vec::with_capacity(c.dates.len());
        for s in &c.dates {
            dates.push(NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?);
        }
        let n_cols = c.columns.len();
        if dates.len() != c.rows.len() {
            return None;
        }
        let mut rows = Vec::with_capacity(c.rows.len());
        for r in c.rows {
            if r.len() != n_cols {
                return None;
            }
            rows.push(r.into_iter().map(|v| v.unwrap_or(f64::NAN)).collect());
        }
        Some(Self {
            dates,
            columns: c.columns,
            rows,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedTimeSeries {
    pub dates: Vec<String>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<f64>>>,
    /// Quote unit the provider reported per column; absent on entries cached before it was kept.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub quote_currencies: BTreeMap<String, Option<String>>,
}

/// Historical event returns matrix (`event_ids` x `factors`), NaN when ETF predated window.
#[derive(Debug, Clone)]
pub struct EventReturnsMatrix {
    pub event_ids: Vec<String>,
    pub factors: Vec<String>,
    /// Row-major: `rows[event_idx][factor_idx]`.
    pub rows: Vec<Vec<f64>>,
}

impl EventReturnsMatrix {
    pub fn row_map(&self, event_idx: usize) -> IndexMap<String, Option<f64>> {
        let mut map = IndexMap::with_capacity(self.factors.len());
        for (fi, f) in self.factors.iter().enumerate() {
            let v = self.rows[event_idx][fi];
            map.insert(f.clone(), if v.is_finite() { Some(v) } else { None });
        }
        map
    }

    pub fn subset_events(&self, ids: &[String]) -> Option<Self> {
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            let pos = self.event_ids.iter().position(|e| e == id)?;
            rows.push(self.rows[pos].clone());
        }
        Some(Self {
            event_ids: ids.to_vec(),
            factors: self.factors.clone(),
            rows,
        })
    }

    pub fn to_cache_payload(&self) -> CachedEventMatrix {
        CachedEventMatrix {
            event_ids: self.event_ids.clone(),
            factors: self.factors.clone(),
            rows: self
                .rows
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|&v| if v.is_finite() { Some(v) } else { None })
                        .collect()
                })
                .collect(),
        }
    }

    pub fn from_cache_payload(c: CachedEventMatrix) -> Option<Self> {
        if c.event_ids.len() != c.rows.len() {
            return None;
        }
        let n_cols = c.factors.len();
        let mut rows = Vec::with_capacity(c.rows.len());
        for r in c.rows {
            if r.len() != n_cols {
                return None;
            }
            rows.push(r.into_iter().map(|v| v.unwrap_or(f64::NAN)).collect());
        }
        Some(Self {
            event_ids: c.event_ids,
            factors: c.factors,
            rows,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedEventMatrix {
    pub event_ids: Vec<String>,
    pub factors: Vec<String>,
    pub rows: Vec<Vec<Option<f64>>>,
}

/// Named symmetric covariance matrix (`factors` x `factors`).
#[derive(Debug, Clone)]
pub struct CovarianceMatrix {
    pub factors: Vec<String>,
    /// Row-major n x n.
    pub data: Vec<Vec<f64>>,
}

impl CovarianceMatrix {
    pub fn dim(&self) -> usize {
        self.factors.len()
    }

    pub fn index_of(&self, factor: &str) -> Option<usize> {
        self.factors.iter().position(|f| f == factor)
    }
}

/// Per-ticker factor betas (`tickers` x `factors`).
#[derive(Debug, Clone)]
pub struct BetaMatrix {
    pub tickers: Vec<String>,
    pub factors: Vec<String>,
    /// Row-major: `rows[ticker_idx][factor_idx]`.
    pub rows: Vec<Vec<f64>>,
}

impl BetaMatrix {
    pub fn ticker_index(&self, ticker: &str) -> Option<usize> {
        self.tickers.iter().position(|t| t == ticker)
    }

    pub fn factor_index(&self, factor: &str) -> Option<usize> {
        self.factors.iter().position(|f| f == factor)
    }

    /// Portfolio-level factor exposure `E_f = sum_t w_t * beta_{t,f}`.
    pub fn portfolio_exposures(&self, holdings: &IndexMap<String, f64>) -> IndexMap<String, f64> {
        let mut out = IndexMap::with_capacity(self.factors.len());
        for (fi, f) in self.factors.iter().enumerate() {
            let mut sum = 0.0;
            for (ti, t) in self.tickers.iter().enumerate() {
                if let Some(&w) = holdings.get(t) {
                    sum += w * self.rows[ti][fi];
                }
            }
            out.insert(f.clone(), sum);
        }
        out
    }
}

/// Empirical analog envelope row for one factor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EnvelopeRow {
    pub mean: Option<f64>,
    pub p10: Option<f64>,
    pub p90: Option<f64>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    pub count: usize,
}

/// Factor-keyed empirical envelope preserving factor order.
pub type FactorEnvelope = IndexMap<String, EnvelopeRow>;

/// In-process per-ticker regression stats (mirrors Python `TickerRegressionStats`).
#[derive(Debug, Clone, PartialEq)]
pub struct TickerRegressionStats {
    pub r2: f64,
    pub n_obs: usize,
    pub idio_vol_weekly: f64,
    pub r2_adj: Option<f64>,
    pub p_eff: Option<f64>,
    pub beta_se: Option<IndexMap<String, f64>>,
}
