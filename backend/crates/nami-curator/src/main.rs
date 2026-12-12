use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nami_core::config::load_config;
use nami_core::traits::{AccessTokenProvider, CuratedFactorStore, JsonCache, MarketDataProvider};
use nami_curator::{curate_factors, parse_cli_args, summarize_outcome};
use nami_data::{
    GcpAuthProvider, GcsCuratedFactorStore, GcsJsonCache, YahooMarketData, MARKET_CACHE_PREFIX,
};

/// Minimal JSON stderr subscriber for `tracing` WARN/ERROR events so upstream fetch
/// degradations (FRED, MOF JGB, market feeds, object storage) appear in centralized logs with zero extra crates.
struct JsonStderrSubscriber {
    next_span_id: AtomicU64,
}

#[derive(Default)]
struct JsonFieldVisitor {
    message: Option<String>,
    fields: serde_json::Map<String, serde_json::Value>,
}

impl tracing::field::Visit for JsonFieldVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let formatted = format!("{value:?}");
        if field.name() == "message" {
            self.message = Some(formatted);
        } else {
            self.fields.insert(
                field.name().to_string(),
                serde_json::Value::String(formatted),
            );
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields.insert(
                field.name().to_string(),
                serde_json::Value::String(value.to_string()),
            );
        }
    }
}

impl tracing::Subscriber for JsonStderrSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let id = self.next_span_id.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::span::Id::from_u64(id)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let meta = event.metadata();
        let mut visitor = JsonFieldVisitor::default();
        event.record(&mut visitor);
        let severity = match *meta.level() {
            tracing::Level::ERROR => "ERROR",
            tracing::Level::WARN => "WARNING",
            _ => "INFO",
        };
        let mut obj = serde_json::Map::new();
        obj.insert(
            "severity".to_string(),
            serde_json::Value::String(severity.to_string()),
        );
        obj.insert(
            "logger".to_string(),
            serde_json::Value::String(meta.target().to_string()),
        );
        obj.insert(
            "message".to_string(),
            serde_json::Value::String(visitor.message.unwrap_or_default()),
        );
        if !visitor.fields.is_empty() {
            obj.insert(
                "fields".to_string(),
                serde_json::Value::Object(visitor.fields),
            );
        }
        if let Ok(line) = serde_json::to_string(&serde_json::Value::Object(obj)) {
            eprintln!("{line}");
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[tokio::main]
async fn main() {
    let _ = tracing::subscriber::set_global_default(JsonStderrSubscriber {
        next_span_id: AtomicU64::new(0),
    });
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
