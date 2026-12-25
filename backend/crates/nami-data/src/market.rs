use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Utc};
use chrono_tz::Tz;
use futures_util::stream::{self, StreamExt};
use rand::Rng;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use nami_core::errors::{NamiError, Result};
use nami_core::hashing::market_cache_key;
use nami_core::matrix::{CachedTimeSeries, TimeSeriesMatrix};
use nami_core::traits::{JsonCache, MarketDataProvider, SplitEvent};

use crate::percent_encode_component;

pub const DEFAULT_YAHOO_BASE_URL: &str = "https://query1.finance.yahoo.com";
pub const FALLBACK_YAHOO_BASE_URL: &str = "https://query2.finance.yahoo.com";
pub const MARKET_CACHE_PREFIX: &str = "market_data";
pub const MARKET_CACHE_TTL_HOURS: u64 = 24;
pub const YF_DOWNLOAD_TIMEOUT_SECONDS: u64 = 30;
pub const YF_CONCURRENCY_PERMITS: usize = 4;
const INSTRUMENT_FACTS_INTERVAL: &str = "facts";

const YAHOO_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
const YF_RETRY_DELAYS_MS: &[u64] = &[600, 1600];
const YF_JITTER_MAX_MS: u64 = 250;

const TRANSIENT_MARKERS: &[&str] = &[
    "timed out",
    "timeout",
    "rate limit",
    "too many requests",
    "429",
    "connection",
    "reset by peer",
    "temporarily unavailable",
    "ssl",
    "500",
    "502",
    "503",
    "504",
];

fn process_download_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(YF_CONCURRENCY_PERMITS)))
}

fn rate_limit_cooldown_until() -> &'static std::sync::Mutex<Option<std::time::Instant>> {
    static COOLDOWN: OnceLock<std::sync::Mutex<Option<std::time::Instant>>> = OnceLock::new();
    COOLDOWN.get_or_init(|| std::sync::Mutex::new(None))
}

fn note_rate_limit_cooldown(secs: u64) {
    let clamped = secs.clamp(1, 30);
    let until = std::time::Instant::now() + Duration::from_secs(clamped);
    let mut guard = rate_limit_cooldown_until()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(match *guard {
        Some(prev) if prev > until => prev,
        _ => until,
    });
}

async fn wait_for_rate_limit_cooldown() {
    let sleep_dur = {
        let guard = rate_limit_cooldown_until()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.and_then(|until| until.checked_duration_since(std::time::Instant::now()))
    };
    if let Some(dur) = sleep_dur {
        tokio::time::sleep(dur.min(Duration::from_secs(5))).await;
    }
}

fn is_transient_error_text(msg: &str) -> bool {
    if msg.is_empty() {
        return false;
    }
    let lower = msg.to_ascii_lowercase();
    if (lower.contains("no price data found")
        || lower.contains("no data found")
        || lower.contains("data doesn't exist"))
        && !lower.contains("timed out")
        && !lower.contains("timeout")
    {
        return false;
    }
    TRANSIENT_MARKERS.iter().any(|m| lower.contains(m))
}

#[derive(Debug, Deserialize)]
struct ChartEnvelope {
    chart: ChartBody,
}

#[derive(Debug, Deserialize)]
struct ChartBody {
    result: Option<Vec<ChartResult>>,
    error: Option<ChartError>,
}

#[derive(Debug, Deserialize)]
struct ChartError {
    code: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChartResult {
    #[serde(default)]
    meta: ChartMeta,
    timestamp: Option<Vec<i64>>,
    indicators: Option<ChartIndicators>,
    #[serde(default)]
    events: Option<ChartEvents>,
}

#[derive(Debug, Deserialize)]
struct ChartEvents {
    #[serde(default)]
    splits: BTreeMap<String, ChartSplit>,
}

#[derive(Debug, Deserialize)]
struct ChartSplit {
    date: i64,
    numerator: f64,
    denominator: f64,
}

#[derive(Debug, Default, Deserialize)]
struct ChartMeta {
    #[serde(rename = "exchangeTimezoneName")]
    exchange_timezone_name: Option<String>,
    gmtoffset: Option<i32>,
    currency: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChartIndicators {
    quote: Option<Vec<ChartQuote>>,
    adjclose: Option<Vec<ChartAdjClose>>,
}

#[derive(Debug, Deserialize)]
struct ChartQuote {
    close: Option<Vec<Option<f64>>>,
}

#[derive(Debug, Deserialize)]
struct ChartAdjClose {
    adjclose: Option<Vec<Option<f64>>>,
}

#[derive(Debug)]
enum SymbolOutcome {
    Series(BTreeMap<NaiveDate, f64>),
    PermanentEmpty,
    TransientError(String),
}

/// What the provider reports about an instrument besides its closes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct InstrumentFacts {
    #[serde(default)]
    quote_currency: Option<String>,
    #[serde(default)]
    splits: Vec<SplitEvent>,
}

impl InstrumentFacts {
    fn from_chart(chart: &ChartResult) -> Self {
        let mut splits: Vec<SplitEvent> = chart
            .events
            .iter()
            .flat_map(|e| e.splits.values())
            .filter(|s| {
                s.numerator.is_finite()
                    && s.denominator.is_finite()
                    && s.numerator > 0.0
                    && s.denominator > 0.0
            })
            .filter_map(|s| {
                Some(SplitEvent {
                    date: timestamp_to_local_date(s.date, &chart.meta)?,
                    numerator: s.numerator,
                    denominator: s.denominator,
                })
            })
            .collect();
        splits.sort_by_key(|s| s.date);
        Self {
            quote_currency: chart.quote_currency(),
            splits,
        }
    }
}

impl ChartResult {
    fn quote_currency(&self) -> Option<String> {
        self.meta
            .currency
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
    }
}

fn timestamp_to_local_date(ts: i64, meta: &ChartMeta) -> Option<NaiveDate> {
    let dt_utc = DateTime::<Utc>::from_timestamp(ts, 0)?;
    if let Some(ref tz_name) = meta.exchange_timezone_name {
        if let Ok(tz) = tz_name.parse::<Tz>() {
            return Some(dt_utc.with_timezone(&tz).date_naive());
        }
    }
    if let Some(offset_secs) = meta.gmtoffset {
        if let Some(fixed) = FixedOffset::east_opt(offset_secs) {
            return Some(dt_utc.with_timezone(&fixed).date_naive());
        }
    }
    Some(dt_utc.date_naive())
}

fn normalize_bar_date(d: NaiveDate, interval: &str) -> NaiveDate {
    if interval == "1wk" {
        let days_since_mon = u64::from(d.weekday().num_days_from_monday());
        d.checked_sub_days(chrono::Days::new(days_since_mon))
            .unwrap_or(d)
    } else {
        d
    }
}

/// `Ok(None)` when the provider has nothing for the symbol, `Err` when a retry may help.
fn parse_chart(body: &str) -> std::result::Result<Option<ChartResult>, String> {
    let envelope: ChartEnvelope =
        serde_json::from_str(body).map_err(|err| format!("invalid chart JSON response: {err}"))?;

    if let Some(err) = envelope.chart.error {
        let code = err.code.unwrap_or_default();
        let desc = err.description.unwrap_or_default();
        let combined = format!("{code}: {desc}");
        if is_transient_error_text(&combined) {
            return Err(combined);
        }
        return Ok(None);
    }

    Ok(envelope
        .chart
        .result
        .and_then(|results| results.into_iter().next()))
}

fn chart_series(
    first: ChartResult,
    interval: &str,
    end: Option<NaiveDate>,
    auto_adjust: bool,
) -> SymbolOutcome {
    let Some(timestamps) = first.timestamp else {
        return SymbolOutcome::PermanentEmpty;
    };
    if timestamps.is_empty() {
        return SymbolOutcome::PermanentEmpty;
    }

    let raw_closes: Vec<Option<f64>> = first
        .indicators
        .as_ref()
        .and_then(|ind| ind.quote.as_ref())
        .and_then(|q| q.first())
        .and_then(|q| q.close.clone())
        .unwrap_or_default();

    let adj_closes: Vec<Option<f64>> = if auto_adjust {
        first
            .indicators
            .as_ref()
            .and_then(|ind| ind.adjclose.as_ref())
            .and_then(|a| a.first())
            .and_then(|a| a.adjclose.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    // BTreeMap deduplicates bars that map to the same date, keeping the LAST valid bar.
    let mut series: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    for (idx, ts) in timestamps.into_iter().enumerate() {
        let Some(local_date) = timestamp_to_local_date(ts, &first.meta) else {
            continue;
        };
        let aligned_date = normalize_bar_date(local_date, interval);
        if let Some(end_date) = end {
            if local_date >= end_date || aligned_date >= end_date {
                continue;
            }
        }

        let price = if auto_adjust {
            adj_closes
                .get(idx)
                .and_then(|v| *v)
                .filter(|v| v.is_finite())
                .or_else(|| {
                    raw_closes
                        .get(idx)
                        .and_then(|v| *v)
                        .filter(|v| v.is_finite())
                })
        } else {
            raw_closes
                .get(idx)
                .and_then(|v| *v)
                .filter(|v| v.is_finite())
        };

        if let Some(px) = price {
            // For `1wk` bars, Yahoo appends a mid-week live intraday tick after the
            // canonical Monday bar for the same week; keep the canonical Monday bar
            // so cross-exchange weekly regressions stay synchronized.
            if interval == "1wk" && local_date != aligned_date && series.contains_key(&aligned_date)
            {
                continue;
            }
            series.insert(aligned_date, px);
        }
    }

    if series.is_empty() {
        SymbolOutcome::PermanentEmpty
    } else {
        SymbolOutcome::Series(series)
    }
}

fn date_to_midnight_utc_timestamp(d: NaiveDate) -> i64 {
    d.and_hms_opt(0, 0, 0)
        .expect("valid midnight")
        .and_utc()
        .timestamp()
}

fn resolve_start_date(
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    lookback_periods: Option<usize>,
    days_per_period: i64,
) -> Option<NaiveDate> {
    if start.is_some() {
        return start;
    }
    let lookback = lookback_periods?;
    // Anchor open-ended lookbacks on NYSE market clock (`latest_market_date`), not UTC midnight,
    // so live (`end=None`) and explicit-latest-date requests compute identical lookback windows.
    let anchor = end.unwrap_or_else(nami_core::calendar::latest_market_date);
    let delta_days = (lookback as u64).saturating_mul(days_per_period.max(0) as u64);
    Some(
        anchor
            .checked_sub_days(chrono::Days::new(delta_days))
            .unwrap_or_else(nami_core::calendar::min_market_date),
    )
}

fn assemble_outer_join(
    sorted_tickers: &[String],
    fetched: &HashMap<String, BTreeMap<NaiveDate, f64>>,
) -> TimeSeriesMatrix {
    let mut all_dates: BTreeSet<NaiveDate> = BTreeSet::new();
    let mut columns: Vec<String> = Vec::new();
    for ticker in sorted_tickers {
        if let Some(series) = fetched.get(ticker) {
            if !series.is_empty() {
                columns.push(ticker.clone());
                all_dates.extend(series.keys().copied());
            }
        }
    }

    if columns.is_empty() || all_dates.is_empty() {
        return TimeSeriesMatrix::empty();
    }

    let dates: Vec<NaiveDate> = all_dates.into_iter().collect();
    let mut rows: Vec<Vec<f64>> = Vec::with_capacity(dates.len());
    for d in &dates {
        let mut row = Vec::with_capacity(columns.len());
        for ticker in &columns {
            let val = fetched
                .get(ticker)
                .and_then(|s| s.get(d).copied())
                .unwrap_or(f64::NAN);
            row.push(val);
        }
        rows.push(row);
    }

    TimeSeriesMatrix {
        dates,
        columns,
        rows,
    }
    .dropna_all_rows()
    .dropna_all_cols()
}

/// Direct Yahoo Finance Chart v8 market-data provider with process-wide concurrency
/// gating (4 permits), transient partial-batch recovery, and fail-open complete-batch
/// JSON caching.
pub struct YahooMarketData {
    client: reqwest::Client,
    cache: Option<Arc<dyn JsonCache>>,
    cache_ttl_hours: u64,
    base_url: String,
    retry_delays_ms: Vec<u64>,
    jitter_max_ms: u64,
    quote_currencies: Mutex<HashMap<String, Option<String>>>,
    instrument_facts: Mutex<HashMap<String, (NaiveDate, InstrumentFacts)>>,
}

struct FetchPricesParams<'a> {
    tickers: &'a [String],
    interval: &'a str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    lookback_periods: Option<usize>,
    days_per_period: i64,
    auto_adjust: bool,
}

impl YahooMarketData {
    pub fn new(cache: Option<Arc<dyn JsonCache>>) -> Result<Self> {
        Self::with_options(DEFAULT_YAHOO_BASE_URL, cache, MARKET_CACHE_TTL_HOURS)
    }

    pub fn with_ttl(cache: Option<Arc<dyn JsonCache>>, cache_ttl_hours: u64) -> Result<Self> {
        Self::with_options(DEFAULT_YAHOO_BASE_URL, cache, cache_ttl_hours)
    }

    pub fn with_base_url(
        base_url: impl Into<String>,
        cache: Option<Arc<dyn JsonCache>>,
    ) -> Result<Self> {
        Self::with_options(base_url, cache, MARKET_CACHE_TTL_HOURS)
    }

    pub fn with_options(
        base_url: impl Into<String>,
        cache: Option<Arc<dyn JsonCache>>,
        cache_ttl_hours: u64,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(YF_DOWNLOAD_TIMEOUT_SECONDS))
            .user_agent(YAHOO_USER_AGENT)
            .build()
            .map_err(|e| NamiError::Config(format!("Failed to build market HTTP client: {e}")))?;
        Ok(Self {
            client,
            cache,
            cache_ttl_hours,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            retry_delays_ms: YF_RETRY_DELAYS_MS.to_vec(),
            jitter_max_ms: YF_JITTER_MAX_MS,
            quote_currencies: Mutex::new(HashMap::new()),
            instrument_facts: Mutex::new(HashMap::new()),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_retry_config(mut self, delays_ms: Vec<u64>, jitter_max_ms: u64) -> Self {
        self.retry_delays_ms = delays_ms;
        self.jitter_max_ms = jitter_max_ms;
        self
    }

    async fn fetch_single_symbol(
        &self,
        symbol: &str,
        period1: i64,
        period2: i64,
        interval: &str,
        end: Option<NaiveDate>,
        auto_adjust: bool,
    ) -> SymbolOutcome {
        match self.fetch_chart(symbol, period1, period2, interval).await {
            Ok(Some(chart)) => {
                self.note_quote_currency(symbol, chart.quote_currency());
                chart_series(chart, interval, end, auto_adjust)
            }
            Ok(None) => SymbolOutcome::PermanentEmpty,
            Err(msg) => SymbolOutcome::TransientError(msg),
        }
    }

    fn note_quote_currency(&self, symbol: &str, currency: Option<String>) {
        self.quote_currencies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(symbol.to_string(), currency);
    }

    /// `Ok(None)` when the provider has nothing for the symbol, `Err` when a retry may help.
    async fn fetch_chart(
        &self,
        symbol: &str,
        period1: i64,
        period2: i64,
        interval: &str,
    ) -> std::result::Result<Option<ChartResult>, String> {
        if nami_core::portfolio::validate_ticker_symbol(symbol).is_err() {
            return Ok(None);
        }
        let encoded = percent_encode_component(symbol);
        let bases: Vec<&str> = if self.base_url == DEFAULT_YAHOO_BASE_URL {
            vec![DEFAULT_YAHOO_BASE_URL, FALLBACK_YAHOO_BASE_URL]
        } else {
            vec![self.base_url.as_str()]
        };

        let mut last_transient = String::new();
        for (idx, base) in bases.iter().enumerate() {
            wait_for_rate_limit_cooldown().await;
            let url = format!(
                "{base}/v8/finance/chart/{encoded}?period1={period1}&period2={period2}&interval={interval}&events=div%2Csplits"
            );

            let _permit = match process_download_semaphore().acquire().await {
                Ok(p) => p,
                Err(e) => return Err(format!("semaphore error: {e}")),
            };

            let resp = match self
                .client
                .get(&url)
                .header("Accept", "application/json")
                .send()
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    last_transient = format!("network error for {symbol}: {}", err.without_url());
                    if idx + 1 < bases.len() {
                        continue;
                    }
                    return Err(last_transient);
                }
            };

            let status = resp.status();
            if status == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                let retry_after = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(2);
                note_rate_limit_cooldown(retry_after);
                last_transient = format!("HTTP 429 for {symbol} (retry-after {retry_after}s)");
                if idx + 1 < bases.len() {
                    continue;
                }
                return Err(last_transient);
            }
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                tracing::warn!(
                    symbol = %symbol,
                    status = status.as_u16(),
                    host = %base,
                    "Market data upstream returned auth/bot block status"
                );
                last_transient = format!("HTTP {} auth/bot block for {symbol}", status.as_u16());
                if idx + 1 < bases.len() {
                    continue;
                }
                return Err(last_transient);
            }
            if status == reqwest::StatusCode::REQUEST_TIMEOUT || status.is_server_error() {
                last_transient = format!("HTTP {} for {symbol}", status.as_u16());
                if idx + 1 < bases.len() {
                    continue;
                }
                return Err(last_transient);
            }

            let body = match crate::read_text_limited(resp, crate::MAX_HTTP_BODY_BYTES).await {
                Ok(b) => b,
                Err(err) => {
                    last_transient = format!("body read error for {symbol}: {err}");
                    if idx + 1 < bases.len() {
                        continue;
                    }
                    return Err(last_transient);
                }
            };

            if !status.is_success() {
                if is_transient_error_text(&body) {
                    last_transient = format!("HTTP {} for {symbol}: {body}", status.as_u16());
                    if idx + 1 < bases.len() {
                        continue;
                    }
                    return Err(last_transient);
                }
                return Ok(None);
            }

            return parse_chart(&body);
        }

        Err(last_transient)
    }

    async fn retry_pause(&self, delay_base_ms: u64) {
        let jitter_ms = if self.jitter_max_ms > 0 {
            rand::thread_rng().gen_range(0..=self.jitter_max_ms)
        } else {
            0
        };
        let sleep_ms = delay_base_ms + jitter_ms;
        if sleep_ms > 0 {
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        }
    }

    /// Quote currency and full split history of one symbol, looked up once per market date.
    /// `None` when the provider could not be reached.
    ///
    /// Splits after the latest closed session are left out: prices cached under that session
    /// date still count in the old shares until the date rolls.
    async fn instrument_facts(&self, symbol: &str) -> Option<InstrumentFacts> {
        let anchor = nami_core::calendar::latest_market_date();
        let memoized = self
            .instrument_facts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(symbol)
            .filter(|(date, _)| *date == anchor)
            .map(|(_, facts)| facts.clone());
        if memoized.is_some() {
            return memoized;
        }

        let cache_key = market_cache_key(
            &[symbol.to_string()],
            INSTRUMENT_FACTS_INTERVAL,
            None,
            Some(anchor),
            true,
        );
        let mut cached = None;
        if let Some(ref cache) = self.cache {
            if let Ok(Some(val)) = cache.get_json(&cache_key, self.cache_ttl_hours).await {
                cached = serde_json::from_value::<InstrumentFacts>(val).ok();
            }
        }
        let facts = match cached {
            Some(facts) => facts,
            None => {
                let facts = self.fetch_instrument_facts(symbol, anchor).await?;
                if let Some(ref cache) = self.cache {
                    if let Ok(val) = serde_json::to_value(&facts) {
                        let _ = cache.put_json(&cache_key, &val).await;
                    }
                }
                facts
            }
        };
        self.note_quote_currency(symbol, facts.quote_currency.clone());
        self.instrument_facts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(symbol.to_string(), (anchor, facts.clone()));
        Some(facts)
    }

    async fn fetch_instrument_facts(
        &self,
        symbol: &str,
        anchor: NaiveDate,
    ) -> Option<InstrumentFacts> {
        let mut delays = self.retry_delays_ms.iter();
        loop {
            // Quarterly bars keep the response small; split events carry their exact date.
            match self
                .fetch_chart(symbol, 0, Utc::now().timestamp(), "3mo")
                .await
            {
                Ok(chart) => {
                    let mut facts = chart
                        .as_ref()
                        .map(InstrumentFacts::from_chart)
                        .unwrap_or_default();
                    facts.splits.retain(|s| s.date <= anchor);
                    return Some(facts);
                }
                Err(msg) => {
                    tracing::warn!("Instrument lookup failed for {symbol}: {msg}");
                    self.retry_pause(*delays.next()?).await;
                }
            }
        }
    }

    async fn facts_for(&self, tickers: Vec<String>) -> HashMap<String, InstrumentFacts> {
        stream::iter(tickers)
            .map(|ticker| async move {
                let facts = self.instrument_facts(&ticker).await;
                facts.map(|f| (ticker, f))
            })
            .buffer_unordered(YF_CONCURRENCY_PERMITS)
            .filter_map(|entry| async move { entry })
            .collect()
            .await
    }

    async fn fetch_batch_pass(
        &self,
        tickers: &[String],
        period1: i64,
        period2: i64,
        interval: &str,
        end: Option<NaiveDate>,
        auto_adjust: bool,
    ) -> Vec<(String, SymbolOutcome)> {
        stream::iter(tickers.iter().cloned())
            .map(|ticker| async move {
                let outcome = self
                    .fetch_single_symbol(&ticker, period1, period2, interval, end, auto_adjust)
                    .await;
                (ticker, outcome)
            })
            .buffer_unordered(YF_CONCURRENCY_PERMITS)
            .collect()
            .await
    }

    async fn fetch_prices(&self, params: FetchPricesParams<'_>) -> Result<TimeSeriesMatrix> {
        let FetchPricesParams {
            tickers,
            interval,
            start,
            end,
            lookback_periods,
            days_per_period,
            auto_adjust,
        } = params;
        if tickers.is_empty() {
            return Err(NamiError::Validation(
                "tickers must be a non-empty iterable".to_string(),
            ));
        }

        let resolved_start = resolve_start_date(start, end, lookback_periods, days_per_period);
        let mut sorted_tickers: Vec<String> = tickers.to_vec();
        sorted_tickers.sort();
        sorted_tickers.dedup();

        // Bind open-ended live queries to the effective NYSE close date so an intraday fetch
        // cannot stay pinned under `"open"` for 24h across the market close rollover.
        let cache_end_anchor = end.or_else(|| Some(nami_core::calendar::latest_market_date()));
        let cache_key = market_cache_key(
            &sorted_tickers,
            interval,
            resolved_start,
            cache_end_anchor,
            auto_adjust,
        );

        if let Some(ref cache) = self.cache {
            if let Ok(Some(val)) = cache.get_json(&cache_key, self.cache_ttl_hours).await {
                if let Ok(mut payload) = serde_json::from_value::<CachedTimeSeries>(val) {
                    let quote_currencies = std::mem::take(&mut payload.quote_currencies);
                    if let Some(mat) = TimeSeriesMatrix::from_cache_payload(payload) {
                        if !mat.is_empty() {
                            for (ticker, currency) in quote_currencies {
                                self.note_quote_currency(&ticker, currency);
                            }
                            return Ok(mat);
                        }
                    }
                }
            }
        }

        let period1 = resolved_start
            .map(date_to_midnight_utc_timestamp)
            .unwrap_or(0);
        let period2 = end
            .map(date_to_midnight_utc_timestamp)
            .unwrap_or_else(|| Utc::now().timestamp());

        let mut fetched: HashMap<String, BTreeMap<NaiveDate, f64>> = HashMap::new();
        let mut pending: Vec<String> = Vec::new();

        let initial = self
            .fetch_batch_pass(
                &sorted_tickers,
                period1,
                period2,
                interval,
                end,
                auto_adjust,
            )
            .await;
        for (ticker, outcome) in initial {
            match outcome {
                SymbolOutcome::Series(s) => {
                    fetched.insert(ticker, s);
                }
                SymbolOutcome::PermanentEmpty => {}
                SymbolOutcome::TransientError(msg) => {
                    tracing::warn!("Transient market-data error for {ticker}: {msg}");
                    pending.push(ticker);
                }
            }
        }

        // Partial-batch (and full-batch) transient recovery: retry ONLY tickers that
        // suffered transient failures (429/5xx/timeout/network), never 404 / pre-launch gaps.
        for &delay_base_ms in &self.retry_delays_ms {
            if pending.is_empty() {
                break;
            }
            self.retry_pause(delay_base_ms).await;

            let retry_results = self
                .fetch_batch_pass(&pending, period1, period2, interval, end, auto_adjust)
                .await;
            let mut next_pending = Vec::new();
            for (ticker, outcome) in retry_results {
                match outcome {
                    SymbolOutcome::Series(s) => {
                        fetched.insert(ticker, s);
                    }
                    SymbolOutcome::PermanentEmpty => {}
                    SymbolOutcome::TransientError(msg) => {
                        tracing::warn!("Transient retry error for {ticker}: {msg}");
                        next_pending.push(ticker);
                    }
                }
            }
            pending = next_pending;
        }

        let matrix = assemble_outer_join(&sorted_tickers, &fetched);
        if matrix.is_empty() {
            return Err(NamiError::Unavailable(format!(
                "market data provider returned no usable data for {sorted_tickers:?}"
            )));
        }

        // Complete-batch cache rule: write ONLY when every requested ticker is present.
        if let Some(ref cache) = self.cache {
            let all_present = matrix.columns.len() == sorted_tickers.len()
                && sorted_tickers
                    .iter()
                    .all(|t| matrix.columns.iter().any(|c| c == t));
            if all_present {
                let mut payload = matrix.to_cache_payload();
                payload.quote_currencies = self
                    .quote_currencies
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .filter(|(t, _)| matrix.columns.contains(*t))
                    .map(|(t, c)| (t.clone(), c.clone()))
                    .collect();
                if let Ok(val) = serde_json::to_value(payload) {
                    let _ = cache.put_json(&cache_key, &val).await;
                }
            }
        }

        Ok(matrix)
    }
}

#[async_trait]
impl MarketDataProvider for YahooMarketData {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix> {
        self.fetch_prices(FetchPricesParams {
            tickers,
            interval: "1wk",
            start,
            end,
            lookback_periods: lookback_weeks,
            days_per_period: 7,
            auto_adjust: true,
        })
        .await
    }

    async fn fetch_daily_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_days: Option<usize>,
        auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix> {
        self.fetch_prices(FetchPricesParams {
            tickers,
            interval: "1d",
            start,
            end,
            lookback_periods: lookback_days,
            days_per_period: 1,
            auto_adjust,
        })
        .await
    }

    async fn fetch_quote_currencies(&self, tickers: &[String]) -> HashMap<String, Option<String>> {
        let mut out: HashMap<String, Option<String>> = {
            let known = self
                .quote_currencies
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            tickers
                .iter()
                .filter_map(|t| known.get(t).map(|c| (t.clone(), c.clone())))
                .collect()
        };
        let unknown: BTreeSet<String> = tickers
            .iter()
            .filter(|t| !out.contains_key(*t))
            .cloned()
            .collect();
        for (ticker, facts) in self.facts_for(unknown.into_iter().collect()).await {
            out.insert(ticker, facts.quote_currency);
        }
        out
    }

    async fn fetch_splits(
        &self,
        tickers: &[String],
        since: NaiveDate,
    ) -> HashMap<String, Vec<SplitEvent>> {
        let unique: BTreeSet<String> = tickers.iter().cloned().collect();
        self.facts_for(unique.into_iter().collect())
            .await
            .into_iter()
            .map(|(ticker, mut facts)| {
                facts.splits.retain(|s| s.date > since);
                (ticker, facts.splits)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcs_cache::InMemoryCache;
    use crate::test_http::{MockResponse, MockServer};
    use chrono::TimeZone;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn chart_json(
        tz: &str,
        gmtoffset: i32,
        timestamps: &[i64],
        closes: &[Option<f64>],
        adjcloses: Option<&[Option<f64>]>,
    ) -> serde_json::Value {
        let mut indicators = serde_json::json!({
            "quote": [{ "close": closes }]
        });
        if let Some(adj) = adjcloses {
            indicators["adjclose"] = serde_json::json!([{ "adjclose": adj }]);
        }
        serde_json::json!({
            "chart": {
                "result": [{
                    "meta": {
                        "exchangeTimezoneName": tz,
                        "gmtoffset": gmtoffset
                    },
                    "timestamp": timestamps,
                    "indicators": indicators
                }],
                "error": null
            }
        })
    }

    #[tokio::test]
    async fn parses_auto_adjust_fallback_raw_close_and_monday_normalization() {
        // 2026-01-05 is Monday; 2026-01-07 is Wednesday (intraday tick in same week ->
        // must NOT overwrite canonical Monday 2026-01-05 bar); 2026-01-12 is Monday.
        let t_mon1 = Utc
            .with_ymd_and_hms(2026, 1, 5, 14, 30, 0)
            .unwrap()
            .timestamp();
        let t_wed1 = Utc
            .with_ymd_and_hms(2026, 1, 7, 14, 30, 0)
            .unwrap()
            .timestamp();
        let t_mon2 = Utc
            .with_ymd_and_hms(2026, 1, 12, 14, 30, 0)
            .unwrap()
            .timestamp();

        let server = MockServer::start(move |req| {
            assert!(req
                .headers
                .get("user-agent")
                .unwrap()
                .contains("Chrome/126"));
            assert_eq!(
                req.headers.get("accept").map(String::as_str),
                Some("application/json")
            );
            if req.path.starts_with("/v8/finance/chart/AAPL?") {
                // adjclose has null on 1st bar -> falls back to raw close 100.0 on auto_adjust=true
                MockResponse::json(
                    200,
                    chart_json(
                        "America/New_York",
                        -18000,
                        &[t_mon1, t_wed1, t_mon2],
                        &[Some(100.0), Some(105.0), Some(110.0)],
                        Some(&[None, Some(104.0), Some(108.0)]),
                    ),
                )
            } else {
                MockResponse::text(404, "not found")
            }
        })
        .await;

        let market = YahooMarketData::with_base_url(server.base_url(), None)
            .unwrap()
            .with_retry_config(vec![0, 0], 0);

        let weekly = market
            .fetch_weekly_prices(
                &["AAPL".to_string()],
                NaiveDate::from_ymd_opt(2026, 1, 1),
                NaiveDate::from_ymd_opt(2026, 1, 19),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            weekly.dates,
            vec![
                NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(),
                NaiveDate::from_ymd_opt(2026, 1, 12).unwrap(),
            ]
        );
        // On 2026-01-05, canonical Mon bar is preserved (Wed intraday ignored) and falls back to raw close 100.0
        assert!((weekly.rows[0][0] - 100.0).abs() < 1e-12);
        // On 2026-01-12, adjclose 108.0 preferred over raw close 110.0
        assert!((weekly.rows[1][0] - 108.0).abs() < 1e-12);

        // Raw close (auto_adjust = false) must return raw closes, ignoring adjclose
        let daily_raw = market
            .fetch_daily_prices(
                &["AAPL".to_string()],
                NaiveDate::from_ymd_opt(2026, 1, 1),
                NaiveDate::from_ymd_opt(2026, 1, 19),
                None,
                false,
            )
            .await
            .unwrap();
        assert_eq!(daily_raw.n_rows(), 3);
        assert!((daily_raw.rows[0][0] - 100.0).abs() < 1e-12);
        assert!((daily_raw.rows[2][0] - 110.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn url_encodes_special_symbols_and_excludes_end_date() {
        let seen_paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = seen_paths.clone();
        // Tokyo exchange bar on 2026-03-23 09:00 JST = 2026-03-23 00:00 UTC (at exclusive end!)
        let t_prev = Utc
            .with_ymd_and_hms(2026, 3, 20, 0, 0, 0)
            .unwrap()
            .timestamp();
        let t_end = Utc
            .with_ymd_and_hms(2026, 3, 23, 0, 0, 0)
            .unwrap()
            .timestamp();

        let server = MockServer::start(move |req| {
            seen_srv.lock().unwrap().push(req.path.clone());
            MockResponse::json(
                200,
                chart_json(
                    "Asia/Tokyo",
                    32400,
                    &[t_prev, t_end],
                    &[Some(18.5), Some(22.0)],
                    None,
                ),
            )
        })
        .await;

        let market = YahooMarketData::with_base_url(server.base_url(), None)
            .unwrap()
            .with_retry_config(vec![0, 0], 0);
        let mat = market
            .fetch_daily_prices(
                &["^VIX".to_string(), "CL=F".to_string()],
                NaiveDate::from_ymd_opt(2026, 3, 19),
                NaiveDate::from_ymd_opt(2026, 3, 23),
                None,
                true,
            )
            .await
            .unwrap();

        assert_eq!(
            mat.dates,
            vec![NaiveDate::from_ymd_opt(2026, 3, 20).unwrap()]
        );
        let paths = seen_paths.lock().unwrap();
        assert!(paths.iter().any(|p| p.contains("/chart/%5EVIX?")));
        assert!(paths.iter().any(|p| p.contains("/chart/CL%3DF?")));
    }

    #[tokio::test]
    async fn partial_batch_recovery_retries_transient_but_never_404_and_gates_cache() {
        let nvda_hits = Arc::new(AtomicUsize::new(0));
        let prelaunch_hits = Arc::new(AtomicUsize::new(0));
        let nvda_srv = nvda_hits.clone();
        let pre_srv = prelaunch_hits.clone();
        let t1 = Utc
            .with_ymd_and_hms(2026, 1, 5, 14, 30, 0)
            .unwrap()
            .timestamp();

        let server = MockServer::start(move |req| {
            if req.path.contains("/chart/AAPL?") {
                MockResponse::json(
                    200,
                    chart_json("America/New_York", -18000, &[t1], &[Some(200.0)], None),
                )
            } else if req.path.contains("/chart/NVDA?") {
                let n = nvda_srv.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    MockResponse::text(429, "Too Many Requests")
                } else {
                    MockResponse::json(
                        200,
                        chart_json("America/New_York", -18000, &[t1], &[Some(140.0)], None),
                    )
                }
            } else if req.path.contains("/chart/XLC?") {
                pre_srv.fetch_add(1, Ordering::SeqCst);
                MockResponse::text(404, "No data found")
            } else {
                MockResponse::text(404, "missing")
            }
        })
        .await;

        let cache = Arc::new(InMemoryCache::new());
        let market = YahooMarketData::with_base_url(server.base_url(), Some(cache.clone()))
            .unwrap()
            .with_retry_config(vec![0, 0], 0);

        // Batch 1: AAPL + NVDA -> NVDA recovers on retry -> COMPLETE batch gets cached!
        let mat1 = market
            .fetch_weekly_prices(
                &["NVDA".to_string(), "AAPL".to_string()],
                None,
                NaiveDate::from_ymd_opt(2026, 1, 12),
                Some(2),
            )
            .await
            .unwrap();
        assert_eq!(mat1.columns, vec!["AAPL", "NVDA"]);
        assert_eq!(nvda_hits.load(Ordering::SeqCst), 2);
        assert_eq!(cache.len(), 1);

        // Second call for same batch hits cache with ZERO additional HTTP requests!
        let mat1_cached = market
            .fetch_weekly_prices(
                &["AAPL".to_string(), "NVDA".to_string()],
                None,
                NaiveDate::from_ymd_opt(2026, 1, 12),
                Some(2),
            )
            .await
            .unwrap();
        assert_eq!(mat1_cached.columns, vec!["AAPL", "NVDA"]);
        assert_eq!(nvda_hits.load(Ordering::SeqCst), 2);

        // Batch 2: AAPL + XLC (404 pre-launch gap) -> XLC NEVER retried, incomplete batch NOT cached!
        let mat2 = market
            .fetch_weekly_prices(
                &["AAPL".to_string(), "XLC".to_string()],
                NaiveDate::from_ymd_opt(2015, 1, 1),
                NaiveDate::from_ymd_opt(2026, 1, 12),
                None,
            )
            .await
            .unwrap();
        assert_eq!(mat2.columns, vec!["AAPL"]);
        assert_eq!(prelaunch_hits.load(Ordering::SeqCst), 1);
        assert_eq!(cache.len(), 1); // unchanged — incomplete batch NOT cached!
    }

    #[tokio::test]
    async fn empty_tickers_returns_validation_error() {
        let market = YahooMarketData::new(None).unwrap();
        let err = market
            .fetch_weekly_prices(&[], None, None, Some(4))
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));
    }

    #[test]
    fn timezone_alignment_falls_back_to_gmtoffset_and_utc() {
        // 2026-01-05 22:00 UTC:
        // - In UTC+9 (gmtoffset +32400) -> 2026-01-06 07:00 -> 2026-01-06
        // - In UTC (no tz, no offset)   -> 2026-01-05
        let ts = Utc
            .with_ymd_and_hms(2026, 1, 5, 22, 0, 0)
            .unwrap()
            .timestamp();
        let meta_offset = ChartMeta {
            exchange_timezone_name: Some("Invalid/Zone".to_string()),
            gmtoffset: Some(32_400),
            currency: None,
        };
        assert_eq!(
            timestamp_to_local_date(ts, &meta_offset),
            NaiveDate::from_ymd_opt(2026, 1, 6)
        );
        let meta_utc = ChartMeta {
            exchange_timezone_name: None,
            gmtoffset: None,
            currency: None,
        };
        assert_eq!(
            timestamp_to_local_date(ts, &meta_utc),
            NaiveDate::from_ymd_opt(2026, 1, 5)
        );
    }

    #[tokio::test]
    async fn cache_read_and_write_errors_fail_open() {
        struct FailingCache;
        #[async_trait]
        impl JsonCache for FailingCache {
            async fn get_json(
                &self,
                _key: &str,
                _ttl_hours: u64,
            ) -> Result<Option<serde_json::Value>> {
                Err(NamiError::Unavailable("gcs read down".to_string()))
            }
            async fn put_json(&self, _key: &str, _data: &serde_json::Value) -> Result<()> {
                Err(NamiError::Unavailable("gcs write down".to_string()))
            }
            async fn delete(&self, _key: &str) -> Result<()> {
                Err(NamiError::Unavailable("gcs delete down".to_string()))
            }
        }

        let t1 = Utc
            .with_ymd_and_hms(2026, 1, 5, 14, 30, 0)
            .unwrap()
            .timestamp();
        let server = MockServer::start(move |_req| {
            MockResponse::json(
                200,
                chart_json("America/New_York", -18000, &[t1], &[Some(450.0)], None),
            )
        })
        .await;

        let market =
            YahooMarketData::with_base_url(server.base_url(), Some(Arc::new(FailingCache)))
                .unwrap()
                .with_retry_config(vec![0, 0], 0);
        let mat = market
            .fetch_weekly_prices(
                &["SPY".to_string()],
                NaiveDate::from_ymd_opt(2026, 1, 1),
                NaiveDate::from_ymd_opt(2026, 1, 12),
                None,
            )
            .await
            .unwrap();
        assert_eq!(mat.columns, vec!["SPY"]);
        assert!((mat.rows[0][0] - 450.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn quote_currency_and_splits_come_from_the_chart_response() {
        let stamp = |y, m, d| {
            Utc.with_ymd_and_hms(y, m, d, 14, 30, 0)
                .unwrap()
                .timestamp()
        };
        let bar = stamp(2026, 1, 5);
        let splits = serde_json::json!({
            "a": { "date": stamp(2024, 6, 10), "numerator": 10.0, "denominator": 1.0 },
            "b": { "date": stamp(2021, 7, 20), "numerator": 4.0, "denominator": 1.0 },
            "c": { "date": stamp(2020, 1, 2), "numerator": 0.0, "denominator": 1.0 }
        });
        let hits = Arc::new(AtomicUsize::new(0));
        let served = hits.clone();
        let server = MockServer::start(move |req| {
            served.fetch_add(1, Ordering::SeqCst);
            if req.path.contains("DOWN") {
                return MockResponse::text(500, "try later");
            }
            let mut body = chart_json("America/New_York", -18000, &[bar], &[Some(100.0)], None);
            let chart = &mut body["chart"]["result"][0];
            if req.path.contains("VUSA.L") {
                chart["meta"]["currency"] = "GBP".into();
            }
            if req.path.contains("NVDA") {
                chart["events"] = serde_json::json!({ "splits": splits });
            }
            MockResponse::json(200, body)
        })
        .await;
        let cache = Arc::new(InMemoryCache::new());
        let provider = || {
            YahooMarketData::with_base_url(server.base_url(), Some(cache.clone()))
                .unwrap()
                .with_retry_config(vec![0], 0)
        };
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let prices = || (Some(day(2026, 1, 1)), Some(day(2026, 1, 19)));
        let vusa = ["VUSA.L".to_string()];
        let in_pounds = HashMap::from([("VUSA.L".to_string(), Some("GBP".to_string()))]);

        // The price response already names the unit, and its cache entry keeps it.
        for market in [provider(), provider()] {
            let (start, end) = prices();
            market
                .fetch_daily_prices(&vusa, start, end, None, false)
                .await
                .unwrap();
            assert_eq!(market.fetch_quote_currencies(&vusa).await, in_pounds);
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }

        // Entries cached before the unit was kept load as before and cost one lookup.
        let old: CachedTimeSeries = serde_json::from_value(serde_json::json!({
            "dates": ["2026-01-05"], "columns": ["VUSA.L"], "rows": [[100.0]]
        }))
        .unwrap();
        assert!(old.quote_currencies.is_empty());
        assert_eq!(provider().fetch_quote_currencies(&vusa).await, in_pounds);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        let asked = ["NVDA".to_string(), "DOWN".to_string()];
        let market = provider();
        for (since, ratios) in [
            (day(2020, 1, 1), vec![4.0, 10.0]),
            (day(2024, 6, 9), vec![10.0]),
            (day(2024, 6, 10), vec![]),
        ] {
            let found = market.fetch_splits(&asked, since).await;
            let got: Vec<f64> = found["NVDA"].iter().map(SplitEvent::ratio).collect();
            assert_eq!(got, ratios, "since {since}");
            assert!(
                !found.contains_key("DOWN"),
                "a failed lookup is not 'no split'"
            );
        }
        // Answered without naming a currency: the caller may use the suffix.
        assert_eq!(
            market.fetch_quote_currencies(&asked[..1]).await["NVDA"],
            None
        );
    }
}
