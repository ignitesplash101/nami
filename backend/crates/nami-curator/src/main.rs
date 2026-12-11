use std::sync::Arc;
use std::time::Duration;

use nami_core::config::load_config;
use nami_core::traits::{AccessTokenProvider, CuratedFactorStore, JsonCache, MarketDataProvider};
use nami_curator::{curate_factors, parse_cli_args, summarize_outcome};
use nami_data::{
    GcpAuthProvider, GcsCuratedFactorStore, GcsJsonCache, YahooMarketData, MARKET_CACHE_PREFIX,
};

#[tokio::main]
async fn main() {
    let config = match load_config() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "severity": "ERROR",
                    "logger": "nami.curator",
                    "message": format!("Configuration error: {err}")
                })
            );
            std::process::exit(1);
        }
    };

    let opts = match parse_cli_args(std::env::args().skip(1), config.beta_lookback_weeks) {
        Ok(o) => o,
        Err(err) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "severity": "ERROR",
                    "logger": "nami.curator",
                    "message": format!("CLI error: {err}")
                })
            );
            std::process::exit(2);
        }
    };

    let http_client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "severity": "ERROR",
                    "logger": "nami.curator",
                    "message": format!("HTTP client init failed: {err}")
                })
            );
            std::process::exit(1);
        }
    };

    let auth: Arc<dyn AccessTokenProvider> = match GcpAuthProvider::from_config(&config) {
        Ok(provider) => Arc::new(provider),
        Err(err) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "severity": "ERROR",
                    "logger": "nami.curator",
                    "message": format!("GCP auth init failed: {err}")
                })
            );
            std::process::exit(1);
        }
    };

    let market_cache: Option<Arc<dyn JsonCache>> = match GcsJsonCache::new(
        &config.gcs_bucket,
        MARKET_CACHE_PREFIX,
        Arc::clone(&auth),
    ) {
        Ok(c) => Some(Arc::new(c)),
        Err(err) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "severity": "WARNING",
                    "logger": "nami.curator",
                    "message": format!("GCS market cache unavailable ({err}); continuing uncached")
                })
            );
            None
        }
    };

    let market: Arc<dyn MarketDataProvider> =
        match YahooMarketData::with_ttl(market_cache, config.market_data_cache_ttl_hours) {
            Ok(m) => Arc::new(m),
            Err(err) => {
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "severity": "ERROR",
                        "logger": "nami.curator",
                        "message": format!("Market client init failed: {err}")
                    })
                );
                std::process::exit(1);
            }
        };

    let store: Arc<dyn CuratedFactorStore> =
        match GcsCuratedFactorStore::new(&config.gcs_bucket, Arc::clone(&auth)) {
            Ok(s) => Arc::new(s),
            Err(err) => {
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "severity": "ERROR",
                        "logger": "nami.curator",
                        "message": format!("Curated GCS store init failed: {err}")
                    })
                );
                std::process::exit(1);
            }
        };

    match curate_factors(&opts, market.as_ref(), store.as_ref(), &http_client).await {
        Ok(outcome) => {
            let summary = summarize_outcome(&outcome);
            let severity = if outcome.manifest.qa.passed {
                "INFO"
            } else {
                "ERROR"
            };
            println!(
                "{}",
                serde_json::json!({
                    "severity": severity,
                    "logger": "nami.curator",
                    "message": if outcome.manifest.qa.passed {
                        "curated factor snapshot complete"
                    } else {
                        "curated factor QA blocking failure"
                    },
                    "summary": summary,
                    "checks": outcome.manifest.qa.checks,
                })
            );
            if !outcome.manifest.qa.passed {
                std::process::exit(1);
            }
        }
        Err(err) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "severity": "ERROR",
                    "logger": "nami.curator",
                    "message": format!("Curation failed: {err}")
                })
            );
            std::process::exit(1);
        }
    }
}
