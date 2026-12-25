use std::env;
use std::fmt;

use crate::errors::{NamiError, Result};

/// Default Vertex AI Gemini model ID used across all AI workflows when `VERTEX_MODEL_ID` is unset.
pub const DEFAULT_VERTEX_MODEL_ID: &str = "gemini-helium";

/// Controls how `/mcp` advertises tools in `tools/list`.
/// - `Compact`: Token-efficient Search + Execute architecture advertising only `nami_search`
///   and `nami_execute` (>95% schema token savings; direct `tools/call` remains supported for
///   MCP Apps widgets and backward compatibility).
/// - `Full`: Advertises every enabled individual tool alongside `nami_search`, `nami_execute`,
///   and `run_monte_carlo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpToolMode {
    /// 2-tool Search + Execute gateway (`nami_search`, `nami_execute`). Default in `load_config()` and prod.
    Compact,
    /// Full flat tool catalog. Default in `Config::default()` for unit/integration test harnesses.
    #[default]
    Full,
}

impl McpToolMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Full => "full",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" | "search_execute" | "gateway" => Ok(Self::Compact),
            "full" | "legacy" | "expanded" => Ok(Self::Full),
            other => Err(NamiError::Config(format!(
                "Invalid MCP_TOOL_MODE='{other}': expected 'compact' or 'full'."
            ))),
        }
    }
}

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
    /// Optional Base32 RFC 6238 TOTP secret enforcing 6-digit MFA on admin unlock & OAuth consent.
    pub admin_totp_secret: Option<String>,
    /// Optional previous admin passcode accepted during zero-downtime secret rotation (`PASSCODE_PREVIOUS`).
    pub passcode_previous: Option<String>,
    /// Optional 32-byte (base64 or hex) AES-256-GCM key encrypting sensitive portfolio fields at rest.
    pub portfolio_encryption_key: Option<String>,
    /// Optional comma-separated previous 32-byte encryption keys for zero-downtime key rotation.
    pub portfolio_encryption_key_previous: Option<String>,
    /// Configurable audit log retention policy in days (metadata/pruning guidance; default 365).
    pub audit_retention_days: u64,
    /// Configurable snapshot retention policy in days (default 1825 = 5 years).
    pub snapshot_retention_days: u64,
    /// Default privacy mode minimizing financial details sent to external LLM prompts.
    pub default_privacy_mode: bool,
    /// Feature flag for experimental admin-only Predictive Stress Testing (disabled by default).
    pub predictive_stress_enabled: bool,
    /// Max paid Gemini attempts (including retries) per scenario-set refresh (default 3).
    pub predictive_stress_max_attempts: u32,
    /// Max estimated/reserved USD per scenario-set refresh (default $0.20).
    pub predictive_stress_max_refresh_usd: f64,
    /// Dedicated monthly spend cap USD for Predictive Stress Testing (default $5.00).
    pub predictive_stress_monthly_cap_usd: f64,
    /// Max input token budget enforced before dispatch (default 12,000).
    pub predictive_stress_max_input_tokens: u64,
    /// Max output token ceiling passed to `maxOutputTokens` (default 6,000).
    pub predictive_stress_max_output_tokens: u64,
    /// Optional thinking level for Predictive Stress refresh (default `Some("LOW")`).
    pub predictive_stress_thinking_level: Option<String>,
    /// Whether paid Google Search grounding is allowed for Predictive Stress (default `false`).
    pub predictive_stress_allow_search: bool,
    /// Bounded simulation path batch size to keep memory flat under 512 MiB (default 2,500).
    pub predictive_stress_batch_size: usize,
    /// Staleness threshold in calendar days for market snapshots & scenario sets (default 3).
    pub predictive_stress_stale_days: i64,
    /// Feature flag for admin-only Nami Wealth personal financial planning (disabled by default).
    pub personal_wealth_enabled: bool,
    /// Optional local JSON file path for disposable dev/verification restart persistence (unset in prod).
    pub personal_wealth_local_store_path: Option<String>,
    /// Feature flag for Phase 73 interactive analysis runs, Ask Nami, Gemini review, and MCP Apps UI (enabled by default).
    pub interactive_analysis_enabled: bool,
    /// MCP `tools/list` discovery mode (`compact` Search+Execute vs `full` flat catalog).
    pub mcp_tool_mode: McpToolMode,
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
            .field(
                "admin_totp_secret",
                &self.admin_totp_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "passcode_previous",
                &self.passcode_previous.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "portfolio_encryption_key",
                &self.portfolio_encryption_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "portfolio_encryption_key_previous",
                &self
                    .portfolio_encryption_key_previous
                    .as_ref()
                    .map(|_| "[REDACTED]"),
            )
            .field("audit_retention_days", &self.audit_retention_days)
            .field("snapshot_retention_days", &self.snapshot_retention_days)
            .field("default_privacy_mode", &self.default_privacy_mode)
            .field("predictive_stress_enabled", &self.predictive_stress_enabled)
            .field(
                "predictive_stress_max_attempts",
                &self.predictive_stress_max_attempts,
            )
            .field(
                "predictive_stress_max_refresh_usd",
                &self.predictive_stress_max_refresh_usd,
            )
            .field(
                "predictive_stress_monthly_cap_usd",
                &self.predictive_stress_monthly_cap_usd,
            )
            .field(
                "predictive_stress_max_input_tokens",
                &self.predictive_stress_max_input_tokens,
            )
            .field(
                "predictive_stress_max_output_tokens",
                &self.predictive_stress_max_output_tokens,
            )
            .field(
                "predictive_stress_thinking_level",
                &self.predictive_stress_thinking_level,
            )
            .field(
                "predictive_stress_allow_search",
                &self.predictive_stress_allow_search,
            )
            .field(
                "predictive_stress_batch_size",
                &self.predictive_stress_batch_size,
            )
            .field(
                "predictive_stress_stale_days",
                &self.predictive_stress_stale_days,
            )
            .field("personal_wealth_enabled", &self.personal_wealth_enabled)
            .field(
                "personal_wealth_local_store_path",
                &self
                    .personal_wealth_local_store_path
                    .as_ref()
                    .map(|_| "[REDACTED]"),
            )
            .field(
                "interactive_analysis_enabled",
                &self.interactive_analysis_enabled,
            )
            .field("mcp_tool_mode", &self.mcp_tool_mode)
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
            vertex_model_id: DEFAULT_VERTEX_MODEL_ID.to_string(),
            structured_thinking_level: None,
            selection_thinking_level: None,
            market_data_cache_ttl_hours: 24,
            llm_cache_ttl_days: 7,
            beta_lookback_weeks: 156,
            ridge_alpha: crate::DEFAULT_RIDGE_ALPHA,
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
            admin_totp_secret: None,
            passcode_previous: None,
            portfolio_encryption_key: None,
            portfolio_encryption_key_previous: None,
            audit_retention_days: 365,
            snapshot_retention_days: 1825,
            default_privacy_mode: false,
            predictive_stress_enabled: false,
            predictive_stress_max_attempts: 3,
            predictive_stress_max_refresh_usd: 0.20,
            predictive_stress_monthly_cap_usd: 5.00,
            predictive_stress_max_input_tokens: 12_000,
            predictive_stress_max_output_tokens: 6_000,
            predictive_stress_thinking_level: Some("LOW".to_string()),
            predictive_stress_allow_search: false,
            predictive_stress_batch_size: 2_500,
            predictive_stress_stale_days: 3,
            personal_wealth_enabled: false,
            personal_wealth_local_store_path: None,
            interactive_analysis_enabled: false,
            mcp_tool_mode: McpToolMode::Full,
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
    let normalized = value
        .map(|v| v.trim().to_ascii_uppercase())
        .filter(|v| !v.is_empty());
    if model_id == "gemini-helium" {
        if let Some(ref v) = normalized {
            if !matches!(v.as_str(), "MINIMAL" | "LOW" | "MEDIUM" | "HIGH" | "XHIGH") {
                return Err(NamiError::Validation(format!(
                    "{env_name} for gemini-helium must be one of MINIMAL, LOW, MEDIUM, HIGH, XHIGH"
                )));
            }
        }
    } else if model_id == "gemini-4-hydrogen" {
        if let Some(ref v) = normalized {
            if !matches!(v.as_str(), "LOW" | "MEDIUM" | "HIGH" | "XHIGH") {
                return Err(NamiError::Validation(format!(
                    "{env_name} for gemini-4-hydrogen must be one of LOW, MEDIUM, HIGH, XHIGH"
                )));
            }
        }
    } else if model_id == "gemini-3.8-flash" {
        if let Some(ref v) = normalized {
            if !matches!(v.as_str(), "LOW" | "MEDIUM" | "HIGH") {
                return Err(NamiError::Validation(format!(
                    "{env_name} for gemini-3.8-flash must be one of LOW, MEDIUM, HIGH"
                )));
            }
        }
    }
    Ok(normalized)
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
        non_empty_env("VERTEX_MODEL_ID").unwrap_or_else(|| DEFAULT_VERTEX_MODEL_ID.to_string());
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
    let predictive_stress_thinking_level = validate_thinking_level(
        "PREDICTIVE_STRESS_THINKING_LEVEL",
        &vertex_model_id,
        Some(
            non_empty_env("PREDICTIVE_STRESS_THINKING_LEVEL").unwrap_or_else(|| "LOW".to_string()),
        ),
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
    let parse_i64 = |name: &str, default: i64| -> Result<i64> {
        match non_empty_env(name) {
            None => Ok(default),
            Some(v) => v
                .parse::<i64>()
                .map_err(|e| NamiError::Config(format!("Invalid {name}='{v}': {e}"))),
        }
    };
    let parse_bool = |name: &str, default: bool| -> bool {
        non_empty_env(name).map_or(default, |v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
        })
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
        ridge_alpha: parse_f64("RIDGE_ALPHA", crate::DEFAULT_RIDGE_ALPHA)?,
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
        admin_totp_secret: non_empty_env("ADMIN_TOTP_SECRET"),
        passcode_previous: non_empty_env("PASSCODE_PREVIOUS"),
        portfolio_encryption_key: non_empty_env("PORTFOLIO_ENCRYPTION_KEY"),
        portfolio_encryption_key_previous: non_empty_env("PORTFOLIO_ENCRYPTION_KEY_PREVIOUS"),
        audit_retention_days: parse_u64("AUDIT_RETENTION_DAYS", 365)?,
        snapshot_retention_days: parse_u64("SNAPSHOT_RETENTION_DAYS", 1825)?,
        default_privacy_mode: parse_bool("DEFAULT_PRIVACY_MODE", false),
        predictive_stress_enabled: parse_bool("PREDICTIVE_STRESS_ENABLED", false),
        predictive_stress_max_attempts: parse_u32("PREDICTIVE_STRESS_MAX_ATTEMPTS", 3)?.clamp(1, 5),
        predictive_stress_max_refresh_usd: parse_f64("PREDICTIVE_STRESS_MAX_REFRESH_USD", 0.20)?
            .max(0.0),
        predictive_stress_monthly_cap_usd: parse_f64("PREDICTIVE_STRESS_MONTHLY_CAP_USD", 5.00)?
            .max(0.0),
        predictive_stress_max_input_tokens: parse_u64(
            "PREDICTIVE_STRESS_MAX_INPUT_TOKENS",
            12_000,
        )?
        .clamp(1_000, 64_000),
        predictive_stress_max_output_tokens: parse_u64(
            "PREDICTIVE_STRESS_MAX_OUTPUT_TOKENS",
            6_000,
        )?
        .clamp(512, 16_384),
        predictive_stress_thinking_level,
        predictive_stress_allow_search: parse_bool("PREDICTIVE_STRESS_ALLOW_SEARCH", false),
        predictive_stress_batch_size: parse_usize("PREDICTIVE_STRESS_BATCH_SIZE", 2_500)?
            .clamp(250, 10_000),
        predictive_stress_stale_days: parse_i64("PREDICTIVE_STRESS_STALE_DAYS", 3)?.clamp(1, 30),
        personal_wealth_enabled: parse_bool("PERSONAL_WEALTH_ENABLED", false),
        personal_wealth_local_store_path: non_empty_env("PERSONAL_WEALTH_LOCAL_STORE_PATH"),
        interactive_analysis_enabled: parse_bool("INTERACTIVE_ANALYSIS_ENABLED", true),
        mcp_tool_mode: match non_empty_env("MCP_TOOL_MODE") {
            Some(raw) => McpToolMode::parse(&raw)?,
            None => McpToolMode::Compact,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_model_is_gemini_helium_with_five_thinking_levels() {
        let cfg = Config::default();
        assert_eq!(cfg.vertex_model_id, "gemini-helium");
        assert_eq!(cfg.vertex_ai_location, "global");
        assert!((cfg.price_input_per_mtok - 1.50).abs() < 1e-9);
        assert!((cfg.price_output_per_mtok - 7.50).abs() < 1e-9);

        for level in ["minimal", "LOW", "Medium", "high", "XHIGH"] {
            let out = validate_thinking_level(
                "STRUCTURED_THINKING_LEVEL",
                "gemini-helium",
                Some(level.to_string()),
            )
            .expect("valid helium thinking level");
            assert_eq!(out.as_deref(), Some(level.to_ascii_uppercase().as_str()));
        }

        assert!(validate_thinking_level(
            "STRUCTURED_THINKING_LEVEL",
            "gemini-helium",
            Some("TURBO".to_string()),
        )
        .is_err());

        // Legacy models keep their historical restrictions.
        assert!(validate_thinking_level(
            "STRUCTURED_THINKING_LEVEL",
            "gemini-4-hydrogen",
            Some("MINIMAL".to_string()),
        )
        .is_err());

        assert_eq!(McpToolMode::parse("compact").unwrap(), McpToolMode::Compact);
        assert_eq!(McpToolMode::parse("FULL").unwrap(), McpToolMode::Full);
        assert!(McpToolMode::parse("unknown").is_err());
    }
}
