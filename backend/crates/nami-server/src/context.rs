use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Static salt obscuring raw client IPs in logs and persistence keys.
/// Not a secret: kept constant so lockout and visitor-cardinality keys agree across instances.
pub const IP_SALT: &str = "nami.v1";

/// Allowlisted non-personal usage dimensions attached to a request's access-log line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageTags {
    pub access_mode: Option<String>,
    pub scenario_key: Option<String>,
    pub portfolio_key: Option<String>,
    pub interest_feature: Option<String>,
    pub cache_hit: Option<bool>,
    pub synthetic: Option<bool>,
    pub error_code: Option<String>,
    pub error_class: Option<String>,
    pub route: Option<String>,
}

impl UsageTags {
    /// Insert only non-null allowlisted dimensions into a structured log map.
    pub fn insert_non_null_into(&self, map: &mut Map<String, Value>) {
        if let Some(ref mode) = self.access_mode {
            map.insert("access_mode".to_string(), Value::String(mode.clone()));
        }
        if let Some(ref scenario) = self.scenario_key {
            map.insert("scenario_key".to_string(), Value::String(scenario.clone()));
        }
        if let Some(ref portfolio) = self.portfolio_key {
            map.insert(
                "portfolio_key".to_string(),
                Value::String(portfolio.clone()),
            );
        }
        if let Some(ref feature) = self.interest_feature {
            map.insert(
                "interest_feature".to_string(),
                Value::String(feature.clone()),
            );
        }
        if let Some(hit) = self.cache_hit {
            map.insert("cache_hit".to_string(), Value::Bool(hit));
        }
        if let Some(synthetic) = self.synthetic {
            map.insert("synthetic".to_string(), Value::Bool(synthetic));
        }
        if let Some(ref code) = self.error_code {
            map.insert("error_code".to_string(), Value::String(code.clone()));
        }
        if let Some(ref cls) = self.error_class {
            map.insert("error_class".to_string(), Value::String(cls.clone()));
        }
        if let Some(ref route) = self.route {
            map.insert("route".to_string(), Value::String(route.clone()));
        }
    }
}

/// Request-scoped correlation metadata installed by the HTTP middleware and
/// shared across async handlers and detached SSE worker tasks.
#[derive(Debug, Clone)]
pub struct RequestContext {
    pub request_id: String,
    pub ip_hash: String,
    pub client_ip: String,
    pub tags: Arc<Mutex<UsageTags>>,
}

impl RequestContext {
    /// Construct a fresh request context from a correlation ID and client IP string.
    pub fn new(request_id: String, client_ip: String) -> Self {
        let ip_hash = if client_ip.is_empty() {
            hash_ip(None)
        } else {
            hash_ip(Some(client_ip.as_str()))
        };
        Self {
            request_id,
            ip_hash,
            client_ip,
            tags: Arc::new(Mutex::new(UsageTags::default())),
        }
    }

    /// Record the resolved access mode (`"visitor"` or `"admin"`).
    pub fn tag_access_mode(&self, mode: impl Into<String>) {
        let mut guard = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        guard.access_mode = Some(mode.into());
    }

    /// Record non-personal scenario/portfolio run keys (`None` leaves existing values untouched).
    pub fn tag_run_dimensions(&self, scenario_key: Option<&str>, portfolio_key: Option<&str>) {
        let mut guard = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(scenario) = scenario_key {
            guard.scenario_key = Some(scenario.to_string());
        }
        if let Some(portfolio) = portfolio_key {
            guard.portfolio_key = Some(portfolio.to_string());
        }
    }

    /// Record a non-personal, allowlisted feature-interest signal key.
    pub fn tag_interest_feature(&self, feature: impl Into<String>) {
        let mut guard = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        guard.interest_feature = Some(feature.into());
    }

    /// Record whether a scenario run was served from cache.
    pub fn tag_cache_hit(&self, hit: bool) {
        let mut guard = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        guard.cache_hit = Some(hit);
    }

    /// Mark traffic originating from synthetic/pre-warm automation.
    pub fn tag_synthetic(&self, synthetic: bool) {
        let mut guard = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        guard.synthetic = Some(synthetic);
    }

    /// Record the machine-readable error code emitted for this request.
    pub fn tag_error_code(&self, code: impl Into<String>) {
        let mut guard = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        guard.error_code = Some(code.into());
    }

    /// Record normalized error class (`validation` / `auth` / `rate_limit` / `provider` / `server`).
    pub fn tag_error_class(&self, cls: impl Into<String>) {
        let mut guard = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        guard.error_class = Some(cls.into());
    }

    /// Record matched route template (e.g. `/api/portfolios/{id}`) for low-cardinality aggregation.
    pub fn tag_route(&self, route: impl Into<String>) {
        let mut guard = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        guard.route = Some(route.into());
    }

    /// Clone a point-in-time snapshot of all recorded usage tags.
    pub fn snapshot_tags(&self) -> UsageTags {
        self.tags.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Generate a 32-character lowercase hex correlation ID without hyphens.
pub fn new_request_id() -> String {
    Uuid::new_v4().simple().to_string()
}

/// Stable, non-reversible 16-hex-character hash of a client IP (`"unknown"` if absent/empty).
pub fn hash_ip(ip: Option<&str>) -> String {
    let Some(raw) = ip.filter(|s| !s.is_empty()) else {
        return "unknown".to_string();
    };
    let mut hasher = Sha256::new();
    hasher.update(IP_SALT.as_bytes());
    hasher.update(b":");
    hasher.update(raw.as_bytes());
    let digest = hex::encode(hasher.finalize());
    digest[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_ip_matches_exact_salted_sha256_prefix() {
        let h = hash_ip(Some("1.2.3.4"));
        assert_eq!(h.len(), 16);
        assert_eq!(h, hash_ip(Some("1.2.3.4")));
        assert!(!h.contains("1.2.3.4"));
        assert!(h
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        // Independent check against SHA-256("nami.v1:1.2.3.4")[:16].
        let mut hasher = Sha256::new();
        hasher.update(b"nami.v1:1.2.3.4");
        let expected = &hex::encode(hasher.finalize())[..16];
        assert_eq!(h, expected);
    }

    #[test]
    fn hash_ip_handles_none_and_empty() {
        assert_eq!(hash_ip(None), "unknown");
        assert_eq!(hash_ip(Some("")), "unknown");
        assert_ne!(hash_ip(Some("1.2.3.4")), hash_ip(Some("1.2.3.5")));
    }

    #[test]
    fn new_request_id_is_32_lowercase_hex_without_hyphens() {
        let a = new_request_id();
        let b = new_request_id();
        assert_eq!(a.len(), 32);
        assert!(!a.contains('-'));
        assert!(a
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(a, b);
    }

    #[test]
    fn request_context_tags_propagate_across_clones() {
        let ctx = RequestContext::new("req123".to_string(), "8.8.8.8".to_string());
        let cloned = ctx.clone();

        cloned.tag_access_mode("admin");
        cloned.tag_run_dimensions(Some("china_tariffs"), Some("us_tech_growth"));
        cloned.tag_run_dimensions(None, Some("japan_equity"));
        cloned.tag_interest_feature("portfolio_optimizer");
        cloned.tag_cache_hit(true);
        cloned.tag_synthetic(true);
        cloned.tag_error_code("rate_limited");

        let snap = ctx.snapshot_tags();
        assert_eq!(snap.access_mode.as_deref(), Some("admin"));
        assert_eq!(snap.scenario_key.as_deref(), Some("china_tariffs"));
        assert_eq!(snap.portfolio_key.as_deref(), Some("japan_equity"));
        assert_eq!(
            snap.interest_feature.as_deref(),
            Some("portfolio_optimizer")
        );
        assert_eq!(snap.cache_hit, Some(true));
        assert_eq!(snap.synthetic, Some(true));
        assert_eq!(snap.error_code.as_deref(), Some("rate_limited"));
    }

    #[test]
    fn usage_tags_insert_omits_none_fields() {
        let tags = UsageTags {
            access_mode: Some("visitor".to_string()),
            cache_hit: Some(false),
            ..Default::default()
        };
        let mut map = Map::new();
        tags.insert_non_null_into(&mut map);
        assert_eq!(map.len(), 2);
        assert_eq!(map["access_mode"], Value::String("visitor".to_string()));
        assert_eq!(map["cache_hit"], Value::Bool(false));
        assert!(!map.contains_key("scenario_key"));
        assert!(!map.contains_key("portfolio_key"));
        assert!(!map.contains_key("interest_feature"));
        assert!(!map.contains_key("synthetic"));
        assert!(!map.contains_key("error_code"));
    }
}
