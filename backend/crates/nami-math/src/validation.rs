use std::collections::HashSet;

use indexmap::IndexMap;

use nami_core::matrix::FactorEnvelope;
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{ScenarioResult, ShockProposalOutput};
use nami_core::universe::FACTORS;

/// Minimum analog-event count required to enforce the `[p10, p90]` envelope band check.
pub const MIN_ENVELOPE_COUNT_FOR_BAND_CHECK: usize = 3;

/// Hard bound on single-episode idiosyncratic periphery shocks (`|shock| <= 0.75`).
pub const MAX_ABS_PERIPHERY_SHOCK: f64 = 0.75;

fn format_py_str_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("'{s}'")).collect();
    format!("[{}]", quoted.join(", "))
}

fn is_close(a: f64, b: f64, rel_tol: f64, abs_tol: f64) -> bool {
    if !a.is_finite() || !b.is_finite() {
        return false;
    }
    (a - b).abs() <= (rel_tol * a.abs().max(b.abs())).max(abs_tol)
}

/// Validate a `ShockProposalOutput` against the factor universe, empirical envelope,
/// and portfolio holdings. Every returned string is blocking.
pub fn validate_shock_proposal(
    output: &ShockProposalOutput,
    envelope: &FactorEnvelope,
    portfolio: &Portfolio,
) -> Vec<String> {
    let mut errors = Vec::new();

    // --- Factor shocks: known factors, no duplicates, finite ---
    let mut valid_factors_sorted: Vec<String> =
        FACTORS.iter().map(|f| f.name.to_string()).collect();
    valid_factors_sorted.sort();
    let valid_factors: HashSet<&str> = FACTORS.iter().map(|f| f.name).collect();
    let mut seen_factors: HashSet<&str> = HashSet::new();

    for fs in &output.factor_shocks {
        if !valid_factors.contains(fs.factor.as_str()) {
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
        if !fs.shock.is_finite() {
            errors.push(format!(
                "Factor '{}' shock is not finite: {}.",
                fs.factor, fs.shock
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

    // --- Envelope band check (count >= 3) ---
    for fs in &output.factor_shocks {
        if !fs.shock.is_finite() {
            continue;
        }
        let Some(row) = envelope.get(&fs.factor) else {
            continue;
        };
        let (Some(p10), Some(p90)) = (row.p10, row.p90) else {
            continue;
        };
        if !p10.is_finite() || !p90.is_finite() {
            continue;
        }
        if row.count < MIN_ENVELOPE_COUNT_FOR_BAND_CHECK {
            continue;
        }
        if !(p10 <= fs.shock && fs.shock <= p90) {
            errors.push(format!(
                "Factor '{}' shock {:.4} is outside the empirical envelope [p10={:.4}, p90={:.4}] (n={}). Move the shock inside the band.",
                fs.factor, fs.shock, p10, p90, row.count
            ));
        }
    }

    errors
}

/// Validate iterative shock-adjustment overrides against the cached canonical scenario.
///
/// Enforces:
/// 1. Exact factor-key equality with `canonical.factor_shocks`.
/// 2. Zero-removal carve-out: `0.0` is always accepted.
/// 3. For `count >= 3` with finite `p10`/`p90`, override must lie in `[p10, p90]`.
/// 4. For low-evidence factors (`count < 3` or missing bounds), keep-or-remove only
///    (`0.0` or `is_close(value, canonical_shock, 1e-9, 1e-12)`).
/// 5. Rejects NaN / Inf.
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
        let Some(&canon_shock) = canonical_shocks.get(factor.as_str()) else {
            continue;
        };
        if !value.is_finite() {
            errors.push(format!("Override for '{factor}' is not finite: {value}."));
            continue;
        }
        if value == 0.0 {
            continue;
        }

        let env = canonical.factor_envelope.get(factor);
        let count = env.and_then(|e| e.get("count").copied());
        let p10 = env.and_then(|e| e.get("p10").copied());
        let p90 = env.and_then(|e| e.get("p90").copied());

        let band_reliable = matches!(
            (count, p10, p90),
            (Some(c), Some(lo), Some(hi))
                if c.is_finite()
                    && c >= MIN_ENVELOPE_COUNT_FOR_BAND_CHECK as f64
                    && lo.is_finite()
                    && hi.is_finite()
        );

        if band_reliable {
            let lo = p10.unwrap();
            let hi = p90.unwrap();
            if !(lo <= value && value <= hi) {
                errors.push(format!(
                    "Factor '{factor}' override {value:.4} is outside the envelope [p10={lo:.4}, p90={hi:.4}]. Move inside the band or set to 0.0 to remove."
                ));
            }
            continue;
        }

        if !is_close(value, canon_shock, 1e-9, 1e-12) {
            let n = count
                .filter(|c| c.is_finite())
                .map(|c| c as i64)
                .unwrap_or(0);
            errors.push(format!(
                "Factor '{factor}' has only n={n} analog observation(s) — no reliable envelope. Keep the proposed shock, set 0.0 to remove, or re-run the scenario."
            ));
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
                count: 3,
            },
        );
        env.insert(
            "VIX".to_string(),
            EnvelopeRow {
                mean: Some(0.20),
                p10: Some(0.05),
                p90: Some(0.40),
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
                    shock: -0.50,
                    reasoning: "out of band".into(),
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
        assert!(errs
            .iter()
            .any(|e| e.contains("outside the empirical envelope") && e.contains("n=3")));
    }

    #[test]
    fn shock_proposal_skips_band_check_when_count_below_3() {
        let mut env = FactorEnvelope::new();
        env.insert(
            "MTUM".to_string(),
            EnvelopeRow {
                mean: Some(-0.34),
                p10: Some(-0.34),
                p90: Some(-0.30),
                count: 2,
            },
        );
        let out = ShockProposalOutput {
            factor_shocks: vec![FactorShock {
                factor: "MTUM".into(),
                shock: -0.50,
                reasoning: "x".into(),
            }],
            periphery_shocks: vec![],
            narrative: "ok".into(),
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
        assert!(
            !errs
                .iter()
                .any(|e| e.contains("outside the empirical envelope")),
            "non-finite shocks must not emit duplicate band errors: {errs:?}"
        );
    }

    #[test]
    fn factor_overrides_enforces_zero_removal_and_keep_or_remove_carveout() {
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
        };

        // Zero removal on SPY (even though 0.0 is outside [-0.10, -0.02]) + keep canonical on XLC
        let mut ok_overrides = IndexMap::new();
        ok_overrides.insert("SPY".into(), 0.0);
        ok_overrides.insert("XLC".into(), -0.12 + 1e-13);
        assert!(validate_factor_overrides(&canonical, &ok_overrides).is_empty());

        // Retuning low-evidence XLC fails; out-of-band SPY fails
        let mut bad_overrides = IndexMap::new();
        bad_overrides.insert("SPY".into(), -0.15);
        bad_overrides.insert("XLC".into(), -0.08);
        let errs = validate_factor_overrides(&canonical, &bad_overrides);
        assert_eq!(errs.len(), 2);
        assert!(errs[0].contains("outside the envelope"));
        assert!(errs[1].contains("n=2 analog observation(s)"));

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
