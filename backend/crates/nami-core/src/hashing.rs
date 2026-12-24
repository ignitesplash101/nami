use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{
    EVENT_MATRIX_CACHE_VERSION, MARKET_CACHE_VERSION, MIN_REGRESSION_WEEKS, REGRESSION_ESTIMATOR_ID,
};

/// Format a float matching Python's `f"{alpha:g}"` (6 significant digits, strips
/// trailing zeros, switches to scientific notation for exp < -4 or exp >= 6).
pub fn format_python_g(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let abs = v.abs();
    let exp = abs.log10().floor() as i32;
    if !(-4..6).contains(&exp) {
        let mantissa = v / 10_f64.powi(exp);
        let s = format!("{mantissa:.5}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{trimmed}e{sign}{:02}", exp.abs())
    } else {
        let dec = (5 - exp).max(0) as usize;
        let s = format!("{v:.dec$}");
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    }
}

/// Deterministic 16-hex-character SHA-256 prefix for manifest input-pin fingerprinting.
pub fn sha256_hex_16(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    hex::encode(digest)[..16].to_string()
}

/// Engine-math cache-key component matching Python `app.factors.regression.regression_spec`.
pub fn regression_spec(lookback_weeks: usize, alpha: f64, min_obs: usize) -> String {
    format!(
        "{REGRESSION_ESTIMATOR_ID}|lookback={lookback_weeks}|alpha={}|min_obs={min_obs}|weeks=complete",
        format_python_g(alpha)
    )
}

pub fn default_regression_spec(lookback_weeks: usize, alpha: f64) -> String {
    regression_spec(lookback_weeks, alpha, MIN_REGRESSION_WEEKS)
}

/// Round to 6 decimal places matching Python's `round(x, 6)` (round-half-to-even for ties
/// where representable, and formatted identically in JSON).
pub fn round_6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

/// Serialize a `serde_json::Value` identically to Python `json.dumps(obj, sort_keys=True)`:
/// - keys sorted lexicographically
/// - `", "` item separator and `": "` key-value separator
/// - floats formatted like Python (`10.0` stays `10.0`, `0.6` stays `0.6`, etc.)
pub fn python_canonical_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                format_python_float(f)
            } else {
                n.to_string()
            }
        }
        Value::String(s) => serde_json::to_string(s).unwrap(),
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(python_canonical_json).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}: {}",
                        serde_json::to_string(k).unwrap(),
                        python_canonical_json(&map[k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

fn format_python_float(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e16 {
        format!("{f:.1}")
    } else {
        serde_json::to_string(&f).unwrap()
    }
}

#[derive(Debug, Clone)]
pub struct ScenarioCacheKeyInput<'a> {
    pub scenario_text: &'a str,
    pub portfolio_key: &'a str,
    pub portfolio_holdings: &'a BTreeMap<String, f64>,
    pub market_date: NaiveDate,
    pub model_id: &'a str,
    pub prompt_version: &'a str,
    pub factor_universe_version: &'a str,
    pub events_version: &'a str,
    pub regression_spec: &'a str,
    pub position_quantities: Option<&'a BTreeMap<String, f64>>,
    pub pinned_event_ids: Option<&'a [String]>,
    pub structured_thinking_level: Option<&'a str>,
    pub selection_thinking_level: Option<&'a str>,
    pub language: &'a str,
}

fn sorted_pairs_json(map: &BTreeMap<String, f64>) -> Value {
    let mut pairs: Vec<(&String, f64)> = map.iter().map(|(t, w)| (t, round_6(*w))).collect();
    pairs.sort_by(|a, b| {
        a.0.cmp(b.0)
            .then_with(|| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    Value::Array(
        pairs
            .into_iter()
            .map(|(t, w)| {
                Value::Array(vec![
                    Value::String(t.clone()),
                    serde_json::Number::from_f64(w)
                        .map(Value::Number)
                        .unwrap_or(Value::Null),
                ])
            })
            .collect(),
    )
}

/// SHA-256 hex digest matching Python `app.utils.hashing.scenario_cache_key` byte-for-byte.
pub fn scenario_cache_key(input: &ScenarioCacheKeyInput<'_>) -> String {
    let mut obj = Map::new();
    obj.insert(
        "scenario_text".to_string(),
        Value::String(input.scenario_text.trim().to_lowercase()),
    );
    obj.insert(
        "portfolio_key".to_string(),
        Value::String(input.portfolio_key.to_string()),
    );
    obj.insert(
        "portfolio_holdings".to_string(),
        sorted_pairs_json(input.portfolio_holdings),
    );
    obj.insert(
        "market_date".to_string(),
        Value::String(input.market_date.format("%Y-%m-%d").to_string()),
    );
    obj.insert(
        "model_id".to_string(),
        Value::String(input.model_id.to_string()),
    );
    obj.insert(
        "prompt_version".to_string(),
        Value::String(input.prompt_version.to_string()),
    );
    obj.insert(
        "factor_universe_version".to_string(),
        Value::String(input.factor_universe_version.to_string()),
    );
    obj.insert(
        "events_version".to_string(),
        Value::String(input.events_version.to_string()),
    );
    obj.insert(
        "regression_spec".to_string(),
        Value::String(input.regression_spec.to_string()),
    );

    if let Some(qtys) = input.position_quantities {
        if !qtys.is_empty() {
            obj.insert("position_quantities".to_string(), sorted_pairs_json(qtys));
        }
    }
    if let Some(pinned) = input.pinned_event_ids {
        if !pinned.is_empty() {
            let mut sorted: Vec<String> = pinned.to_vec();
            sorted.sort();
            obj.insert(
                "pinned_event_ids".to_string(),
                Value::Array(sorted.into_iter().map(Value::String).collect()),
            );
        }
    }
    if let Some(stl) = input.structured_thinking_level {
        if !stl.is_empty() {
            obj.insert(
                "structured_thinking_level".to_string(),
                Value::String(stl.to_string()),
            );
        }
    }
    if let Some(sel) = input.selection_thinking_level {
        if !sel.is_empty() {
            obj.insert(
                "selection_thinking_level".to_string(),
                Value::String(sel.to_string()),
            );
        }
    }
    if !input.language.is_empty() && input.language != "en" {
        obj.insert(
            "language".to_string(),
            Value::String(input.language.to_string()),
        );
    }

    let payload = python_canonical_json(&Value::Object(obj));
    hex::encode(Sha256::digest(payload.as_bytes()))
}

/// SHA-256 hex digest matching Python `app.llm.decomposition.decomposition_cache_key`.
pub fn decomposition_cache_key(
    scenario_text: &str,
    portfolio_key: &str,
    market_date: NaiveDate,
    model_id: &str,
    prompt_version: &str,
    language: &str,
) -> String {
    let mut obj = Map::new();
    obj.insert(
        "scenario_text".to_string(),
        Value::String(scenario_text.trim().to_lowercase()),
    );
    obj.insert(
        "portfolio_key".to_string(),
        Value::String(portfolio_key.to_string()),
    );
    obj.insert(
        "market_date".to_string(),
        Value::String(market_date.format("%Y-%m-%d").to_string()),
    );
    obj.insert("model_id".to_string(), Value::String(model_id.to_string()));
    obj.insert(
        "prompt_version".to_string(),
        Value::String(prompt_version.to_string()),
    );
    if !language.is_empty() && language != "en" {
        obj.insert("language".to_string(), Value::String(language.to_string()));
    }
    let payload = python_canonical_json(&Value::Object(obj));
    hex::encode(Sha256::digest(payload.as_bytes()))
}

/// Cache key matching Python `app.data.market_cache.market_cache_key`.
pub fn market_cache_key(
    tickers: &[String],
    interval: &str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    auto_adjust: bool,
) -> String {
    let mut sorted = tickers.to_vec();
    sorted.sort();
    let start_s = start
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "open".to_string());
    let end_s = end
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "open".to_string());
    let mut parts = vec![
        MARKET_CACHE_VERSION.to_string(),
        interval.to_string(),
        start_s,
        end_s,
        sorted.join(","),
    ];
    if !auto_adjust {
        parts.push("raw".to_string());
    }
    let payload = parts.join("|");
    let digest = &hex::encode(Sha256::digest(payload.as_bytes()))[..32];
    format!("{interval}_{digest}")
}

/// Cache key matching Python `app.factors.warm_cache.event_matrix_cache_key`.
pub fn event_matrix_cache_key(events_ver: &str, factor_universe_ver: &str) -> String {
    let payload = format!(
        "{EVENT_MATRIX_CACHE_VERSION}|{events_ver}|{factor_universe_ver}|{MARKET_CACHE_VERSION}"
    );
    let digest = &hex::encode(Sha256::digest(payload.as_bytes()))[..32];
    format!("full_{digest}")
}

#[derive(Debug, Clone)]
pub struct HorizonCacheKeyInput<'a> {
    pub scenario_text: &'a str,
    pub portfolio_key: &'a str,
    pub portfolio_holdings: &'a BTreeMap<String, f64>,
    pub horizons: &'a [(String, f64)],
    pub weight_mode: &'a str,
    pub market_date: NaiveDate,
    pub model_id: &'a str,
    pub horizon_prompt_version: &'a str,
    pub factor_universe_version: &'a str,
    pub regression_spec: &'a str,
    pub benchmark_ticker: Option<&'a str>,
    pub structured_thinking_level: Option<&'a str>,
    pub language: &'a str,
}

/// Deterministic SHA-256 cache key for multi-horizon LLM macro scenarios, namespaced cleanly
/// away from single-episode `scenario_cache_key` entries.
pub fn horizon_scenario_cache_key(input: &HorizonCacheKeyInput<'_>) -> String {
    let mut obj = Map::new();
    obj.insert(
        "kind".to_string(),
        Value::String("horizon_path".to_string()),
    );
    obj.insert(
        "scenario_text".to_string(),
        Value::String(input.scenario_text.trim().to_lowercase()),
    );
    obj.insert(
        "portfolio_key".to_string(),
        Value::String(input.portfolio_key.to_string()),
    );
    obj.insert(
        "portfolio_holdings".to_string(),
        sorted_pairs_json(input.portfolio_holdings),
    );
    obj.insert(
        "horizons".to_string(),
        Value::Array(
            input
                .horizons
                .iter()
                .map(|(lbl, w)| {
                    Value::Array(vec![
                        Value::String(lbl.clone()),
                        serde_json::Number::from_f64(round_6(*w))
                            .map(Value::Number)
                            .unwrap_or(Value::Null),
                    ])
                })
                .collect(),
        ),
    );
    obj.insert(
        "weight_mode".to_string(),
        Value::String(input.weight_mode.to_string()),
    );
    obj.insert(
        "market_date".to_string(),
        Value::String(input.market_date.format("%Y-%m-%d").to_string()),
    );
    obj.insert(
        "model_id".to_string(),
        Value::String(input.model_id.to_string()),
    );
    obj.insert(
        "horizon_prompt_version".to_string(),
        Value::String(input.horizon_prompt_version.to_string()),
    );
    obj.insert(
        "factor_universe_version".to_string(),
        Value::String(input.factor_universe_version.to_string()),
    );
    obj.insert(
        "regression_spec".to_string(),
        Value::String(input.regression_spec.to_string()),
    );
    if let Some(bench) = input.benchmark_ticker.filter(|b| !b.is_empty()) {
        obj.insert(
            "benchmark_ticker".to_string(),
            Value::String(bench.to_ascii_uppercase()),
        );
    }
    if let Some(tl) = input.structured_thinking_level.filter(|s| !s.is_empty()) {
        obj.insert(
            "structured_thinking_level".to_string(),
            Value::String(tl.to_string()),
        );
    }
    if !input.language.is_empty() && input.language != "en" {
        obj.insert(
            "language".to_string(),
            Value::String(input.language.to_string()),
        );
    }
    let payload = python_canonical_json(&Value::Object(obj));
    format!("hp_{}", hex::encode(Sha256::digest(payload.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_canonical_hash_contracts() {
        let rspec = default_regression_spec(156, 0.1);
        assert_eq!(
            rspec,
            "ridge-rel-v4|lookback=156|alpha=0.1|min_obs=40|weeks=complete"
        );

        let mck1 = market_cache_key(
            &["SPY".to_string(), "AAPL".to_string()],
            "1wk",
            NaiveDate::from_ymd_opt(2023, 1, 1),
            NaiveDate::from_ymd_opt(2026, 1, 1),
            true,
        );
        assert_eq!(mck1, "1wk_b0ce0f29854a0f68c69759da373a1299");

        let mck2 = market_cache_key(
            &["SPY".to_string(), "AAPL".to_string()],
            "1d",
            NaiveDate::from_ymd_opt(2026, 1, 1),
            None,
            false,
        );
        assert_eq!(mck2, "1d_19068a229c4f70c3772362516af07c78");

        // Changing EVENT_MATRIX_CACHE_VERSION invalidates old v1 event-matrix keys.
        let emck = event_matrix_cache_key("b5690fd2e9ab", "3d07434f1346");
        assert!(emck.starts_with("full_"));
        assert_ne!(emck, "full_8d299e00f0970202be9391e5770df10e");

        // Historical golden scenario-key parity test (explicitly pinning v13 inputs verifies
        // canonical JSON formatting stays byte-identical across versions).
        let mut h1 = BTreeMap::new();
        h1.insert("SPY".to_string(), 0.6);
        h1.insert("AAPL".to_string(), 0.4);
        let sck1 = scenario_cache_key(&ScenarioCacheKeyInput {
            scenario_text: "  Oil Shock  ",
            portfolio_key: "msci_world",
            portfolio_holdings: &h1,
            market_date: NaiveDate::from_ymd_opt(2026, 5, 30).unwrap(),
            model_id: "gemini-4-hydrogen",
            prompt_version: "v13",
            factor_universe_version: "3d07434f1346",
            events_version: "b5690fd2e9ab",
            regression_spec: "ridge-std-v2|lookback=156|alpha=0.1|min_obs=40",
            position_quantities: None,
            pinned_event_ids: None,
            structured_thinking_level: None,
            selection_thinking_level: None,
            language: "en",
        });
        assert_eq!(
            sck1,
            "691d535258585253e39c12a9d6f26777534fb6a77ff1d377771bae908da56737"
        );

        let sck_v14 = scenario_cache_key(&ScenarioCacheKeyInput {
            scenario_text: "  Oil Shock  ",
            portfolio_key: "msci_world",
            portfolio_holdings: &h1,
            market_date: NaiveDate::from_ymd_opt(2026, 5, 30).unwrap(),
            model_id: &crate::config::Config::default().vertex_model_id,
            prompt_version: crate::PROMPT_VERSION,
            factor_universe_version: crate::universe::factor_universe_version(),
            events_version: "b5690fd2e9ab",
            regression_spec: &rspec,
            position_quantities: None,
            pinned_event_ids: None,
            structured_thinking_level: None,
            selection_thinking_level: None,
            language: "en",
        });
        assert_ne!(sck_v14, sck1);

        let mut h2 = BTreeMap::new();
        h2.insert("AAPL".to_string(), 0.5);
        h2.insert("CASH".to_string(), 0.5);
        let mut q2 = BTreeMap::new();
        q2.insert("AAPL".to_string(), 10.0);
        q2.insert("CASH".to_string(), 1000.0);
        let pinned = vec![
            "svb-banking-2023".to_string(),
            "covid-crash-2020".to_string(),
        ];
        let sck2 = scenario_cache_key(&ScenarioCacheKeyInput {
            scenario_text: "Oil Shock",
            portfolio_key: "custom",
            portfolio_holdings: &h2,
            market_date: NaiveDate::from_ymd_opt(2026, 5, 30).unwrap(),
            model_id: "gemini-4-hydrogen",
            prompt_version: "v13",
            factor_universe_version: "3d07434f1346",
            events_version: "b5690fd2e9ab",
            regression_spec: "ridge-std-v2|lookback=156|alpha=0.1|min_obs=40",
            position_quantities: Some(&q2),
            pinned_event_ids: Some(&pinned),
            structured_thinking_level: Some("LOW"),
            selection_thinking_level: Some("HIGH"),
            language: "ja",
        });
        assert_eq!(
            sck2,
            "25806dad0ff47d1f272588314e2fd891f964db7603e99e4e34c1da9cdd854ae8"
        );

        // Horizon cache key must vary with benchmark_ticker and structured_thinking_level.
        let slots = vec![("1M".to_string(), 4.0), ("1Y".to_string(), 52.0)];
        let hk_spy = horizon_scenario_cache_key(&HorizonCacheKeyInput {
            scenario_text: "BoJ hike",
            portfolio_key: "japan_equity",
            portfolio_holdings: &h1,
            horizons: &slots,
            weight_mode: "buy_and_hold",
            market_date: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            model_id: &crate::config::Config::default().vertex_model_id,
            horizon_prompt_version: crate::HORIZON_PROMPT_VERSION,
            factor_universe_version: crate::universe::factor_universe_version(),
            regression_spec: &rspec,
            benchmark_ticker: Some("SPY"),
            structured_thinking_level: None,
            language: "en",
        });
        let hk_ewj = horizon_scenario_cache_key(&HorizonCacheKeyInput {
            scenario_text: "BoJ hike",
            portfolio_key: "japan_equity",
            portfolio_holdings: &h1,
            horizons: &slots,
            weight_mode: "buy_and_hold",
            market_date: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            model_id: &crate::config::Config::default().vertex_model_id,
            horizon_prompt_version: crate::HORIZON_PROMPT_VERSION,
            factor_universe_version: crate::universe::factor_universe_version(),
            regression_spec: &rspec,
            benchmark_ticker: Some("EWJ"),
            structured_thinking_level: None,
            language: "en",
        });
        assert_ne!(hk_spy, hk_ewj);
    }
}
