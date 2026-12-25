//! Pure, deterministic interactive portfolio analysis domain crate (`nami-analysis`).
//!
//! Houses bilingual EN/JA natural-language action parsing (`nl`), permutation-invariant
//! multi-case comparison matrices and threshold evaluation (`matrix`), feasible discrete
//! position sizing with multi-account step-grid DP (`sizing`), comparison attribution and
//! explanation (`compare`), versioned `nami-chart-v1` chart specification builders (`charts`),
//! and currency/provenance formatting (`format`) with zero HTTP, Axum, or database dependencies.

pub mod charts;
pub mod compare;
pub mod format;
pub mod matrix;
pub mod nl;
pub mod nl_shocks;
pub mod sizing;
