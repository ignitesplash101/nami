use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{SecondsFormat, Utc};
use serde_json::{Map, Value};

use crate::context::RequestContext;

pub const ACCESS_LOGGER: &str = "nami.access";

/// Round latency in milliseconds to 1 decimal place, avoiding `-0.0` or non-finite JSON values.
pub fn round_latency_ms(latency_ms: f64) -> f64 {
    if !latency_ms.is_finite() {
        return 0.0;
    }
    let rounded = (latency_ms * 10.0).round() / 10.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// Build the structured JSON object for a single `nami.access` log entry.
pub fn build_access_log_payload(
    ctx: &RequestContext,
    method: &str,
    path: &str,
    status: u16,
    latency_ms: f64,
) -> Map<String, Value> {
    let mut payload = Map::new();
    let severity = if status >= 500 {
        "ERROR"
    } else if status >= 400 {
        "WARNING"
    } else {
        "INFO"
    };
    payload.insert("severity".to_string(), Value::String(severity.to_string()));
    payload.insert("message".to_string(), Value::String("request".to_string()));
    payload.insert(
        "logger".to_string(),
        Value::String(ACCESS_LOGGER.to_string()),
    );
    payload.insert(
        "time".to_string(),
        Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)),
    );
    payload.insert(
        "request_id".to_string(),
        Value::String(ctx.request_id.clone()),
    );
    payload.insert("path".to_string(), Value::String(path.to_string()));
    payload.insert("method".to_string(), Value::String(method.to_string()));
    payload.insert("status".to_string(), Value::from(status));
    payload.insert(
        "latency_ms".to_string(),
        Value::from(round_latency_ms(latency_ms)),
    );
    payload.insert("ip_hash".to_string(), Value::String(ctx.ip_hash.clone()));

    ctx.snapshot_tags().insert_non_null_into(&mut payload);
    payload
}

/// Serialize an access-log entry as a single JSON line without trailing newline.
pub fn format_access_log(
    ctx: &RequestContext,
    method: &str,
    path: &str,
    status: u16,
    latency_ms: f64,
) -> String {
    let payload = build_access_log_payload(ctx, method, path, status, latency_ms);
    Value::Object(payload).to_string()
}

/// Emit a structured JSON `nami.access` line to stderr (Cloud Logging picks up stderr JSON lines).
pub fn emit_access_log(
    ctx: &RequestContext,
    method: &str,
    path: &str,
    status: u16,
    latency_ms: f64,
) {
    let line = format_access_log(ctx, method, path, status, latency_ms);
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
}

/// Build a generic structured JSON log object matching Cloud Logging conventions.
pub fn build_json_log_payload(
    severity: &str,
    logger: &str,
    message: &str,
    extra: Option<Map<String, Value>>,
) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert(
        "severity".to_string(),
        Value::String(severity.to_ascii_uppercase()),
    );
    payload.insert("message".to_string(), Value::String(message.to_string()));
    payload.insert("logger".to_string(), Value::String(logger.to_string()));
    payload.insert(
        "time".to_string(),
        Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)),
    );
    if let Some(extra_map) = extra {
        for (k, v) in extra_map {
            payload.insert(k, v);
        }
    }
    payload
}

/// Serialize a structured JSON log record as a single JSON line without trailing newline.
pub fn format_json_log(
    severity: &str,
    logger: &str,
    message: &str,
    extra: Option<Map<String, Value>>,
) -> String {
    let payload = build_json_log_payload(severity, logger, message, extra);
    Value::Object(payload).to_string()
}

/// Emit a generic structured JSON log line to stderr.
pub fn emit_json_log(
    severity: &str,
    logger: &str,
    message: &str,
    extra: Option<Map<String, Value>>,
) {
    let line = format_json_log(severity, logger, message, extra);
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
}

fn parse_tracing_level(raw: &str) -> tracing::Level {
    match raw.trim().to_ascii_uppercase().as_str() {
        "ERROR" => tracing::Level::ERROR,
        "WARN" | "WARNING" => tracing::Level::WARN,
        "DEBUG" => tracing::Level::DEBUG,
        "TRACE" => tracing::Level::TRACE,
        _ => tracing::Level::INFO,
    }
}

struct JsonStderrSubscriber {
    nami_max_level: tracing::Level,
    next_span_id: AtomicU64,
}

#[derive(Default)]
struct JsonFieldVisitor {
    message: Option<String>,
    fields: Map<String, Value>,
}

impl tracing::field::Visit for JsonFieldVisitor {
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.fields
            .insert(field.name().to_string(), Value::from(value));
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.fields
            .insert(field.name().to_string(), Value::from(value));
    }

    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        if value.is_finite() {
            self.fields
                .insert(field.name().to_string(), Value::from(value));
        }
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.fields
            .insert(field.name().to_string(), Value::Bool(value));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields
                .insert(field.name().to_string(), Value::String(value.to_string()));
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let formatted = format!("{value:?}");
        if field.name() == "message" {
            self.message = Some(formatted);
        } else {
            self.fields
                .insert(field.name().to_string(), Value::String(formatted));
        }
    }
}

impl tracing::Subscriber for JsonStderrSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        let target = metadata.target();
        let is_nami = target.starts_with("nami_") || target.starts_with("nami.");
        if is_nami {
            *metadata.level() <= self.nami_max_level
        } else {
            *metadata.level() <= tracing::Level::WARN
        }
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
            tracing::Level::DEBUG | tracing::Level::TRACE => "DEBUG",
            tracing::Level::INFO => "INFO",
        };
        let message = visitor.message.unwrap_or_default();
        let extra = if visitor.fields.is_empty() {
            None
        } else {
            Some(visitor.fields)
        };
        emit_json_log(severity, meta.target(), &message, extra);
    }

    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Install the zero-dependency JSON stderr `tracing` subscriber so `nami_*` diagnostics
/// (Gemini finish reasons, retry notices, Firestore/market warnings) reach Cloud Logging.
pub fn install_tracing_subscriber(log_level: &str) {
    let subscriber = JsonStderrSubscriber {
        nami_max_level: parse_tracing_level(log_level),
        next_span_id: AtomicU64::new(0),
    };
    let _ = tracing::subscriber::set_global_default(subscriber);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::hash_ip;

    #[test]
    fn access_log_has_exact_fields_and_rounds_latency_to_one_decimal() {
        let ctx = RequestContext::new("req001".to_string(), "8.8.8.8".to_string());
        ctx.tag_access_mode("visitor");
        ctx.tag_run_dimensions(Some("china_tariffs"), Some("us_tech_growth"));
        ctx.tag_cache_hit(true);

        let line = format_access_log(&ctx, "POST", "/api/scenarios/run-stream", 200, 12.349);
        assert!(!line.contains('\n'));

        let parsed: Value = serde_json::from_str(&line).expect("valid JSON line");
        assert_eq!(parsed["severity"], "INFO");
        assert_eq!(parsed["message"], "request");
        assert_eq!(parsed["logger"], "nami.access");
        assert!(parsed["time"].as_str().unwrap().ends_with('Z'));
        assert_eq!(parsed["request_id"], "req001");
        assert_eq!(parsed["path"], "/api/scenarios/run-stream");
        assert_eq!(parsed["method"], "POST");
        assert_eq!(parsed["status"], 200);
        assert_eq!(parsed["latency_ms"], 12.3);
        assert_eq!(parsed["ip_hash"], hash_ip(Some("8.8.8.8")));
        assert_eq!(parsed["access_mode"], "visitor");
        assert_eq!(parsed["scenario_key"], "china_tariffs");
        assert_eq!(parsed["portfolio_key"], "us_tech_growth");
        assert_eq!(parsed["cache_hit"], true);
        assert!(parsed.get("synthetic").is_none());
        assert!(parsed.get("error_code").is_none());
    }

    #[test]
    fn round_latency_ms_handles_edge_cases() {
        assert_eq!(round_latency_ms(12.34), 12.3);
        assert_eq!(round_latency_ms(12.35), 12.4);
        assert_eq!(round_latency_ms(-0.01), 0.0);
        assert_eq!(round_latency_ms(f64::NAN), 0.0);
        assert_eq!(round_latency_ms(f64::INFINITY), 0.0);
    }

    #[test]
    fn generic_json_log_merges_extra_fields() {
        let mut extra = Map::new();
        extra.insert("request_id".to_string(), Value::String("abc".to_string()));
        extra.insert("attempt".to_string(), Value::from(2));

        let line = format_json_log("warning", "nami.llm", "retrying call", Some(extra));
        let parsed: Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(parsed["severity"], "WARNING");
        assert_eq!(parsed["logger"], "nami.llm");
        assert_eq!(parsed["message"], "retrying call");
        assert_eq!(parsed["request_id"], "abc");
        assert_eq!(parsed["attempt"], 2);
        assert!(parsed["time"].as_str().is_some());
    }
}
