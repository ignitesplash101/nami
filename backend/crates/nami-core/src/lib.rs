pub mod calendar;
pub mod config;
pub mod disclaimers;
pub mod errors;
pub mod events;
pub mod hashing;
pub mod matrix;
pub mod portfolio;
pub mod samples;
pub mod schemas;
pub mod traits;
pub mod universe;

pub const NAMI_ENGINE_VERSION: &str = "0.2.0";
pub const PROMPT_VERSION: &str = "v13";
pub const REGRESSION_ESTIMATOR_ID: &str = "ridge-std-v2";
pub const MIN_REGRESSION_WEEKS: usize = 40;
pub const MARKET_CACHE_VERSION: &str = "v1";
pub const EVENT_MATRIX_CACHE_VERSION: &str = "v1";
