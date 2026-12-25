use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use nami_core::calendar::weekly_bar_is_complete;
use nami_core::curated::{
    CuratedArtifactMeta, CuratedManifest, CuratedSnapshotBundle, OrthogonalFactorRow,
    CURATED_PREFIX,
};
use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{
    CachedEventMatrix, CachedTimeSeries, CovarianceMatrix, EventReturnsMatrix, TimeSeriesMatrix,
};
use nami_core::schemas::DisplayFxRatesResponse;
use nami_core::traits::{AccessTokenProvider, CuratedFactorStore};
use nami_core::MIN_REGRESSION_WEEKS;

use crate::gcs_cache::{DEFAULT_GCS_API_BASE, GCS_TIMEOUT_SECONDS};
use crate::percent_encode_component;
use crate::warm_cache::{
    demean_factor_history, select_vintage_factors, DEFAULT_MIN_COMPLETE_HISTORY_ROWS,
};

pub const ARTIFACT_FACTOR_PRICES_WEEKLY: &str = "factor_prices_weekly.json";
pub const ARTIFACT_FACTOR_RETURNS_WEEKLY: &str = "factor_returns_weekly.json";
pub const ARTIFACT_FACTOR_COV_156W: &str = "factor_cov_156w.json";
pub const ARTIFACT_ORTHOGONAL_DIAGNOSTICS: &str = "orthogonal_diagnostics.json";
pub const ARTIFACT_EVENT_RETURNS_MATRIX: &str = "event_returns_matrix.json";
pub const ARTIFACT_REGIME_INDICATORS: &str = "regime_indicators.json";
pub const ARTIFACT_MACRO_CURVES_FRED: &str = "macro_curves_fred.json";
pub const ARTIFACT_MACRO_CURVES_JGB: &str = "macro_curves_jgb.json";
pub const ARTIFACT_DISPLAY_FX_RATES: &str = "display_fx_rates.json";
pub const ARTIFACT_MANIFEST: &str = "manifest.json";

const CURATED_GCS_RETRY_DELAYS_MS: &[u64] = &[150, 400];

/// Object path under `{CURATED_PREFIX}/snapshots/{as_of}/{filename}`.
pub fn snapshot_object_path(as_of: &str, filename: &str) -> String {
    format!("{CURATED_PREFIX}/snapshots/{as_of}/{filename}")
}

/// Atomic latest pointer object path (`{CURATED_PREFIX}/latest.json`).
pub fn latest_manifest_object_path() -> String {
    format!("{CURATED_PREFIX}/latest.json")
}

/// Non-destructive failure audit object path (`{CURATED_PREFIX}/failed/{as_of}_{safe_utc_ts}.json`).
pub fn failed_run_object_path(as_of: &str, generated_at: &str) -> String {
    let safe_ts = sanitize_utc_timestamp(generated_at);
    format!("{CURATED_PREFIX}/failed/{as_of}_{safe_ts}.json")
}

fn sanitize_utc_timestamp(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SerializedCovarianceMatrix {
    factors: Vec<String>,
    data: Vec<Vec<Option<f64>>>,
}

impl SerializedCovarianceMatrix {
    fn from_cov(cov: &CovarianceMatrix) -> Self {
        Self {
            factors: cov.factors.clone(),
            data: cov
                .data
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|&v| if v.is_finite() { Some(v) } else { None })
                        .collect()
                })
                .collect(),
        }
    }

    fn into_cov(self) -> Option<CovarianceMatrix> {
        let n = self.factors.len();
        if self.data.len() != n {
            return None;
        }
        let mut data = Vec::with_capacity(n);
        for row in self.data {
            if row.len() != n {
                return None;
            }
            data.push(row.into_iter().map(|v| v.unwrap_or(f64::NAN)).collect());
        }
        Some(CovarianceMatrix {
            factors: self.factors,
            data,
        })
    }
}

struct PreparedArtifact {
    filename: &'static str,
    payload: Vec<u8>,
}

fn encode_artifact<T: Serialize>(
    filename: &'static str,
    value: &T,
    rows: Option<usize>,
    cols: Option<usize>,
    artifacts: &mut IndexMap<String, CuratedArtifactMeta>,
    prepared: &mut Vec<PreparedArtifact>,
) -> Result<()> {
    let payload = serde_json::to_vec(value).map_err(|e| {
        NamiError::Internal(format!(
            "Failed to serialize curated artifact {filename}: {e}"
        ))
    })?;
    let bytes = payload.len();
    let sha256 = hex::encode(Sha256::digest(&payload));
    artifacts.insert(
        filename.to_string(),
        CuratedArtifactMeta {
            bytes,
            rows,
            cols,
            sha256,
        },
    );
    prepared.push(PreparedArtifact { filename, payload });
    Ok(())
}

fn prepare_snapshot_artifacts(
    bundle: &CuratedSnapshotBundle,
) -> Result<(Vec<PreparedArtifact>, CuratedManifest, Vec<u8>)> {
    let mut artifacts = IndexMap::new();
    let mut prepared = Vec::with_capacity(8);

    encode_artifact(
        ARTIFACT_FACTOR_PRICES_WEEKLY,
        &bundle.factor_prices_weekly.to_cache_payload(),
        Some(bundle.factor_prices_weekly.n_rows()),
        Some(bundle.factor_prices_weekly.n_cols()),
        &mut artifacts,
        &mut prepared,
    )?;

    encode_artifact(
        ARTIFACT_FACTOR_RETURNS_WEEKLY,
        &bundle.factor_returns_weekly.to_cache_payload(),
        Some(bundle.factor_returns_weekly.n_rows()),
        Some(bundle.factor_returns_weekly.n_cols()),
        &mut artifacts,
        &mut prepared,
    )?;

    let cov_payload = SerializedCovarianceMatrix::from_cov(&bundle.factor_cov_156w);
    let cov_dim = bundle.factor_cov_156w.dim();
    encode_artifact(
        ARTIFACT_FACTOR_COV_156W,
        &cov_payload,
        Some(cov_dim),
        Some(cov_dim),
        &mut artifacts,
        &mut prepared,
    )?;

    encode_artifact(
        ARTIFACT_ORTHOGONAL_DIAGNOSTICS,
        &bundle.orthogonal_diagnostics,
        Some(bundle.orthogonal_diagnostics.len()),
        Some(5),
        &mut artifacts,
        &mut prepared,
    )?;

    encode_artifact(
        ARTIFACT_EVENT_RETURNS_MATRIX,
        &bundle.event_returns_matrix.to_cache_payload(),
        Some(bundle.event_returns_matrix.event_ids.len()),
        Some(bundle.event_returns_matrix.factors.len()),
        &mut artifacts,
        &mut prepared,
    )?;

    if let Some(ref regime) = bundle.regime_indicators {
        encode_artifact(
            ARTIFACT_REGIME_INDICATORS,
            &regime.to_cache_payload(),
            Some(regime.n_rows()),
            Some(regime.n_cols()),
            &mut artifacts,
            &mut prepared,
        )?;
    }

    if let Some(ref fred) = bundle.macro_curves_fred {
        encode_artifact(
            ARTIFACT_MACRO_CURVES_FRED,
            &fred.to_cache_payload(),
            Some(fred.n_rows()),
            Some(fred.n_cols()),
            &mut artifacts,
            &mut prepared,
        )?;
    }

    if let Some(ref jgb) = bundle.macro_curves_jgb {
        encode_artifact(
            ARTIFACT_MACRO_CURVES_JGB,
            &jgb.to_cache_payload(),
            Some(jgb.n_rows()),
            Some(jgb.n_cols()),
            &mut artifacts,
            &mut prepared,
        )?;
    }

    if let Some(ref fx) = bundle.display_fx_rates {
        encode_artifact(
            ARTIFACT_DISPLAY_FX_RATES,
            fx,
            None,
            None,
            &mut artifacts,
            &mut prepared,
        )?;
    }

    let storage_bytes_total: usize = artifacts.values().map(|meta| meta.bytes).sum();
    let mut manifest = bundle.manifest.clone();
    manifest.artifacts = artifacts;
    manifest.storage_bytes_total = storage_bytes_total;
    manifest.published = true;

    let manifest_bytes = serde_json::to_vec(&manifest).map_err(|e| {
        NamiError::Internal(format!("Failed to serialize curated manifest.json: {e}"))
    })?;

    Ok((prepared, manifest, manifest_bytes))
}

/// Slice a curated multi-decade weekly factor-returns matrix into a regression window and
/// demeaned Conditional Shapley background history.
///
/// - When `end` is `Some(cutoff)`, keeps only weeks whose last session is before `cutoff`
///   (exclusive end, no part-week rows), and drops pre-launch vintage factors with fewer than
///   `MIN_REGRESSION_WEEKS` finite observations in the sliced window.
/// - Takes up to the trailing `lookback_weeks` rows.
/// - Computes `demean_factor_history(&raw, DEFAULT_MIN_COMPLETE_HISTORY_ROWS).ok()`.
pub fn slice_curated_factor_returns_with_history(
    returns: &TimeSeriesMatrix,
    end: Option<NaiveDate>,
    lookback_weeks: usize,
) -> (TimeSeriesMatrix, Option<TimeSeriesMatrix>) {
    if returns.is_empty() {
        return (TimeSeriesMatrix::empty(), None);
    }

    let is_sorted = returns.dates.windows(2).all(|w| w[0] <= w[1]);
    let mut indices: Vec<usize> = (0..returns.dates.len())
        .filter(|&i| match end {
            Some(cutoff) => cutoff
                .pred_opt()
                .is_some_and(|as_of| weekly_bar_is_complete(returns.dates[i], as_of)),
            None => true,
        })
        .collect();

    if !is_sorted {
        indices.sort_by_key(|&i| returns.dates[i]);
    }

    let start_idx = indices.len().saturating_sub(lookback_weeks);
    let kept_indices = &indices[start_idx..];

    let mut raw = TimeSeriesMatrix {
        dates: kept_indices.iter().map(|&i| returns.dates[i]).collect(),
        columns: returns.columns.clone(),
        rows: kept_indices
            .iter()
            .map(|&i| returns.rows[i].clone())
            .collect(),
    };

    if end.is_some() && !raw.is_empty() {
        let (vintage, _dropped) = select_vintage_factors(&raw, MIN_REGRESSION_WEEKS);
        if vintage.n_cols() > 0 {
            raw = vintage;
        }
    }

    let history = demean_factor_history(&raw, DEFAULT_MIN_COMPLETE_HISTORY_ROWS).ok();
    (raw, history)
}

/// Object storage-backed versioned curated factor store (`curated_factors/v3/`).
pub struct GcsCuratedFactorStore {
    client: reqwest::Client,
    bucket: String,
    auth: Arc<dyn AccessTokenProvider>,
    api_base: String,
    retry_delays_ms: Vec<u64>,
}

impl GcsCuratedFactorStore {
    pub fn new(bucket: impl Into<String>, auth: Arc<dyn AccessTokenProvider>) -> Result<Self> {
        Self::with_base_url(bucket, auth, DEFAULT_GCS_API_BASE)
    }

    pub fn with_base_url(
        bucket: impl Into<String>,
        auth: Arc<dyn AccessTokenProvider>,
        api_base: impl Into<String>,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(GCS_TIMEOUT_SECONDS))
            .build()
            .map_err(|e| {
                NamiError::Config(format!(
                    "Failed to build GCS curated store HTTP client: {e}"
                ))
            })?;
        Ok(Self::with_client_and_base_url(
            client, bucket, auth, api_base,
        ))
    }

    pub fn with_client_and_base_url(
        client: reqwest::Client,
        bucket: impl Into<String>,
        auth: Arc<dyn AccessTokenProvider>,
        api_base: impl Into<String>,
    ) -> Self {
        Self {
            client,
            bucket: bucket.into(),
            auth,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            retry_delays_ms: CURATED_GCS_RETRY_DELAYS_MS.to_vec(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_retry_delays(mut self, delays_ms: Vec<u64>) -> Self {
        self.retry_delays_ms = delays_ms;
        self
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    fn encoded_bucket(&self) -> String {
        percent_encode_component(&self.bucket)
    }

    /// Every attempt covers the sign-in token, the request and the whole response body: right
    /// after a start, the container can stall in any of the three.
    async fn send_with_retries<F>(
        &self,
        op_name: &str,
        build: F,
    ) -> Result<(reqwest::StatusCode, Vec<u8>)>
    where
        F: Fn(&reqwest::Client, &str) -> reqwest::RequestBuilder,
    {
        let mut delays = self.retry_delays_ms.iter();
        loop {
            let outcome = self.send_once(op_name, &build).await;
            let reason = match &outcome {
                Ok((status, _)) if is_retryable_status(*status) => format!("HTTP {status}"),
                Err(NamiError::Unavailable(err)) => err.clone(),
                _ => return outcome,
            };
            let Some(&delay_ms) = delays.next() else {
                return outcome;
            };
            tracing::warn!(op = op_name, %reason, "Curated store attempt failed — trying again");
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
    }

    async fn send_once<F>(&self, op_name: &str, build: &F) -> Result<(reqwest::StatusCode, Vec<u8>)>
    where
        F: Fn(&reqwest::Client, &str) -> reqwest::RequestBuilder,
    {
        let token = self.auth.access_token().await?;
        let resp = build(&self.client, &token).send().await.map_err(|e| {
            NamiError::Unavailable(format!(
                "curated store {op_name} request failed: {}",
                e.without_url()
            ))
        })?;
        let status = resp.status();
        if !status.is_success() {
            let body = crate::read_bytes_limited(resp, 64 * 1024)
                .await
                .unwrap_or_default();
            return Ok((status, body));
        }
        let body = crate::read_bytes_limited(resp, crate::MAX_CURATED_ARTIFACT_BYTES)
            .await
            .map_err(|e| {
                NamiError::Unavailable(format!("curated store {op_name} read failed: {e}"))
            })?;
        Ok((status, body))
    }

    async fn download_json<T: DeserializeOwned>(&self, object_path: &str) -> Result<Option<T>> {
        let url = format!(
            "{}/storage/v1/b/{}/o/{}?alt=media",
            self.api_base,
            self.encoded_bucket(),
            percent_encode_component(object_path)
        );
        let (status, body) = self
            .send_with_retries("download", |client, token| {
                client.get(&url).bearer_auth(token)
            })
            .await?;

        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let body = String::from_utf8_lossy(&body);
            tracing::warn!(object_path, status = %status, body = %body, "Curated download failed");
            return Err(NamiError::Unavailable(format!(
                "Curated download returned HTTP {status}"
            )));
        }

        let parsed: T = serde_json::from_slice(&body).map_err(|e| {
            NamiError::Unavailable(format!(
                "GCS curated JSON decode failed for {object_path}: {e}"
            ))
        })?;
        Ok(Some(parsed))
    }

    async fn upload_bytes(&self, object_path: &str, payload: Vec<u8>) -> Result<()> {
        let upload_url = format!(
            "{}/upload/storage/v1/b/{}/o?uploadType=media&name={}",
            self.api_base,
            self.encoded_bucket(),
            percent_encode_component(object_path)
        );
        let (status, body) = self
            .send_with_retries("upload", |client, token| {
                client
                    .post(&upload_url)
                    .bearer_auth(token)
                    .header("Content-Type", "application/json")
                    .body(payload.clone())
            })
            .await?;

        if status.is_success() {
            Ok(())
        } else {
            let body = String::from_utf8_lossy(&body);
            tracing::warn!(object_path, status = %status, body = %body, "Curated upload failed");
            Err(NamiError::Unavailable(format!(
                "Curated upload returned HTTP {status}"
            )))
        }
    }

    async fn load_time_series(
        &self,
        as_of: &str,
        filename: &str,
    ) -> Result<Option<TimeSeriesMatrix>> {
        let path = snapshot_object_path(as_of, filename);
        let Some(cached) = self.download_json::<CachedTimeSeries>(&path).await? else {
            return Ok(None);
        };
        let matrix = TimeSeriesMatrix::from_cache_payload(cached).ok_or_else(|| {
            NamiError::Unavailable(format!("Malformed curated time-series artifact: {path}"))
        })?;
        Ok(Some(matrix))
    }

    pub async fn load_orthogonal_diagnostics(
        &self,
        as_of: &str,
    ) -> Result<Option<Vec<OrthogonalFactorRow>>> {
        let path = snapshot_object_path(as_of, ARTIFACT_ORTHOGONAL_DIAGNOSTICS);
        self.download_json(&path).await
    }
}

#[async_trait]
impl CuratedFactorStore for GcsCuratedFactorStore {
    async fn load_latest_manifest(&self) -> Result<Option<CuratedManifest>> {
        let path = latest_manifest_object_path();
        self.download_json(&path).await
    }

    async fn load_factor_returns_weekly(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.load_time_series(as_of, ARTIFACT_FACTOR_RETURNS_WEEKLY)
            .await
    }

    async fn load_factor_prices_weekly(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.load_time_series(as_of, ARTIFACT_FACTOR_PRICES_WEEKLY)
            .await
    }

    async fn load_factor_covariance(&self, as_of: &str) -> Result<Option<CovarianceMatrix>> {
        let path = snapshot_object_path(as_of, ARTIFACT_FACTOR_COV_156W);
        let Some(raw) = self
            .download_json::<SerializedCovarianceMatrix>(&path)
            .await?
        else {
            return Ok(None);
        };
        let cov = raw.into_cov().ok_or_else(|| {
            NamiError::Unavailable(format!("Malformed curated covariance artifact: {path}"))
        })?;
        Ok(Some(cov))
    }

    async fn load_event_returns_matrix(&self, as_of: &str) -> Result<Option<EventReturnsMatrix>> {
        let path = snapshot_object_path(as_of, ARTIFACT_EVENT_RETURNS_MATRIX);
        let Some(cached) = self.download_json::<CachedEventMatrix>(&path).await? else {
            return Ok(None);
        };
        let matrix = EventReturnsMatrix::from_cache_payload(cached).ok_or_else(|| {
            NamiError::Unavailable(format!("Malformed curated event-returns artifact: {path}"))
        })?;
        Ok(Some(matrix))
    }

    async fn load_regime_indicators(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.load_time_series(as_of, ARTIFACT_REGIME_INDICATORS)
            .await
    }

    async fn load_macro_curves_fred(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.load_time_series(as_of, ARTIFACT_MACRO_CURVES_FRED)
            .await
    }

    async fn load_macro_curves_jgb(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.load_time_series(as_of, ARTIFACT_MACRO_CURVES_JGB)
            .await
    }

    async fn load_display_fx_rates(&self, as_of: &str) -> Result<Option<DisplayFxRatesResponse>> {
        let path = snapshot_object_path(as_of, ARTIFACT_DISPLAY_FX_RATES);
        self.download_json(&path).await
    }

    async fn publish_snapshot(&self, bundle: &CuratedSnapshotBundle) -> Result<CuratedManifest> {
        let (prepared, manifest, manifest_bytes) = prepare_snapshot_artifacts(bundle)?;
        let as_of = &manifest.as_of_date;

        // 1. Upload all immutable snapshot data artifacts first.
        for artifact in prepared {
            let path = snapshot_object_path(as_of, artifact.filename);
            self.upload_bytes(&path, artifact.payload).await?;
        }

        // 2. Upload the snapshot-scoped manifest.json.
        let snapshot_manifest_path = snapshot_object_path(as_of, ARTIFACT_MANIFEST);
        self.upload_bytes(&snapshot_manifest_path, manifest_bytes.clone())
            .await?;

        // 3. Atomically swing latest.json ONLY AFTER every artifact and manifest.json succeeded.
        let latest_path = latest_manifest_object_path();
        self.upload_bytes(&latest_path, manifest_bytes).await?;

        Ok(manifest)
    }

    async fn record_failed_run(
        &self,
        as_of: &str,
        generated_at: &str,
        manifest: &CuratedManifest,
    ) -> Result<String> {
        let path = failed_run_object_path(as_of, generated_at);
        let mut audit = manifest.clone();
        audit.published = false;
        let payload = serde_json::to_vec(&audit).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize failed-run manifest: {e}"))
        })?;
        self.upload_bytes(&path, payload).await?;
        Ok(path)
    }
}

/// Thread-safe in-memory curated factor store sharing the exact JSON wire format,
/// path layout, and SHA-256/byte accounting of [`GcsCuratedFactorStore`].
#[derive(Debug, Clone, Default)]
pub struct InMemoryCuratedFactorStore {
    objects: Arc<RwLock<HashMap<String, Vec<u8>>>>,
}

impl InMemoryCuratedFactorStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn object_bytes(&self, object_path: &str) -> Option<Vec<u8>> {
        self.objects
            .read()
            .expect("in-memory curated store read")
            .get(object_path)
            .cloned()
    }

    pub fn put_raw_bytes(&self, object_path: impl Into<String>, payload: Vec<u8>) {
        self.objects
            .write()
            .expect("in-memory curated store write")
            .insert(object_path.into(), payload);
    }

    pub fn remove_object(&self, object_path: &str) {
        self.objects
            .write()
            .expect("in-memory curated store write")
            .remove(object_path);
    }

    pub fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .objects
            .read()
            .expect("in-memory curated store read")
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    pub async fn load_orthogonal_diagnostics(
        &self,
        as_of: &str,
    ) -> Result<Option<Vec<OrthogonalFactorRow>>> {
        let path = snapshot_object_path(as_of, ARTIFACT_ORTHOGONAL_DIAGNOSTICS);
        self.read_json(&path)
    }

    fn read_json<T: DeserializeOwned>(&self, object_path: &str) -> Result<Option<T>> {
        let guard = self.objects.read().expect("in-memory curated store read");
        let Some(bytes) = guard.get(object_path) else {
            return Ok(None);
        };
        let parsed: T = serde_json::from_slice(bytes).map_err(|e| {
            NamiError::Unavailable(format!(
                "In-memory curated JSON decode failed for {object_path}: {e}"
            ))
        })?;
        Ok(Some(parsed))
    }

    fn read_time_series(&self, as_of: &str, filename: &str) -> Result<Option<TimeSeriesMatrix>> {
        let path = snapshot_object_path(as_of, filename);
        let Some(cached) = self.read_json::<CachedTimeSeries>(&path)? else {
            return Ok(None);
        };
        let matrix = TimeSeriesMatrix::from_cache_payload(cached).ok_or_else(|| {
            NamiError::Unavailable(format!("Malformed curated time-series artifact: {path}"))
        })?;
        Ok(Some(matrix))
    }
}

#[async_trait]
impl CuratedFactorStore for InMemoryCuratedFactorStore {
    async fn load_latest_manifest(&self) -> Result<Option<CuratedManifest>> {
        self.read_json(&latest_manifest_object_path())
    }

    async fn load_factor_returns_weekly(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.read_time_series(as_of, ARTIFACT_FACTOR_RETURNS_WEEKLY)
    }

    async fn load_factor_prices_weekly(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.read_time_series(as_of, ARTIFACT_FACTOR_PRICES_WEEKLY)
    }

    async fn load_factor_covariance(&self, as_of: &str) -> Result<Option<CovarianceMatrix>> {
        let path = snapshot_object_path(as_of, ARTIFACT_FACTOR_COV_156W);
        let Some(raw) = self.read_json::<SerializedCovarianceMatrix>(&path)? else {
            return Ok(None);
        };
        let cov = raw.into_cov().ok_or_else(|| {
            NamiError::Unavailable(format!("Malformed curated covariance artifact: {path}"))
        })?;
        Ok(Some(cov))
    }

    async fn load_event_returns_matrix(&self, as_of: &str) -> Result<Option<EventReturnsMatrix>> {
        let path = snapshot_object_path(as_of, ARTIFACT_EVENT_RETURNS_MATRIX);
        let Some(cached) = self.read_json::<CachedEventMatrix>(&path)? else {
            return Ok(None);
        };
        let matrix = EventReturnsMatrix::from_cache_payload(cached).ok_or_else(|| {
            NamiError::Unavailable(format!("Malformed curated event-returns artifact: {path}"))
        })?;
        Ok(Some(matrix))
    }

    async fn load_regime_indicators(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.read_time_series(as_of, ARTIFACT_REGIME_INDICATORS)
    }

    async fn load_macro_curves_fred(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.read_time_series(as_of, ARTIFACT_MACRO_CURVES_FRED)
    }

    async fn load_macro_curves_jgb(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        self.read_time_series(as_of, ARTIFACT_MACRO_CURVES_JGB)
    }

    async fn load_display_fx_rates(&self, as_of: &str) -> Result<Option<DisplayFxRatesResponse>> {
        let path = snapshot_object_path(as_of, ARTIFACT_DISPLAY_FX_RATES);
        self.read_json(&path)
    }

    async fn publish_snapshot(&self, bundle: &CuratedSnapshotBundle) -> Result<CuratedManifest> {
        let (prepared, manifest, manifest_bytes) = prepare_snapshot_artifacts(bundle)?;
        let as_of = manifest.as_of_date.clone();
        let mut guard = self.objects.write().expect("in-memory curated store write");
        for artifact in prepared {
            guard.insert(
                snapshot_object_path(&as_of, artifact.filename),
                artifact.payload,
            );
        }
        guard.insert(
            snapshot_object_path(&as_of, ARTIFACT_MANIFEST),
            manifest_bytes.clone(),
        );
        guard.insert(latest_manifest_object_path(), manifest_bytes);
        Ok(manifest)
    }

    async fn record_failed_run(
        &self,
        as_of: &str,
        generated_at: &str,
        manifest: &CuratedManifest,
    ) -> Result<String> {
        let path = failed_run_object_path(as_of, generated_at);
        let mut audit = manifest.clone();
        audit.published = false;
        let payload = serde_json::to_vec(&audit).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize failed-run manifest: {e}"))
        })?;
        self.objects
            .write()
            .expect("in-memory curated store write")
            .insert(path.clone(), payload);
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcp_auth::StaticTokenProvider;
    use crate::test_http::{MockResponse, MockServer};
    use chrono::Duration as ChronoDuration;
    use nami_core::curated::{CuratedQaReport, CURATED_SCHEMA_VERSION};
    use nami_core::universe::{factor_names, factor_universe_version};
    use nami_core::MARKET_CACHE_VERSION;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    /// Refuses the first `failures` token requests with the error that `error` builds.
    struct FailingTokenProvider {
        calls: AtomicUsize,
        failures: usize,
        error: fn(String) -> NamiError,
    }

    impl FailingTokenProvider {
        fn new(failures: usize, error: fn(String) -> NamiError) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                failures,
                error,
            })
        }
    }

    #[async_trait]
    impl AccessTokenProvider for FailingTokenProvider {
        async fn access_token(&self) -> Result<String> {
            if self.calls.fetch_add(1, Ordering::SeqCst) < self.failures {
                return Err((self.error)("token request timed out".to_string()));
            }
            Ok("tok-late".to_string())
        }

        async fn verify_ready(&self) -> Result<()> {
            Ok(())
        }
    }

    /// Announces the whole `body` for every request, but hangs up halfway through it for the
    /// first `broken` ones. Returns the base URL and the request counter.
    async fn serve_breaking_off(body: String, broken: usize) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0_u8; 4096];
                let _ = stream.read(&mut request).await;
                let sent = if seen.fetch_add(1, Ordering::SeqCst) < broken {
                    &body[..body.len() / 2]
                } else {
                    &body[..]
                };
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sent}",
                    body.len()
                );
                let _ = stream.write_all(wire.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        (base_url, requests)
    }

    fn manifest_json(as_of: &str) -> String {
        serde_json::to_string(&sample_bundle(as_of).manifest).unwrap()
    }

    fn sample_bundle(as_of: &str) -> CuratedSnapshotBundle {
        let cols = vec!["SPY".to_string(), "QQQ".to_string()];
        let prices = TimeSeriesMatrix {
            dates: vec![d(2026, 12, 1), d(2026, 12, 8)],
            columns: cols.clone(),
            rows: vec![vec![500.0, 400.0], vec![510.0, 408.0]],
        };
        let returns = TimeSeriesMatrix {
            dates: vec![d(2026, 12, 8)],
            columns: cols.clone(),
            rows: vec![vec![0.02, 0.02]],
        };
        let cov = CovarianceMatrix {
            factors: cols,
            data: vec![vec![0.0004, 0.0003], vec![0.0003, 0.0005]],
        };
        let ortho = vec![OrthogonalFactorRow {
            factor: "QQQ".to_string(),
            spy_beta: 1.15,
            spy_r2: 0.88,
            resid_vol_weekly: 0.012,
            spy_corr: 0.94,
        }];
        let events = EventReturnsMatrix {
            event_ids: vec!["covid-crash-2020".to_string()],
            factors: vec!["SPY".to_string(), "XLC".to_string()],
            rows: vec![vec![-0.33, f64::NAN]],
        };
        let regime = TimeSeriesMatrix {
            dates: vec![d(2026, 12, 8)],
            columns: vec!["^VIX".to_string(), "^VIX3M".to_string(), "^TNX".to_string()],
            rows: vec![vec![15.0, 17.0, 4.2]],
        };
        let fred = TimeSeriesMatrix {
            dates: vec![d(2026, 12, 8)],
            columns: vec!["us2y_yield_pct".to_string(), "us10y_yield_pct".to_string()],
            rows: vec![vec![4.1, 4.3]],
        };
        let mut rates = IndexMap::new();
        rates.insert("JPY".to_string(), 154.5);
        rates.insert("EUR".to_string(), 0.92);
        rates.insert("GBP".to_string(), 0.78);
        let mut fx_as_of = IndexMap::new();
        fx_as_of.insert("JPY".to_string(), as_of.to_string());
        fx_as_of.insert("EUR".to_string(), as_of.to_string());
        fx_as_of.insert("GBP".to_string(), as_of.to_string());
        let fx = DisplayFxRatesResponse {
            base: "USD".to_string(),
            rates,
            as_of: fx_as_of,
            source: "curated".to_string(),
        };

        let manifest = CuratedManifest {
            schema_version: CURATED_SCHEMA_VERSION.to_string(),
            as_of_date: as_of.to_string(),
            generated_at: "2026-12-10T21:15:29Z".to_string(),
            published: false,
            lookback_weeks: 156,
            factor_count: 26,
            event_count: 1,
            fred_series_count: 2,
            fred_as_of_date: Some("2026-12-08".to_string()),
            jgb_series_count: 0,
            jgb_as_of_date: None,
            factor_universe_version: factor_universe_version().to_string(),
            events_version: "ev-v1".to_string(),
            market_cache_version: MARKET_CACHE_VERSION.to_string(),
            shrinkage_delta: Some(0.08),
            cov_condition_number: Some(12.5),
            cov_min_eigenvalue: Some(0.0001),
            storage_bytes_total: 0,
            artifacts: IndexMap::new(),
            qa: CuratedQaReport {
                passed: true,
                blocking_failures: Vec::new(),
                advisory_warnings: Vec::new(),
                checks: Vec::new(),
            },
        };

        CuratedSnapshotBundle {
            manifest,
            factor_prices_weekly: prices,
            factor_returns_weekly: returns,
            factor_cov_156w: cov,
            orthogonal_diagnostics: ortho,
            event_returns_matrix: events,
            regime_indicators: Some(regime),
            macro_curves_fred: Some(fred),
            macro_curves_jgb: None,
            display_fx_rates: Some(fx),
        }
    }

    #[tokio::test]
    async fn in_memory_store_publishes_computes_sha256_roundtrips_and_records_failed_runs() {
        let store = InMemoryCuratedFactorStore::new();
        assert!(store.load_latest_manifest().await.unwrap().is_none());

        let bundle = sample_bundle("2026-12-10");
        let published = store.publish_snapshot(&bundle).await.unwrap();
        assert!(published.published);
        assert_eq!(published.artifacts.len(), 8);

        let mut expected_total = 0;
        for (filename, meta) in &published.artifacts {
            let path = snapshot_object_path("2026-12-10", filename);
            let raw = store.object_bytes(&path).expect("artifact stored");
            assert_eq!(meta.bytes, raw.len());
            assert_eq!(meta.sha256, hex::encode(Sha256::digest(&raw)));
            expected_total += meta.bytes;
        }
        assert_eq!(published.storage_bytes_total, expected_total);

        let loaded_manifest = store.load_latest_manifest().await.unwrap().unwrap();
        assert_eq!(loaded_manifest, published);

        let prices = store
            .load_factor_prices_weekly("2026-12-10")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(prices.dates, bundle.factor_prices_weekly.dates);

        let returns = store
            .load_factor_returns_weekly("2026-12-10")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(returns.rows, bundle.factor_returns_weekly.rows);

        let cov = store
            .load_factor_covariance("2026-12-10")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cov.factors, bundle.factor_cov_156w.factors);
        assert_eq!(cov.data, bundle.factor_cov_156w.data);

        let ortho = store
            .load_orthogonal_diagnostics("2026-12-10")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ortho, bundle.orthogonal_diagnostics);

        let ev = store
            .load_event_returns_matrix("2026-12-10")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ev.event_ids, bundle.event_returns_matrix.event_ids);
        assert!(ev.rows[0][1].is_nan());

        let regime = store
            .load_regime_indicators("2026-12-10")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(regime.columns.len(), 3);

        let fred = store
            .load_macro_curves_fred("2026-12-10")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fred.columns, vec!["us2y_yield_pct", "us10y_yield_pct"]);

        let fx = store
            .load_display_fx_rates("2026-12-10")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fx, bundle.display_fx_rates.unwrap());

        // Missing snapshot date -> Ok(None)
        assert!(store
            .load_factor_returns_weekly("2025-01-01")
            .await
            .unwrap()
            .is_none());

        // Recording a failed run writes to failed/ and MUST NOT overwrite latest.json
        let mut failed_manifest = published.clone();
        failed_manifest.as_of_date = "2026-12-11".to_string();
        failed_manifest.qa.passed = false;
        failed_manifest.qa.blocking_failures = vec!["factor_columns_complete".to_string()];

        let failed_path = store
            .record_failed_run("2026-12-11", "2026-12-11T21:15:29Z", &failed_manifest)
            .await
            .unwrap();
        assert_eq!(
            failed_path,
            format!("{CURATED_PREFIX}/failed/2026-12-11_2026-12-11T21-15-29Z.json")
        );
        let stored_fail: CuratedManifest =
            serde_json::from_slice(&store.object_bytes(&failed_path).unwrap()).unwrap();
        assert!(!stored_fail.published);
        assert!(!stored_fail.qa.passed);

        // latest.json still points to the healthy 2026-12-10 snapshot!
        let still_latest = store.load_latest_manifest().await.unwrap().unwrap();
        assert_eq!(still_latest.as_of_date, "2026-12-10");
        assert!(still_latest.published);
    }

    #[tokio::test]
    async fn gcs_store_uploads_latest_json_strictly_last_verifies_sha256_and_isolates_failed_runs()
    {
        let objects = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let upload_order = Arc::new(Mutex::new(Vec::<String>::new()));
        let obj_srv = objects.clone();
        let ord_srv = upload_order.clone();

        let server = MockServer::start(move |req| {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer tok-curated")
            );
            if req.method == "POST" {
                let name_enc = req.path.split_once("&name=").map(|(_, v)| v).unwrap_or("");
                let name = name_enc.replace("%2F", "/");
                ord_srv.lock().unwrap().push(name.clone());
                obj_srv.lock().unwrap().insert(name, req.body.clone());
                MockResponse::json(200, serde_json::json!({ "ok": true }))
            } else if req.method == "GET" {
                let trimmed = req
                    .path
                    .strip_prefix("/storage/v1/b/nami-test/o/")
                    .and_then(|s| s.strip_suffix("?alt=media"))
                    .unwrap_or("");
                let name = trimmed.replace("%2F", "/");
                let guard = obj_srv.lock().unwrap();
                match guard.get(&name) {
                    Some(body) => MockResponse {
                        status: 200,
                        content_type: "application/json".to_string(),
                        body: body.clone(),
                    },
                    None => MockResponse::text(404, "not found"),
                }
            } else {
                MockResponse::text(405, "method not allowed")
            }
        })
        .await;

        let auth = Arc::new(StaticTokenProvider::new("tok-curated"));
        let store = GcsCuratedFactorStore::with_base_url("nami-test", auth, server.base_url())
            .unwrap()
            .with_retry_delays(vec![0, 0]);

        // 404 -> Ok(None) before publish
        assert!(store.load_latest_manifest().await.unwrap().is_none());

        let bundle = sample_bundle("2026-12-10");
        let published = store.publish_snapshot(&bundle).await.unwrap();

        // Verify upload order: all 8 artifacts first, then snapshot manifest.json, then latest.json STRICTLY LAST!
        let order = upload_order.lock().unwrap().clone();
        assert_eq!(order.len(), 10);
        assert_eq!(
            order[order.len() - 2],
            snapshot_object_path("2026-12-10", ARTIFACT_MANIFEST)
        );
        assert_eq!(order[order.len() - 1], latest_manifest_object_path());
        for path in &order[..8] {
            assert!(path.starts_with(&format!("{CURATED_PREFIX}/snapshots/2026-12-10/")));
            assert!(!path.ends_with("manifest.json"));
        }

        // Verify SHA-256 and byte counts against raw uploaded GCS payloads
        let stored_map = objects.lock().unwrap().clone();
        for (filename, meta) in &published.artifacts {
            let path = snapshot_object_path("2026-12-10", filename);
            let raw = stored_map.get(&path).expect("uploaded artifact").as_bytes();
            assert_eq!(meta.bytes, raw.len());
            assert_eq!(meta.sha256, hex::encode(Sha256::digest(raw)));
        }

        // Round-trip reads over HTTP
        let latest = store.load_latest_manifest().await.unwrap().unwrap();
        assert_eq!(latest, published);
        assert!(store
            .load_factor_covariance("2026-12-10")
            .await
            .unwrap()
            .is_some());
        assert!(store
            .load_macro_curves_fred("2026-12-10")
            .await
            .unwrap()
            .is_some());
        assert!(store
            .load_display_fx_rates("2026-12-10")
            .await
            .unwrap()
            .is_some());

        // record_failed_run writes ONLY under failed/ and never touches latest.json
        let prev_uploads = upload_order.lock().unwrap().len();
        let mut fail_manifest = published.clone();
        fail_manifest.as_of_date = "2026-12-11".to_string();
        fail_manifest.qa.passed = false;
        let fail_path = store
            .record_failed_run("2026-12-11", "2026-12-11T05:00:00Z", &fail_manifest)
            .await
            .unwrap();
        let new_order = upload_order.lock().unwrap().clone();
        assert_eq!(new_order.len(), prev_uploads + 1);
        assert_eq!(new_order.last().unwrap(), &fail_path);
        assert!(fail_path.starts_with(&format!("{CURATED_PREFIX}/failed/2026-12-11_")));
        assert_eq!(
            store
                .load_latest_manifest()
                .await
                .unwrap()
                .unwrap()
                .as_of_date,
            "2026-12-10"
        );
    }

    #[tokio::test]
    async fn a_token_that_fails_at_first_is_requested_again() {
        let server = MockServer::start(|req| {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer tok-late")
            );
            MockResponse::text(200, manifest_json("2026-12-10"))
        })
        .await;
        let auth = FailingTokenProvider::new(2, NamiError::Unavailable);
        let store =
            GcsCuratedFactorStore::with_base_url("nami-test", auth.clone(), server.base_url())
                .unwrap()
                .with_retry_delays(vec![0, 0]);

        let manifest = store.load_latest_manifest().await.unwrap().unwrap();

        assert_eq!(manifest.as_of_date, "2026-12-10");
        assert_eq!(auth.calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_busy_store_is_asked_again() {
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        let server = MockServer::start(move |_| match seen.fetch_add(1, Ordering::SeqCst) {
            0 => MockResponse::text(503, "busy"),
            _ => MockResponse::text(200, manifest_json("2026-12-10")),
        })
        .await;
        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let store = GcsCuratedFactorStore::with_base_url("nami-test", auth, server.base_url())
            .unwrap()
            .with_retry_delays(vec![0, 0]);

        let manifest = store.load_latest_manifest().await.unwrap().unwrap();

        assert_eq!(manifest.as_of_date, "2026-12-10");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_download_that_breaks_off_is_started_again() {
        let (base_url, requests) = serve_breaking_off(manifest_json("2026-12-10"), 1).await;
        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let store = GcsCuratedFactorStore::with_base_url("nami-test", auth, base_url)
            .unwrap()
            .with_retry_delays(vec![0, 0]);

        let manifest = store.load_latest_manifest().await.unwrap().unwrap();

        assert_eq!(manifest.as_of_date, "2026-12-10");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_lasting_outage_ends_after_three_attempts() {
        let (base_url, requests) =
            serve_breaking_off(manifest_json("2026-12-10"), usize::MAX).await;

        let no_token = FailingTokenProvider::new(usize::MAX, NamiError::Unavailable);
        let store = GcsCuratedFactorStore::with_base_url("nami-test", no_token.clone(), &base_url)
            .unwrap()
            .with_retry_delays(vec![0, 0]);
        let err = store.load_latest_manifest().await.unwrap_err();
        assert!(matches!(err, NamiError::Unavailable(_)));
        assert_eq!(no_token.calls.load(Ordering::SeqCst), 3);
        assert_eq!(requests.load(Ordering::SeqCst), 0);

        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let store = GcsCuratedFactorStore::with_base_url("nami-test", auth, base_url)
            .unwrap()
            .with_retry_delays(vec![0, 0]);
        let err = store.load_latest_manifest().await.unwrap_err();
        assert!(matches!(err, NamiError::Unavailable(_)));
        assert_eq!(requests.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_configuration_error_is_reported_at_once() {
        let auth = FailingTokenProvider::new(usize::MAX, NamiError::Config);
        let store =
            GcsCuratedFactorStore::with_base_url("nami-test", auth.clone(), "http://127.0.0.1:9")
                .unwrap()
                .with_retry_delays(vec![0, 0]);

        let err = store.load_latest_manifest().await.unwrap_err();

        assert!(matches!(err, NamiError::Config(_)));
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn gcs_store_aborts_before_latest_json_if_artifact_upload_fails() {
        let upload_paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let paths_srv = upload_paths.clone();

        let server = MockServer::start(move |req| {
            let name = req
                .path
                .split_once("&name=")
                .map(|(_, v)| v.replace("%2F", "/"))
                .unwrap_or_default();
            paths_srv.lock().unwrap().push(name.clone());
            if name.ends_with(ARTIFACT_EVENT_RETURNS_MATRIX) {
                MockResponse::text(500, "simulated GCS write failure")
            } else {
                MockResponse::json(200, serde_json::json!({ "ok": true }))
            }
        })
        .await;

        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let store = GcsCuratedFactorStore::with_base_url("nami-test", auth, server.base_url())
            .unwrap()
            .with_retry_delays(vec![0, 0]);

        let bundle = sample_bundle("2026-12-10");
        let err = store.publish_snapshot(&bundle).await.unwrap_err();
        assert!(matches!(err, NamiError::Unavailable(_)));

        let uploaded = upload_paths.lock().unwrap();
        assert!(!uploaded.iter().any(|p| p == &latest_manifest_object_path()));
        assert!(!uploaded.iter().any(|p| p.ends_with(ARTIFACT_MANIFEST)));
    }

    #[test]
    fn slice_curated_factor_returns_respects_exclusive_end_and_vintage_drops() {
        let factors = factor_names();
        let xlc_idx = factors.iter().position(|f| f == "XLC").unwrap();
        let start = d(2016, 1, 4);
        let n_weeks = 250; // ~5 years covering 2016 -> late 2020
        let xlc_launch = d(2018, 6, 25);

        let mut dates = Vec::with_capacity(n_weeks);
        let mut rows = Vec::with_capacity(n_weeks);
        for w in 0..n_weeks {
            let dt = start + ChronoDuration::days((w as i64) * 7);
            dates.push(dt);
            let mut row = Vec::with_capacity(factors.len());
            for ci in 0..factors.len() {
                if ci == xlc_idx && dt < xlc_launch {
                    row.push(f64::NAN);
                } else {
                    row.push(0.001 * ((w % 7) as f64 - 3.0) + 0.0001 * (ci as f64));
                }
            }
            rows.push(row);
        }

        let full = TimeSeriesMatrix {
            dates: dates.clone(),
            columns: factors.clone(),
            rows,
        };

        // 1. Live slice (end = None, lookback = 100): all 28 factors kept, trailing 100 rows, valid history
        let (live_raw, live_hist) = slice_curated_factor_returns_with_history(&full, None, 100);
        assert_eq!(live_raw.n_rows(), 100);
        assert_eq!(live_raw.n_cols(), 28);
        assert_eq!(*live_raw.dates.last().unwrap(), *dates.last().unwrap());
        let live_hist = live_hist.expect("live demeaned history");
        assert_eq!(live_hist.n_rows(), 100);
        assert_eq!(live_hist.n_cols(), 28);
        // Column means of demeaned history must be 0
        for ci in 0..live_hist.n_cols() {
            let mean: f64 =
                live_hist.rows.iter().map(|r| r[ci]).sum::<f64>() / (live_hist.n_rows() as f64);
            assert!(mean.abs() < 1e-12);
        }

        // 2. Exclusive-end backdate before XLC has 40 observations (cutoff = 2018-09-03):
        //    - Every surviving date is strictly < 2018-09-03
        //    - XLC has ~10 obs (< MIN_REGRESSION_WEEKS=40) -> dropped cleanly!
        //    - Remaining 27 factors have full complete rows -> demeaned history succeeds!
        let cutoff = d(2018, 9, 3);
        let (vintage_raw, vintage_hist) =
            slice_curated_factor_returns_with_history(&full, Some(cutoff), 100);
        assert_eq!(vintage_raw.n_rows(), 100);
        assert!(vintage_raw.dates.iter().all(|&dt| dt < cutoff));
        assert_eq!(vintage_raw.n_cols(), 27);
        assert!(vintage_raw.col_index("XLC").is_none());
        let vintage_hist = vintage_hist.expect("vintage demeaned history without XLC");
        assert_eq!(vintage_hist.n_cols(), 27);
        assert_eq!(vintage_hist.n_rows(), 100);

        // 3. Cutoff right on a boundary date excludes that exact date
        let exact_boundary = dates[60];
        let (exact_raw, _) =
            slice_curated_factor_returns_with_history(&full, Some(exact_boundary), 156);
        assert_eq!(exact_raw.n_rows(), 60);
        assert_eq!(*exact_raw.dates.last().unwrap(), dates[59]);

        // 4. A mid-week cutoff must not see the rest of that week
        let wednesday_close = dates[60] + ChronoDuration::days(3);
        let (midweek, _) =
            slice_curated_factor_returns_with_history(&full, Some(wednesday_close), 156);
        assert_eq!(*midweek.dates.last().unwrap(), dates[59]);
        let after_friday = dates[60] + ChronoDuration::days(5);
        let (week_done, _) =
            slice_curated_factor_returns_with_history(&full, Some(after_friday), 156);
        assert_eq!(*week_done.dates.last().unwrap(), dates[60]);
    }
}
