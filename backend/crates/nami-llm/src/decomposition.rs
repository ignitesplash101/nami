//! Decompose a natural-language scenario into 2-4 self-contained sub-narratives
//! for counterfactual narrative-Shapley attribution, with fail-open JSON caching.

use chrono::NaiveDate;
use serde_json::{json, Value};

use nami_core::errors::{NamiError, Result};
use nami_core::hashing::decomposition_cache_key;
use nami_core::traits::JsonCache;

use crate::gemini_client::GeminiService;
use crate::prompts::PROMPT_VERSION;

/// Default cache TTL for scenario decompositions (7 days).
pub const DEFAULT_DECOMPOSITION_TTL_HOURS: u64 = 7 * 24;

fn validate_cached_sub_narratives(cached: &Value) -> Option<Vec<String>> {
    let arr = cached.get("sub_narratives")?.as_array()?;
    if !(2..=4).contains(&arr.len()) {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str()?.trim();
        if s.is_empty() {
            return None;
        }
        out.push(s.to_string());
    }
    Some(out)
}

/// Return 2-4 self-contained, causally-distinct sub-narratives.
///
/// Cache I/O is fail-open (outages degrade to recomputation/uncached return), and
/// both cached and fresh outputs are validated to contain 2-4 non-empty strings
/// so bad LLM outputs or legacy cache payloads can never poison retries.
#[allow(clippy::too_many_arguments)]
pub async fn decompose_scenario(
    scenario_text: &str,
    gemini: &GeminiService,
    cache: &dyn JsonCache,
    market_date: NaiveDate,
    portfolio_key: &str,
    model_id: &str,
    language: &str,
    ttl_hours: u64,
) -> Result<Vec<String>> {
    let key = decomposition_cache_key(
        scenario_text,
        portfolio_key,
        market_date,
        model_id,
        PROMPT_VERSION,
        language,
    );

    let cached = match cache.get_json(&key, ttl_hours).await {
        Ok(val) => val,
        Err(err) => {
            tracing::warn!("Decomposition cache read failed ({err}) — recomputing");
            None
        }
    };
    if let Some(ref val) = cached {
        if let Some(valid) = validate_cached_sub_narratives(val) {
            return Ok(valid);
        }
    }

    let out = gemini.decompose(scenario_text, language).await?;
    let sub_narratives: Vec<String> = out
        .sub_narratives
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let n = sub_narratives.len();
    if !(2..=4).contains(&n) {
        return Err(NamiError::Unavailable(format!(
            "Decomposition returned {n} sub-narratives; must be in [2, 4]. \
Sub-narratives: {sub_narratives:?}"
        )));
    }

    // Persist only AFTER range validation so an out-of-range LLM response never
    // poisons the 7-day cache for subsequent retries.
    let payload = json!({ "sub_narratives": sub_narratives });
    if let Err(err) = cache.put_json(&key, &payload).await {
        tracing::warn!("Decomposition cache write failed ({err}) — continuing");
    }

    Ok(sub_narratives)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;

    use nami_core::config::Config;
    use nami_core::traits::{GeminiTransport, GenerateContentRequest, GenerateContentResponse};

    struct InMemoryCache {
        data: Mutex<HashMap<String, Value>>,
        fail_get: Mutex<bool>,
        fail_put: Mutex<bool>,
    }

    impl InMemoryCache {
        fn new() -> Self {
            Self {
                data: Mutex::new(HashMap::new()),
                fail_get: Mutex::new(false),
                fail_put: Mutex::new(false),
            }
        }
    }

    #[async_trait]
    impl JsonCache for InMemoryCache {
        async fn get_json(&self, key: &str, _ttl_hours: u64) -> Result<Option<Value>> {
            if *self.fail_get.lock().unwrap() {
                return Err(NamiError::Unavailable("cache read down".to_string()));
            }
            Ok(self.data.lock().unwrap().get(key).cloned())
        }

        async fn put_json(&self, key: &str, data: &Value) -> Result<()> {
            if *self.fail_put.lock().unwrap() {
                return Err(NamiError::Unavailable("cache write down".to_string()));
            }
            self.data
                .lock()
                .unwrap()
                .insert(key.to_string(), data.clone());
            Ok(())
        }

        async fn delete(&self, key: &str) -> Result<()> {
            self.data.lock().unwrap().remove(key);
            Ok(())
        }
    }

    struct QueueTransport {
        responses: Mutex<VecDeque<String>>,
        calls: Mutex<Vec<GenerateContentRequest>>,
    }

    impl QueueTransport {
        fn new(items: Vec<&str>) -> Self {
            Self {
                responses: Mutex::new(items.into_iter().map(ToString::to_string).collect()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl GeminiTransport for QueueTransport {
        async fn generate_content(
            &self,
            req: &GenerateContentRequest,
        ) -> Result<GenerateContentResponse> {
            self.calls.lock().unwrap().push(req.clone());
            let text = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("queued response");
            Ok(GenerateContentResponse {
                text: Some(text),
                ..Default::default()
            })
        }

        async fn verify_ready(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn caches_valid_decomposition_and_reuses_on_hit() {
        let transport = Arc::new(QueueTransport::new(vec![
            r#"{"sub_narratives":["  rate shock ","credit widening  "]}"#,
        ]));
        let gemini = GeminiService::new(transport.clone(), &Config::default());
        let cache = InMemoryCache::new();
        let day = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();

        let first = decompose_scenario(
            "Rates spike and credit spreads widen",
            &gemini,
            &cache,
            day,
            "us_tech_growth",
            "gemini-4-hydrogen",
            "en",
            DEFAULT_DECOMPOSITION_TTL_HOURS,
        )
        .await
        .unwrap();
        assert_eq!(first, vec!["rate shock", "credit widening"]);
        assert_eq!(transport.call_count(), 1);

        let second = decompose_scenario(
            "  RATES SPIKE AND CREDIT SPREADS WIDEN  ",
            &gemini,
            &cache,
            day,
            "us_tech_growth",
            "gemini-4-hydrogen",
            "en",
            DEFAULT_DECOMPOSITION_TTL_HOURS,
        )
        .await
        .unwrap();
        assert_eq!(second, vec!["rate shock", "credit widening"]);
        assert_eq!(transport.call_count(), 1);
    }

    #[tokio::test]
    async fn rejects_out_of_range_and_ignores_poisoned_cache_entries() {
        let transport = Arc::new(QueueTransport::new(vec![
            r#"{"sub_narratives":["only one"]}"#,
            r#"{"sub_narratives":["a","b","c","d","e"]}"#,
            r#"{"sub_narratives":["rate shock","credit stress"]}"#,
            r#"{"sub_narratives":["fresh 1","fresh 2"]}"#,
            r#"{"sub_narratives":["fresh 3","fresh 4"]}"#,
        ]));
        let gemini = GeminiService::new(transport.clone(), &Config::default());
        let cache = InMemoryCache::new();
        let day = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();

        // N=1 rejected, not cached.
        let err1 = decompose_scenario("s", &gemini, &cache, day, "k", "m", "en", 24)
            .await
            .unwrap_err();
        assert!(err1.to_string().contains("in [2, 4]"));
        assert!(cache.data.lock().unwrap().is_empty());

        // N=5 rejected, not cached.
        let err5 = decompose_scenario("s", &gemini, &cache, day, "k", "m", "en", 24)
            .await
            .unwrap_err();
        assert!(err5.to_string().contains("in [2, 4]"));
        assert!(cache.data.lock().unwrap().is_empty());

        // Valid N=2 succeeds and caches.
        let ok = decompose_scenario("s", &gemini, &cache, day, "k", "m", "en", 24)
            .await
            .unwrap();
        assert_eq!(ok, vec!["rate shock", "credit stress"]);

        // Poison cache with 1 item -> recomputes cleanly.
        let key = decomposition_cache_key("s", "k", day, "m", PROMPT_VERSION, "en");
        cache
            .put_json(&key, &json!({"sub_narratives": ["stale"]}))
            .await
            .unwrap();
        let recovered1 = decompose_scenario("s", &gemini, &cache, day, "k", "m", "en", 24)
            .await
            .unwrap();
        assert_eq!(recovered1, vec!["fresh 1", "fresh 2"]);

        // Poison cache with blank string element -> recomputes cleanly.
        cache
            .put_json(&key, &json!({"sub_narratives": ["ok", "   "]}))
            .await
            .unwrap();
        let recovered2 = decompose_scenario("s", &gemini, &cache, day, "k", "m", "en", 24)
            .await
            .unwrap();
        assert_eq!(recovered2, vec!["fresh 3", "fresh 4"]);
        assert_eq!(transport.call_count(), 5);
    }

    #[tokio::test]
    async fn cache_outage_fails_open_and_ja_uses_distinct_key() {
        let transport = Arc::new(QueueTransport::new(vec![
            r#"{"sub_narratives":["part 1","part 2"]}"#,
            r#"{"sub_narratives":["要因1","要因2"]}"#,
        ]));
        let gemini = GeminiService::new(transport.clone(), &Config::default());
        let cache = InMemoryCache::new();
        *cache.fail_get.lock().unwrap() = true;
        *cache.fail_put.lock().unwrap() = true;

        let day = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let en = decompose_scenario("oil shock", &gemini, &cache, day, "k", "m", "en", 24)
            .await
            .unwrap();
        assert_eq!(en, vec!["part 1", "part 2"]);

        *cache.fail_get.lock().unwrap() = false;
        *cache.fail_put.lock().unwrap() = false;
        let ja = decompose_scenario("oil shock", &gemini, &cache, day, "k", "m", "ja", 24)
            .await
            .unwrap();
        assert_eq!(ja, vec!["要因1", "要因2"]);
        let last_req = transport.calls.lock().unwrap().last().unwrap().clone();
        assert!(last_req.user_message.contains("OUTPUT LANGUAGE"));
        assert_ne!(
            decomposition_cache_key("oil shock", "k", day, "m", PROMPT_VERSION, "en"),
            decomposition_cache_key("oil shock", "k", day, "m", PROMPT_VERSION, "ja"),
        );
    }
}
