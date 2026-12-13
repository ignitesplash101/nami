use thiserror::Error;

pub type Result<T> = std::result::Result<T, NamiError>;

/// Canonical typed error ladder mirroring nami's HTTP status & `X-Error-Code` / SSE `code` contract.
#[derive(Debug, Error)]
pub enum NamiError {
    #[error("{0}")]
    Config(String),

    #[error("{0}")]
    Validation(String),

    #[error("validation errors")]
    ValidationList(Vec<String>),

    #[error("{0}")]
    Unauthorized(String),

    #[error("{0}")]
    Forbidden(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Conflict(String),

    #[error("{0}")]
    Expired(String),

    #[error("{0}")]
    TooLarge(String),

    #[error("{0}")]
    RateLimited(String),

    #[error("{0}")]
    RunCapExceeded(String),

    #[error("{0}")]
    BudgetExceeded(String),

    #[error("{0}")]
    InsufficientHistory(String),

    #[error("{0}")]
    RerunRequired(String),

    #[error("{0}")]
    MarkingUnavailable(String),

    #[error("{0}")]
    ScenarioCacheUnavailable(String),

    #[error("{0}")]
    GeminiTransient(String),

    #[error("{0}")]
    StoreUnavailable(String),

    #[error("{0}")]
    Unavailable(String),

    #[error("{0}")]
    Internal(String),
}

impl NamiError {
    /// Machine-readable SSE `code` for run / decompose / profile / events-replay / stress-pack streams.
    pub fn sse_error_code(&self) -> Option<&'static str> {
        match self {
            NamiError::RunCapExceeded(_) => Some("run_cap"),
            NamiError::BudgetExceeded(_) => Some("budget_exhausted"),
            NamiError::MarkingUnavailable(_) => Some("marking_unavailable"),
            NamiError::ScenarioCacheUnavailable(_)
            | NamiError::GeminiTransient(_)
            | NamiError::StoreUnavailable(_)
            | NamiError::Unavailable(_) => Some("unavailable"),
            NamiError::InsufficientHistory(_)
            | NamiError::Validation(_)
            | NamiError::ValidationList(_) => Some("validation"),
            NamiError::RateLimited(_) => Some("rate_limited"),
            NamiError::Conflict(_) => Some("conflict"),
            NamiError::Expired(_) => Some("expired"),
            NamiError::TooLarge(_) => Some("too_large"),
            NamiError::Forbidden(_) => Some("forbidden"),
            NamiError::Unauthorized(_) => Some("auth"),
            NamiError::RerunRequired(_) => Some("rerun_required"),
            NamiError::Config(_) | NamiError::NotFound(_) | NamiError::Internal(_) => None,
        }
    }

    /// Machine-readable SSE `code` specifically for `/api/scenarios/adjust-shocks-stream`.
    pub fn adjust_sse_error_code(&self) -> Option<&'static str> {
        match self {
            NamiError::RunCapExceeded(_) => Some("run_cap"),
            NamiError::BudgetExceeded(_) => Some("budget_exhausted"),
            NamiError::Conflict(_) => Some("conflict"),
            NamiError::Expired(_) => Some("expired"),
            NamiError::ScenarioCacheUnavailable(_) | NamiError::GeminiTransient(_) => {
                Some("unavailable")
            }
            NamiError::MarkingUnavailable(_) => Some("marking_unavailable"),
            NamiError::InsufficientHistory(_)
            | NamiError::Validation(_)
            | NamiError::ValidationList(_) => Some("validation"),
            NamiError::RerunRequired(_) => Some("rerun_required"),
            NamiError::Unavailable(_) => Some("rerun_required"),
            _ => None,
        }
    }
}
