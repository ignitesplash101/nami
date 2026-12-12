use std::collections::HashSet;

use indexmap::IndexMap;

use nami_core::matrix::FactorEnvelope;
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{ScenarioResult, ShockProposalOutput};
use nami_core::universe::{factor_unit_for_column, FactorReturnUnit, FACTORS};

/// Minimum analog-event count required to mark a factor as analog-banded in diagnostics/UI.
pub const MIN_ENVELOPE_COUNT_FOR_BAND_CHECK: usize = 3;

/// Hard bound on single-episode idiosyncratic periphery shocks (`|shock| <= 0.75`).
pub const MAX_ABS_PERIPHERY_SHOCK: f64 = 0.75;

/// Physical sanity bounds for factor shocks (advisory analog ranges are surfaced as diagnostics
/// rather than hard rejections so novel regimes are never mechanically clamped).
pub const SIMPLE_RETURN_FLOOR: f64 = -0.95;
pub const SIMPLE_RETURN_CAP: f64 = 5.0;
pub const YIELD_CHANGE_ABS_CAP: f64 = 0.25; // +/- 2,500 bps
pub const LOG_RETURN_ABS_CAP: f64 = 3.5;

fn validate_physical_shock_bounds(factor: &str, value: f64) -> Option<String> {
    if !value.is_finite() {
        return Some(format!("Factor '{factor}' shock is not finite: {value}."));
    }
    match factor_unit_for_column(factor) {
        FactorReturnUnit::SimpleReturn => {
            if value <= SIMPLE_RETURN_FLOOR || value > SIMPLE_RETURN_CAP {
                return Some(format!(
                    "Factor '{factor}' simple-return shock {value:.4} is outside physical bounds ({SIMPLE_RETURN_FLOOR:.2}, +{SIMPLE_RETURN_CAP:.1}]."
                ));
            }
        }
        FactorReturnUnit::YieldChange => {
            if value.abs() > YIELD_CHANGE_ABS_CAP {
                return Some(format!(
                    "Factor '{factor}' yield-change shock {:+.0} bps exceeds +/-{:.0} bps physical bound.",
                    value * 10_000.0,
                    YIELD_CHANGE_ABS_CAP * 10_000.0
                ));
            }
        }
        FactorReturnUnit::LogReturn => {
            if value.abs() > LOG_RETURN_ABS_CAP {
                return Some(format!(
                    "Factor '{factor}' log-return shock {value:.4} exceeds +/-{LOG_RETURN_ABS_CAP:.1} physical bound."
                ));
            }
        }
    }
    None
}

fn format_py_str_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("'{s}'")).collect();
    format!("[{}]", quoted.join(", "))
}

/// Validate a `ShockProposalOutput` against the factor universe, physical unit sanity bounds,
/// optional LLM horizon/severity scales, and portfolio holdings.
/// Historical analog envelopes are advisory (surfaced via `OutsideAnalogRange` diagnostics)
/// rather than hard clamps.
pub fn validate_shock_proposal(
    output: &ShockProposalOutput,
    _envelope: &FactorEnvelope,
    portfolio: &Portfolio,
) -> Vec<String> {
    let mut errors = Vec::new();

    // --- Factor shocks: known factors, no duplicates, finite, physical sanity bounds ---
    let mut valid_factors_sorted: Vec<String> =
        FACTORS.iter().map(|f| f.name.to_string()).collect();
    valid_factors_sorted.sort();
    let valid_factors: HashSet<&str> = FACTORS.iter().map(|f| f.name).collect();
    let mut seen_factors: HashSet<&str> = HashSet::new();

    for fs in &output.factor_shocks {
        let known = valid_factors.contains(fs.factor.as_str());
        if !known {
            errors.push(format!(
                "Unknown factor '{}' in factor_shocks. Valid factors: {}",
                fs.factor,
                format_py_str_list(&valid_factors_sorted)
            ));
        }
        if !seen_factors.insert(fs.factor.as_str()) {
            errors.push(format!(
                "Duplicate factor '{}' in factor_shocks.",
                fs.factor
            ));
        }
        if let Some(err) = validate_physical_shock_bounds(&fs.factor, fs.shock) {
            errors.push(err);
        }
    }

    // --- Optional LLM horizon & coherent severity scales ---
    if let Some(h) = output.horizon_weeks {
        if !h.is_finite() || !(0.25..=156.0).contains(&h) {
            errors.push(format!(
                "horizon_weeks ({h}) must be finite and within [0.25, 156.0]."
            ));
        }
    }
    if let Some(m) = output.mild_scale {
        if !m.is_finite() || !(0.10..=0.95).contains(&m) {
            errors.push(format!(
                "mild_scale ({m}) must be finite and within [0.10, 0.95]."
            ));
        }
    }
    if let Some(s) = output.severe_scale {
        if !s.is_finite() || !(1.05..=3.0).contains(&s) {
            errors.push(format!(
                "severe_scale ({s}) must be finite and within [1.05, 3.0]."
            ));
        }
    }

    // --- Periphery shocks: known portfolio tickers, no duplicates, finite, |shock| <= 0.75 ---
    let mut valid_tickers_sorted: Vec<String> = portfolio.holdings.keys().cloned().collect();
    valid_tickers_sorted.sort();
    let valid_tickers: HashSet<&str> = portfolio.holdings.keys().map(String::as_str).collect();
    let mut seen_tickers: HashSet<&str> = HashSet::new();

    for ps in &output.periphery_shocks {
        if !valid_tickers.contains(ps.ticker.as_str()) {
            errors.push(format!(
                "Periphery shock for '{}' but that ticker is NOT in the portfolio holdings. Valid tickers: {}",
                ps.ticker,
                format_py_str_list(&valid_tickers_sorted)
            ));
        }
        if !seen_tickers.insert(ps.ticker.as_str()) {
            errors.push(format!(
                "Duplicate ticker '{}' in periphery_shocks.",
                ps.ticker
            ));
        }
        if !ps.shock.is_finite() {
            errors.push(format!(
                "Periphery shock for '{}' is not finite: {}.",
                ps.ticker, ps.shock
            ));
        } else if ps.shock.abs() > MAX_ABS_PERIPHERY_SHOCK {
            errors.push(format!(
                "Periphery shock for '{}' is {:.4}; |shock| must be <= {MAX_ABS_PERIPHERY_SHOCK}. Reduce the magnitude or move the effect into factor shocks.",
                ps.ticker, ps.shock
            ));
        }
    }

    errors
}

/// Validate iterative shock-adjustment overrides against the cached canonical scenario.
///
/// Enforces:
/// 1. Exact factor-key equality with `canonical.factor_shocks`.
/// 2. Finite values within physical unit sanity bounds (`0.0` is an explicit pinned zero).
///
/// Analog envelopes are advisory rather than locking `count < 3` factors or blocking tuning.
pub fn validate_factor_overrides(
    canonical: &ScenarioResult,
    overrides: &IndexMap<String, f64>,
) -> Vec<String> {
    let mut errors = Vec::new();

    let mut canonical_shocks: IndexMap<&str, f64> =
        IndexMap::with_capacity(canonical.factor_shocks.len());
    for fs in &canonical.factor_shocks {
        canonical_shocks.insert(fs.factor.as_str(), fs.shock);
    }

    let mut missing: Vec<String> = canonical_shocks
        .keys()
        .filter(|&&f| !overrides.contains_key(f))
        .map(|&f| f.to_string())
        .collect();
    if !missing.is_empty() {
        missing.sort();
        errors.push(format!(
            "Override is missing factors that exist in the canonical scenario: {}. Provide every factor (use 0.0 to remove).",
            format_py_str_list(&missing)
        ));
    }

    let mut extra: Vec<String> = overrides
        .keys()
        .filter(|f| !canonical_shocks.contains_key(f.as_str()))
        .cloned()
        .collect();
    if !extra.is_empty() {
        extra.sort();
        errors.push(format!(
            "Override includes factors not in the canonical scenario: {}. Adding new factors requires a full rerun.",
            format_py_str_list(&extra)
        ));
    }

    for (factor, &value) in overrides {
        if !canonical_shocks.contains_key(factor.as_str()) {
            continue;
        }
        if !value.is_finite() {
            errors.push(format!("Override for '{factor}' is not finite: {value}."));
            continue;
        }
        if value == 0.0 {
            continue;
        }
        if let Some(err) = validate_physical_shock_bounds(factor, value) {
            errors.push(err);
        }
    }

    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use nami_core::matrix::EnvelopeRow;
    use nami_core::schemas::{
        FactorShock, NarrativeMode, PeripheryShock, PortfolioPnL, SupportedLanguage,
    };

    fn test_portfolio() -> Portfolio {
        let mut h = IndexMap::new();
        h.insert("AAPL".to_string(), 0.5);
        h.insert("MSFT".to_string(), 0.5);
        Portfolio::new("test", "test", h, None).unwrap()
    }

    fn test_envelope() -> FactorEnvelope {
        let mut env = FactorEnvelope::new();
        env.insert(
            "SPY".to_string(),
            EnvelopeRow {
                mean: Some(-0.05),
                p10: Some(-0.10),
                p90: Some(0.0),
                min: Some(-0.12),
                max: Some(0.01),
                count: 3,
            },
        );
        env.insert(
            "VIX".to_string(),
            EnvelopeRow {
                mean: Some(0.20),
                p10: Some(0.05),
                p90: Some(0.40),
                min: Some(0.02),
                max: Some(0.50),
                count: 3,
            },
        );
        env
    }

    #[test]
    fn shock_proposal_validates_clean_and_catches_all_error_classes() {
        let clean = ShockProposalOutput {
            factor_shocks: vec![
                FactorShock {
                    factor: "SPY".into(),
                    shock: -0.05,
                    reasoning: "selloff".into(),
                },
                FactorShock {
                    factor: "VIX".into(),
                    shock: 0.25,
                    reasoning: "vol".into(),
                },
            ],
            periphery_shocks: vec![PeripheryShock {
                ticker: "AAPL".into(),
                shock: -0.75,
                reasoning: "bound".into(),
            }],
            narrative: "ok".into(),
            horizon_weeks: Some(4.0),
            mild_scale: Some(0.55),
            severe_scale: Some(1.5),
        };
        assert!(validate_shock_proposal(&clean, &test_envelope(), &test_portfolio()).is_empty());

        let bad = ShockProposalOutput {
            factor_shocks: vec![
                FactorShock {
                    factor: "UNKNOWN_F".into(),
                    shock: -0.05,
                    reasoning: "x".into(),
                },
                FactorShock {
                    factor: "SPY".into(),
                    shock: -0.99,
                    reasoning: "below physical floor".into(),
                },
                FactorShock {
                    factor: "SPY".into(),
                    shock: -0.05,
                    reasoning: "dup".into(),
                },
            ],
            periphery_shocks: vec![
                PeripheryShock {
                    ticker: "GHOST".into(),
                    shock: -0.10,
                    reasoning: "x".into(),
                },
                PeripheryShock {
                    ticker: "AAPL".into(),
                    shock: -0.80,
                    reasoning: "too big".into(),
                },
                PeripheryShock {
                    ticker: "AAPL".into(),
                    shock: f64::NAN,
                    reasoning: "nan".into(),
                },
            ],
            narrative: "bad".into(),
            horizon_weeks: None,
            mild_scale: None,
            severe_scale: None,
        };
        let errs = validate_shock_proposal(&bad, &test_envelope(), &test_portfolio());
        assert!(errs
            .iter()
            .any(|e| e.contains("Unknown factor 'UNKNOWN_F'")));
        assert!(errs.iter().any(|e| e.contains("Duplicate factor 'SPY'")));
        assert!(errs
            .iter()
            .any(|e| e.contains("NOT in the portfolio holdings")));
        assert!(errs.iter().any(|e| e.contains("Duplicate ticker 'AAPL'")));
        assert!(errs.iter().any(|e| e.contains("|shock| must be <= 0.75")));
        assert!(errs.iter().any(|e| e.contains("not finite")));
        assert!(errs.iter().any(|e| e.contains("outside physical bounds")));
    }

    #[test]
    fn shock_proposal_allows_advisory_analog_range_exceedance_within_physical_bounds() {
        let mut env = FactorEnvelope::new();
        env.insert(
            "SPY".to_string(),
            EnvelopeRow {
                mean: Some(-0.10),
                p10: Some(-0.15),
                p90: Some(-0.05),
                min: Some(-0.18),
                max: Some(-0.02),
                count: 4,
            },
        );
        let out = ShockProposalOutput {
            factor_shocks: vec![FactorShock {
                factor: "SPY".into(),
                shock: -0.35,
                reasoning: "novel regime beyond analog min".into(),
            }],
            periphery_shocks: vec![],
            narrative: "ok".into(),
            horizon_weeks: Some(8.0),
            mild_scale: Some(0.5),
            severe_scale: Some(1.4),
        };
        assert!(validate_shock_proposal(&out, &env, &test_portfolio()).is_empty());
    }

    #[test]
    fn shock_proposal_blocks_non_finite_factor_shocks_without_duplicate_band_errors() {
        let out = ShockProposalOutput {
            factor_shocks: vec![
                FactorShock {
                    factor: "SPY".into(),
                    shock: f64::NAN,
                    reasoning: "nan".into(),
                },
                FactorShock {
                    factor: "VIX".into(),
                    shock: f64::INFINITY,
                    reasoning: "pos inf".into(),
                },
                FactorShock {
                    factor: "XLK".into(),
                    shock: f64::NEG_INFINITY,
                    reasoning: "neg inf".into(),
                },
            ],
            periphery_shocks: vec![],
            narrative: "bad".into(),
            horizon_weeks: None,
            mild_scale: None,
            severe_scale: None,
        };
        let errs = validate_shock_proposal(&out, &test_envelope(), &test_portfolio());
        assert_eq!(
            errs.len(),
            3,
            "expected exactly 3 finiteness errors, got: {errs:?}"
        );
        assert!(errs
            .iter()
            .any(|e| e == "Factor 'SPY' shock is not finite: NaN."));
        assert!(errs
            .iter()
            .any(|e| e == "Factor 'VIX' shock is not finite: inf."));
        assert!(errs
            .iter()
            .any(|e| e == "Factor 'XLK' shock is not finite: -inf."));
    }

    #[test]
    fn factor_overrides_allows_free_tuning_within_physical_bounds_and_enforces_exact_keys() {
        let mut factor_envelope = IndexMap::new();
        let mut spy_row = IndexMap::new();
        spy_row.insert("mean".into(), -0.05);
        spy_row.insert("p10".into(), -0.10);
        spy_row.insert("p90".into(), -0.02);
        spy_row.insert("count".into(), 4.0);
        factor_envelope.insert("SPY".to_string(), spy_row);

        let mut xlc_row = IndexMap::new();
        xlc_row.insert("mean".into(), -0.08);
        xlc_row.insert("p10".into(), -0.10);
        xlc_row.insert("p90".into(), -0.06);
        xlc_row.insert("count".into(), 2.0);
        factor_envelope.insert("XLC".to_string(), xlc_row);

        let canonical = ScenarioResult {
            scenario_text: "test".into(),
            market_date: NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
            portfolio_key: "custom".into(),
            portfolio_name: "test".into(),
            portfolio_holdings: IndexMap::new(),
            analogs_selected: vec![],
            factor_shocks: vec![
                FactorShock {
                    factor: "SPY".into(),
                    shock: -0.06,
                    reasoning: "x".into(),
                },
                FactorShock {
                    factor: "XLC".into(),
                    shock: -0.12,
                    reasoning: "x".into(),
                },
            ],
            periphery_shocks: vec![],
            narrative: "ok".into(),
            citations: vec![],
            factor_envelope,
            portfolio_pnl: PortfolioPnL {
                total_pnl: -0.06,
                by_factor_naive: IndexMap::new(),
                by_factor_conditional_shapley: None,
                by_factor_conditional_shapley_explicit: None,
                by_factor_conditional_shapley_grouped: None,
                by_ticker_factor: IndexMap::new(),
                by_ticker_periphery: IndexMap::new(),
                by_ticker_total: IndexMap::new(),
            },
            narrative_shapley: None,
            adjustment_history: vec![],
            risk_diagnostics: vec![],
            regression_quality: None,
            analog_event_returns: None,
            analog_replay: None,
            pnl_uncertainty: None,
            severity_ladder: None,
            requested_as_of_date: None,
            narrative_mode: NarrativeMode::Grounded,
            selected_event_ids: vec![],
            portfolio_nav: None,
            reporting_currency: None,
            position_quantities: None,
            position_values: None,
            mark_prices: None,
            price_date_by_ticker: None,
            fx_rates: None,
            fx_date_by_currency: None,
            benchmark_ticker: None,
            benchmark_pnl: None,
            active_return: None,
            language: SupportedLanguage::En,
            shock_completion: None,
        };

        // Zero removal on SPY + freely tuning low-evidence XLC both pass in LLM-first mode
        let mut ok_overrides = IndexMap::new();
        ok_overrides.insert("SPY".into(), 0.0);
        ok_overrides.insert("XLC".into(), -0.08);
        assert!(validate_factor_overrides(&canonical, &ok_overrides).is_empty());

        // Physical floor breach fails
        let mut bad_overrides = IndexMap::new();
        bad_overrides.insert("SPY".into(), -0.99);
        bad_overrides.insert("XLC".into(), f64::NAN);
        let errs = validate_factor_overrides(&canonical, &bad_overrides);
        assert_eq!(errs.len(), 2);
        assert!(errs[0].contains("outside physical bounds"));
        assert!(errs[1].contains("not finite"));

        // Missing/extra keys rejected
        let mut mismatch = IndexMap::new();
        mismatch.insert("SPY".into(), -0.05);
        mismatch.insert("VIX".into(), 0.1);
        let errs2 = validate_factor_overrides(&canonical, &mismatch);
        assert!(errs2
            .iter()
            .any(|e| e.contains("missing factors") && e.contains("XLC")));
        assert!(errs2
            .iter()
            .any(|e| e.contains("not in the canonical") && e.contains("VIX")));
    }
}
