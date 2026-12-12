use std::env;
use std::fmt;

use crate::errors::{NamiError, Result};

#[derive(Clone)]
pub struct Config {
    pub google_cloud_project: String,
    pub vertex_ai_location: String,
    pub gcs_bucket: String,
    pub google_application_credentials: Option<String>,
    pub vertex_model_id: String,
    pub structured_thinking_level: Option<String>,
    pub selection_thinking_level: Option<String>,
    pub market_data_cache_ttl_hours: u64,
    pub llm_cache_ttl_days: u64,
    pub beta_lookback_weeks: usize,
    pub ridge_alpha: f64,
    pub narrative_shapley_max_workers: usize,
    pub log_level: String,
    pub environment: String,
    pub sentry_dsn: Option<String>,
    pub cors_allow_origins: Vec<String>,
    pub rate_limit_default: String,
    pub rate_limit_llm: String,
    pub rate_limit_unlock: String,
    pub unlock_max_failures: u32,
    pub unlock_window_seconds: u64,
    pub daily_llm_run_cap: u64,
    pub daily_llm_cost_cap_usd: f64,
    pub price_input_per_mtok: f64,
    pub price_output_per_mtok: f64,
    /// Optional static Bearer key for headless MCP clients (in addition to OAuth 2.1 tokens).
    pub mcp_api_key: Option<String>,
    /// Optional canonical public base URL (e.g. `https://nami.example.com`) used for OAuth 2.1
    /// issuer / resource metadata when behind proxies; auto-derived from headers when unset.
    pub public_base_url: Option<String>,
    /// Optional comma-separated host allowlist for OAuth 2.1 Dynamic Client Registration redirects.
    /// When empty, any valid `https://` redirect URI plus loopback (`localhost`/`127.0.0.1`) is accepted.
    pub mcp_allowed_redirect_hosts: Vec<String>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("google_cloud_project", &self.google_cloud_project)
            .field("vertex_ai_location", &self.vertex_ai_location)
            .field("gcs_bucket", &self.gcs_bucket)
            .field(
                "google_application_credentials",
                &self
                    .google_application_credentials
                    .as_ref()
                    .map(|_| "[REDACTED]"),
            )
            .field("vertex_model_id", &self.vertex_model_id)
            .field("structured_thinking_level", &self.structured_thinking_level)
            .field("selection_thinking_level", &self.selection_thinking_level)
            .field(
                "market_data_cache_ttl_hours",
                &self.market_data_cache_ttl_hours,
            )
            .field("llm_cache_ttl_days", &self.llm_cache_ttl_days)
            .field("beta_lookback_weeks", &self.beta_lookback_weeks)
            .field("ridge_alpha", &self.ridge_alpha)
            .field(
                "narrative_shapley_max_workers",
                &self.narrative_shapley_max_workers,
            )
            .field("log_level", &self.log_level)
            .field("environment", &self.environment)
            .field(
                "sentry_dsn",
                &self.sentry_dsn.as_ref().map(|_| "[REDACTED]"),
            )
            .field("cors_allow_origins", &self.cors_allow_origins)
            .field("rate_limit_default", &self.rate_limit_default)
            .field("rate_limit_llm", &self.rate_limit_llm)
            .field("rate_limit_unlock", &self.rate_limit_unlock)
            .field("unlock_max_failures", &self.unlock_max_failures)
            .field("unlock_window_seconds", &self.unlock_window_seconds)
            .field("daily_llm_run_cap", &self.daily_llm_run_cap)
            .field("daily_llm_cost_cap_usd", &self.daily_llm_cost_cap_usd)
            .field("price_input_per_mtok", &self.price_input_per_mtok)
            .field("price_output_per_mtok", &self.price_output_per_mtok)
            .field(
                "mcp_api_key",
                &self.mcp_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("public_base_url", &self.public_base_url)
            .field(
                "mcp_allowed_redirect_hosts",
                &self.mcp_allowed_redirect_hosts,
            )
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            google_cloud_project: "test-project".to_string(),
            vertex_ai_location: "global".to_string(),
            gcs_bucket: "test-bucket".to_string(),
            google_application_credentials: None,
            vertex_model_id: "gemini-4-hydrogen".to_string(),
            structured_thinking_level: None,
            selection_thinking_level: None,
            market_data_cache_ttl_hours: 24,
            llm_cache_ttl_days: 7,
            beta_lookback_weeks: 156,
            ridge_alpha: 0.1,
            narrative_shapley_max_workers: 4,
            log_level: "INFO".to_string(),
            environment: "dev".to_string(),
            sentry_dsn: None,
            cors_allow_origins: Vec::new(),
            rate_limit_default: "120/minute".to_string(),
            rate_limit_llm: "10/minute".to_string(),
            rate_limit_unlock: "5/minute".to_string(),
            unlock_max_failures: 10,
            unlock_window_seconds: 900,
            daily_llm_run_cap: 500,
            daily_llm_cost_cap_usd: 25.0,
            price_input_per_mtok: 1.50,
            price_output_per_mtok: 7.50,
            mcp_api_key: None,
            public_base_url: None,
            mcp_allowed_redirect_hosts: Vec::new(),
        }
    }
}

fn split_origins(raw: Option<String>) -> Vec<String> {
    match raw {
        None => Vec::new(),
        Some(s) => s
            .split(',')
            .map(|o| o.trim().to_string())
            .filter(|o| !o.is_empty())
            .collect(),
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn validate_thinking_level(
    env_name: &str,
    model_id: &str,
    value: Option<String>,
) -> Result<Option<String>> {
    if model_id == "gemini-4-hydrogen" {
        if let Some(ref v) = value {
            if !matches!(v.as_str(), "LOW" | "MEDIUM" | "HIGH" | "XHIGH") {
                return Err(NamiError::Validation(format!(
                    "{env_name} for gemini-4-hydrogen must be one of LOW, MEDIUM, HIGH, XHIGH"
                )));
            }
        }
    } else if model_id == "gemini-3.8-flash" {
        if let Some(ref v) = value {
            if !matches!(v.as_str(), "LOW" | "MEDIUM" | "HIGH") {
                return Err(NamiError::Validation(format!(
                    "{env_name} for gemini-3.8-flash must be one of LOW, MEDIUM, HIGH"
                )));
            }
        }
    }
    Ok(value)
}

pub fn load_config() -> Result<Config> {
    let _ = dotenvy::dotenv();

    let required = ["GOOGLE_CLOUD_PROJECT", "VERTEX_AI_LOCATION", "GCS_BUCKET"];
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|v| non_empty_env(v).is_none())
        .collect();
    if !missing.is_empty() {
        return Err(NamiError::Config(format!(
            "Missing required environment variables: {}. Copy .env.example to .env and populate the required values.",
            missing.join(", ")
        )));
    }

    let vertex_model_id =
        non_empty_env("VERTEX_MODEL_ID").unwrap_or_else(|| "gemini-4-hydrogen".to_string());
    let structured_thinking_level = validate_thinking_level(
        "STRUCTURED_THINKING_LEVEL",
        &vertex_model_id,
        non_empty_env("STRUCTURED_THINKING_LEVEL"),
    )?;
    let selection_thinking_level = validate_thinking_level(
        "SELECTION_THINKING_LEVEL",
        &vertex_model_id,
        non_empty_env("SELECTION_THINKING_LEVEL"),
    )?;

    let parse_u64 = |name: &str, default: u64| -> Result<u64> {
        match non_empty_env(name) {
            None => Ok(default),
            Some(v) => v
                .parse::<u64>()
                .map_err(|e| NamiError::Config(format!("Invalid {name}='{v}': {e}"))),
        }
    };
    let parse_usize = |name: &str, default: usize| -> Result<usize> {
        match non_empty_env(name) {
            None => Ok(default),
            Some(v) => v
                .parse::<usize>()
                .map_err(|e| NamiError::Config(format!("Invalid {name}='{v}': {e}"))),
        }
    };
    let parse_u32 = |name: &str, default: u32| -> Result<u32> {
        match non_empty_env(name) {
            None => Ok(default),
            Some(v) => v
                .parse::<u32>()
                .map_err(|e| NamiError::Config(format!("Invalid {name}='{v}': {e}"))),
        }
    };
    let parse_f64 = |name: &str, default: f64| -> Result<f64> {
        match non_empty_env(name) {
            None => Ok(default),
            Some(v) => v
                .parse::<f64>()
                .map_err(|e| NamiError::Config(format!("Invalid {name}='{v}': {e}"))),
        }
    };

    Ok(Config {
        google_cloud_project: non_empty_env("GOOGLE_CLOUD_PROJECT").unwrap(),
        vertex_ai_location: non_empty_env("VERTEX_AI_LOCATION").unwrap(),
        gcs_bucket: non_empty_env("GCS_BUCKET").unwrap(),
        google_application_credentials: non_empty_env("GOOGLE_APPLICATION_CREDENTIALS"),
        vertex_model_id,
        structured_thinking_level,
        selection_thinking_level,
        market_data_cache_ttl_hours: parse_u64("MARKET_DATA_CACHE_TTL_HOURS", 24)?,
        llm_cache_ttl_days: parse_u64("LLM_CACHE_TTL_DAYS", 7)?,
        beta_lookback_weeks: parse_usize("BETA_LOOKBACK_WEEKS", 156)?,
        ridge_alpha: parse_f64("RIDGE_ALPHA", 0.1)?,
        narrative_shapley_max_workers: parse_usize("NARRATIVE_SHAPLEY_MAX_WORKERS", 4)?,
        log_level: non_empty_env("LOG_LEVEL").unwrap_or_else(|| "INFO".to_string()),
        environment: non_empty_env("ENVIRONMENT").unwrap_or_else(|| "dev".to_string()),
        sentry_dsn: non_empty_env("SENTRY_DSN"),
        cors_allow_origins: split_origins(non_empty_env("CORS_ALLOW_ORIGINS")),
        rate_limit_default: non_empty_env("RATE_LIMIT_DEFAULT")
            .unwrap_or_else(|| "120/minute".to_string()),
        rate_limit_llm: non_empty_env("RATE_LIMIT_LLM").unwrap_or_else(|| "10/minute".to_string()),
        rate_limit_unlock: non_empty_env("RATE_LIMIT_UNLOCK")
            .unwrap_or_else(|| "5/minute".to_string()),
        unlock_max_failures: parse_u32("UNLOCK_MAX_FAILURES", 10)?,
        unlock_window_seconds: parse_u64("UNLOCK_WINDOW_SECONDS", 900)?,
        daily_llm_run_cap: parse_u64("DAILY_LLM_RUN_CAP", 500)?,
        daily_llm_cost_cap_usd: parse_f64("DAILY_LLM_COST_CAP_USD", 25.0)?,
        price_input_per_mtok: parse_f64("PRICE_INPUT_PER_MTOK", 1.50)?,
        price_output_per_mtok: parse_f64("PRICE_OUTPUT_PER_MTOK", 7.50)?,
        mcp_api_key: non_empty_env("MCP_API_KEY"),
        public_base_url: non_empty_env("PUBLIC_BASE_URL")
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty()),
        mcp_allowed_redirect_hosts: split_origins(non_empty_env("MCP_ALLOWED_REDIRECT_HOSTS")),
    })
}
