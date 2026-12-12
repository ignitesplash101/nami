use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::matrix::{CovarianceMatrix, EventReturnsMatrix, TimeSeriesMatrix};
use crate::schemas::{CuratedFactorStatus, DisplayFxRatesResponse};
use crate::universe::factor_universe_version;

pub const CURATED_SCHEMA_VERSION: &str = "v3";
pub const CURATED_PREFIX: &str = "curated_factors/v3";
/// Maximum calendar-day lag before a curated snapshot falls back to live fetches.
/// 5 calendar days cleanly covers 3-day holiday weekends plus Monday morning pre-close.
pub const CURATED_MAX_STALE_CALENDAR_DAYS: i64 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CuratedArtifactMeta {
    pub bytes: usize,
    pub rows: Option<usize>,
    pub cols: Option<usize>,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CuratedQaCheck {
    pub name: String,
    pub blocking: bool,
    pub passed: bool,
    pub detail: String,
    #[serde(default)]
    pub metrics: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CuratedQaReport {
    pub passed: bool,
    #[serde(default)]
    pub blocking_failures: Vec<String>,
    #[serde(default)]
    pub advisory_warnings: Vec<String>,
    #[serde(default)]
    pub checks: Vec<CuratedQaCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrthogonalFactorRow {
    pub factor: String,
    pub spy_beta: f64,
    pub spy_r2: f64,
    pub resid_vol_weekly: f64,
    pub spy_corr: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CuratedManifest {
    pub schema_version: String,
    pub as_of_date: String,
    pub generated_at: String,
    pub published: bool,
    pub lookback_weeks: usize,
    pub factor_count: usize,
    pub event_count: usize,
    pub fred_series_count: usize,
    #[serde(default)]
    pub fred_as_of_date: Option<String>,
    #[serde(default)]
    pub jgb_series_count: usize,
    #[serde(default)]
    pub jgb_as_of_date: Option<String>,
    pub factor_universe_version: String,
    pub events_version: String,
    pub market_cache_version: String,
    #[serde(default)]
    pub shrinkage_delta: Option<f64>,
    #[serde(default)]
    pub cov_condition_number: Option<f64>,
    #[serde(default)]
    pub cov_min_eigenvalue: Option<f64>,
    #[serde(default)]
    pub storage_bytes_total: usize,
    #[serde(default)]
    pub artifacts: IndexMap<String, CuratedArtifactMeta>,
    pub qa: CuratedQaReport,
}

impl CuratedManifest {
    /// True when the snapshot is QA-clean, matches the live schema & factor universe,
    /// and is within [`CURATED_MAX_STALE_CALENDAR_DAYS`] of `today`.
    pub fn is_fresh_for(&self, today: NaiveDate) -> bool {
        if !self.published || !self.qa.passed {
            return false;
        }
        if self.schema_version != CURATED_SCHEMA_VERSION {
            return false;
        }
        if self.factor_universe_version != factor_universe_version() {
            return false;
        }
        let Ok(as_of) = NaiveDate::parse_from_str(&self.as_of_date, "%Y-%m-%d") else {
            return false;
        };
        let lag_days = (today - as_of).num_days();
        lag_days <= CURATED_MAX_STALE_CALENDAR_DAYS
    }

    /// True when the event-returns artifact in this snapshot can be reused without
    /// re-fetching all 31 historical windows from Yahoo Finance.
    pub fn matches_event_matrix(
        &self,
        expected_events_version: &str,
        expected_universe_version: &str,
        expected_market_cache_version: &str,
    ) -> bool {
        self.published
            && self.qa.passed
            && self.schema_version == CURATED_SCHEMA_VERSION
            && self.events_version == expected_events_version
            && self.factor_universe_version == expected_universe_version
            && self.market_cache_version == expected_market_cache_version
    }

    /// Project the manifest into the public/admin `CuratedFactorStatus` API shape.
    pub fn to_status(&self, today: NaiveDate) -> CuratedFactorStatus {
        let status = if self.is_fresh_for(today) {
            "active"
        } else {
            "stale"
        };
        CuratedFactorStatus {
            status: status.to_string(),
            as_of_date: Some(self.as_of_date.clone()),
            generated_at: Some(self.generated_at.clone()),
            schema_version: Some(self.schema_version.clone()),
            factor_count: self.factor_count,
            event_count: self.event_count,
            fred_series_count: self.fred_series_count,
            qa_passed: Some(self.qa.passed),
            blocking_failures: self.qa.blocking_failures.clone(),
            advisory_warnings: self.qa.advisory_warnings.clone(),
            shrinkage_delta: self.shrinkage_delta,
            cov_condition_number: self.cov_condition_number,
            storage_bytes: Some(self.storage_bytes_total),
            fred_as_of_date: self.fred_as_of_date.clone(),
            jgb_series_count: self.jgb_series_count,
            jgb_as_of_date: self.jgb_as_of_date.clone(),
        }
    }
}

/// Complete in-memory curated snapshot passed to [`crate::traits::CuratedFactorStore::publish_snapshot`].
#[derive(Debug, Clone)]
pub struct CuratedSnapshotBundle {
    pub manifest: CuratedManifest,
    pub factor_prices_weekly: TimeSeriesMatrix,
    pub factor_returns_weekly: TimeSeriesMatrix,
    pub factor_cov_156w: CovarianceMatrix,
    pub orthogonal_diagnostics: Vec<OrthogonalFactorRow>,
    pub event_returns_matrix: EventReturnsMatrix,
    pub regime_indicators: Option<TimeSeriesMatrix>,
    pub macro_curves_fred: Option<TimeSeriesMatrix>,
    pub macro_curves_jgb: Option<TimeSeriesMatrix>,
    pub display_fx_rates: Option<DisplayFxRatesResponse>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::events_version;
    use crate::MARKET_CACHE_VERSION;

    fn sample_manifest(as_of: &str, qa_passed: bool) -> CuratedManifest {
        CuratedManifest {
            schema_version: CURATED_SCHEMA_VERSION.to_string(),
            as_of_date: as_of.to_string(),
            generated_at: "2026-12-10T21:15:29Z".to_string(),
            published: true,
            lookback_weeks: 156,
            factor_count: 28,
            event_count: 31,
            fred_series_count: 6,
            fred_as_of_date: Some("2026-12-09".to_string()),
            jgb_series_count: 5,
            jgb_as_of_date: Some("2026-12-10".to_string()),
            factor_universe_version: factor_universe_version().to_string(),
            events_version: events_version().unwrap_or("b5690fd2e9ab").to_string(),
            market_cache_version: MARKET_CACHE_VERSION.to_string(),
            shrinkage_delta: Some(0.0706),
            cov_condition_number: Some(30707.9),
            cov_min_eigenvalue: Some(1.286e-6),
            storage_bytes_total: 420_000,
            artifacts: IndexMap::new(),
            qa: CuratedQaReport {
                passed: qa_passed,
                blocking_failures: if qa_passed {
                    Vec::new()
                } else {
                    vec!["factor_columns_complete".to_string()]
                },
                advisory_warnings: Vec::new(),
                checks: Vec::new(),
            },
        }
    }

    #[test]
    fn manifest_freshness_and_status_projection() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let fresh = sample_manifest("2026-12-10", true);
        assert!(fresh.is_fresh_for(today));
        let st = fresh.to_status(today);
        assert_eq!(st.status, "active");
        assert_eq!(st.factor_count, 28);
        assert_eq!(st.fred_series_count, 6);
        assert_eq!(st.qa_passed, Some(true));

        let stale = sample_manifest("2026-12-01", true);
        assert!(!stale.is_fresh_for(today));
        assert_eq!(stale.to_status(today).status, "stale");

        let failed = sample_manifest("2026-12-10", false);
        assert!(!failed.is_fresh_for(today));
        assert_eq!(failed.to_status(today).status, "stale");
    }
}
