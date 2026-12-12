use std::collections::HashMap;

use chrono::{Duration, NaiveDate};
use indexmap::IndexMap;

use nami_core::matrix::{BetaMatrix, EnvelopeRow, FactorEnvelope, TimeSeriesMatrix};
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{
    AnalogReplay, AnalogReplayEntry, EvidenceValue, FactorShock, PeripheryShock, PlausibilityBand,
    PortfolioPnL, RegressionQuality, RiskDiagnosticKind, RiskDiagnosticSeverity,
    TickerRegressionQuality,
};
use nami_core::universe::FACTORS;
use nami_math::{
    apply_shocks, build_market_regime_context, classify_plausibility,
    classify_plausibility_student_t, complete_shocks, conditional_shapley_attribution,
    conditional_shock_tensions, demean_factor_history, empirical_portfolio_idio_vol_weekly,
    estimate_betas_and_stats, estimate_betas_stats_and_residuals, factor_horizon_variance_scale,
    fit_equity_relative_basis, fit_relative_basis, generate_risk_diagnostics,
    grouped_attribution_from_full, mahalanobis_distance, portfolio_pnl, portfolio_pnl_completed,
    shrunk_covariance, DEFAULT_STUDENT_T_NU,
};

fn deterministic_sin_cos_frames() -> (TimeSeriesMatrix, TimeSeriesMatrix) {
    let n = 60usize;
    let start = NaiveDate::from_ymd_opt(2023, 1, 2).unwrap();
    let dates: Vec<NaiveDate> = (0..n).map(|i| start + Duration::weeks(i as i64)).collect();

    let mut f_rows = Vec::with_capacity(n);
    let mut t_rows = Vec::with_capacity(n);
    for i in 0..n {
        let idx = i as f64;
        let x0 = 0.02 * (0.31 * idx + 0.1).sin();
        let x1 = 0.015 * (0.31 * idx + 0.1).sin() + 0.01 * (0.73 * idx + 0.4).cos();
        let x2 = 0.025 * (0.53 * idx - 0.2).cos();
        f_rows.push(vec![x0, x1, x2]);

        let y0 = 1.2 * x0 + 0.5 * x1 - 0.3 * x2 + 0.004 * (1.13 * idx).sin();
        let y1 = 0.4 * x0 - 0.2 * x1 + 0.8 * x2 + 0.007 * (1.37 * idx).cos();
        t_rows.push(vec![y0, y1]);
    }

    let factors = TimeSeriesMatrix {
        dates: dates.clone(),
        columns: vec!["F0".into(), "F1".into(), "F2".into()],
        rows: f_rows,
    };
    let tickers = TimeSeriesMatrix {
        dates,
        columns: vec!["T0".into(), "T1".into()],
        rows: t_rows,
    };
    (tickers, factors)
}

#[test]
fn golden_python_parity_regression_completion_and_shapley() {
    let (tickers, factors) = deterministic_sin_cos_frames();

    // 1. Standardized ridge regression parity against Python reference values.
    let (betas, stats) = estimate_betas_and_stats(&tickers, &factors, 0.1, 40).unwrap();
    let expected_t0 = [1.1768062032334392, 0.5261474844826335, -0.2920642961163562];
    let expected_t1 = [0.3868986832990683, -0.18284432534541686, 0.8015416060454709];
    for f in 0..3 {
        assert!((betas.rows[0][f] - expected_t0[f]).abs() < 1e-12);
        assert!((betas.rows[1][f] - expected_t1[f]).abs() < 1e-12);
    }

    let s0 = &stats["T0"];
    assert!((s0.r2 - 0.9857625641805745).abs() < 1e-12);
    assert!((s0.r2_adj.unwrap() - 0.9850032643182288).abs() < 1e-12);
    // Phase 58: idio_vol_weekly uses resid_dof = n_obs - p_eff - 1 = 56.01277 instead of n_obs - 1 = 59.
    let expected_idio0 =
        0.0028244988079227525 * (59.0_f64 / (60.0 - s0.p_eff.unwrap() - 1.0)).sqrt();
    assert!((s0.idio_vol_weekly - expected_idio0).abs() < 1e-12);
    assert!((s0.p_eff.unwrap() - 2.9872295430829903).abs() < 1e-12);
    let se0 = s0.beta_se.as_ref().unwrap();
    let expected_se0 = [
        0.04730489945807567,
        0.05259560798609833,
        0.02104526060478936,
    ];
    for (col, exp) in ["F0", "F1", "F2"].iter().zip(expected_se0.iter()) {
        assert!((se0[*col] - exp).abs() < 1e-12);
    }

    let s1 = &stats["T1"];
    assert!((s1.r2 - 0.8992656143031453).abs() < 1e-12);
    assert!((s1.r2_adj.unwrap() - 0.8938933263319689).abs() < 1e-12);
    let expected_idio1 =
        0.005004033902814156 * (59.0_f64 / (60.0 - s1.p_eff.unwrap() - 1.0)).sqrt();
    assert!((s1.idio_vol_weekly - expected_idio1).abs() < 1e-12);
    let se1 = s1.beta_se.as_ref().unwrap();
    let expected_se1 = [
        0.08380790248288879,
        0.09318120608275969,
        0.03728491485446053,
    ];
    for (col, exp) in ["F0", "F1", "F2"].iter().zip(expected_se1.iter()) {
        assert!((se1[*col] - exp).abs() < 1e-12);
    }

    // 2. Ledoit-Wolf shrunk covariance + completion + Mahalanobis + chi2 + tensions.
    let (cov, delta) = shrunk_covariance(&factors).unwrap();
    assert!((delta - 0.08962284167488706).abs() < 1e-12);
    let expected_cov = [
        [
            0.00020252376817787355,
            0.00013840436420810975,
            7.154002191419249e-7,
        ],
        [
            0.00013840436420810975,
            0.00016389801090722244,
            -4.3293311548348496e-6,
        ],
        [
            7.154002191419249e-7,
            -4.3293311548348496e-6,
            0.00031571378975171055,
        ],
    ];
    for i in 0..3 {
        for j in 0..3 {
            assert!((cov.data[i][j] - expected_cov[i][j]).abs() < 1e-15);
        }
    }

    let mut anchors = IndexMap::new();
    anchors.insert("F0".into(), -0.10);
    let comp = complete_shocks(&cov, &anchors).unwrap();
    assert!((comp.implied["F1"] - (-0.06833981287892653)).abs() < 1e-12);
    assert!((comp.implied["F2"] - (-0.00035324259743853856)).abs() < 1e-12);
    assert!((comp.conditional_cov.data[0][0] - 6.931272739113226e-5).abs() < 1e-15);
    assert!((comp.conditional_cov.data[0][1] - (-4.8182343259318715e-6)).abs() < 1e-15);
    assert!((comp.conditional_cov.data[1][1] - 0.00031571126265339435).abs() < 1e-15);

    let mut moves = IndexMap::new();
    moves.insert("F0".into(), -0.10);
    moves.insert("F1".into(), 0.04);
    moves.insert("F2".into(), -0.02);
    let d = mahalanobis_distance(&cov, &moves, 4.0).unwrap();
    assert!((d - 7.40242809156866).abs() < 1e-12);
    let (tail_prob, band) = classify_plausibility(d, 3);
    assert!((tail_prob - 7.590073961840044e-12).abs() < 1e-14);
    assert_eq!(band, PlausibilityBand::Tail);

    let tensions = conditional_shock_tensions(&cov, &moves, 4.0).unwrap();
    assert_eq!(tensions[0].factor, "F0");
    assert!((tensions[0].conditional_expected - 0.03351578571521957).abs() < 1e-12);
    assert!((tensions[0].conditional_std - 0.01850265651512697).abs() < 1e-12);
    assert!((tensions[0].conditional_z - (-7.216033308842049)).abs() < 1e-12);
    assert_eq!(tensions[1].factor, "F1");
    assert!((tensions[1].conditional_expected - (-0.06803997346200272)).abs() < 1e-12);
    assert!((tensions[1].conditional_z - 6.491999413901322).abs() < 1e-12);
    assert_eq!(tensions[2].factor, "F2");
    assert!((tensions[2].conditional_z - (-0.3411140337365244)).abs() < 1e-12);

    // 3. Conditional Shapley (with Ledoit-Wolf shrunk covariance + antithetic permutations):
    // exact efficiency to 1e-12 and close agreement with sample-cov reference.
    let bg = demean_factor_history(&factors, 52).unwrap();
    let holdings = IndexMap::from([("T0".into(), 0.6), ("T1".into(), 0.4)]);
    let shocks = IndexMap::from([
        ("F0".into(), -0.10),
        ("F1".into(), 0.0),
        ("F2".into(), 0.04),
    ]);
    let phi = conditional_shapley_attribution(&betas, &shocks, &holdings, &bg, 52).unwrap();

    let py_phi = [
        -0.09590657098556671,
        0.009361197795909926,
        0.0062761762536233225,
    ];
    for (f, &exp) in ["F0", "F1", "F2"].iter().zip(py_phi.iter()) {
        assert!(
            (phi[*f] - exp).abs() < 5e-3,
            "{f}: rust={} vs python={}",
            phi[*f],
            exp
        );
    }
    let rust_sum: f64 = phi.values().sum();
    let py_sum: f64 = py_phi.iter().sum();
    assert!((rust_sum - py_sum).abs() < 1e-12);
}

#[test]
fn relative_basis_round_trip_and_ols_pnl_invariance() {
    let (tickers, factors) = deterministic_sin_cos_frames();
    let basis = fit_relative_basis(&factors, "F0", &["F1".into(), "F2".into()]).unwrap();

    let moves = IndexMap::from([
        ("F0".into(), -0.10),
        ("F1".into(), -0.08),
        ("F2".into(), 0.03),
    ]);
    let rel_moves = basis.to_relative(&moves).unwrap();
    let round_trip = basis.to_absolute(&rel_moves).unwrap();
    for (k, &v) in &moves {
        assert!((round_trip[k] - v).abs() < 1e-12);
    }

    // Missing market move raises validation error
    let only_f1 = IndexMap::from([("F1".into(), -0.05)]);
    assert!(basis.to_relative(&only_f1).is_err());

    // At alpha = 0 (OLS), raw vs relative basis yields identical modeled ticker returns!
    let (betas_raw, _) = estimate_betas_and_stats(&tickers, &factors, 0.0, 40).unwrap();
    let rel_factors = basis.transform_returns(&factors);
    let (betas_rel, _) = estimate_betas_and_stats(&tickers, &rel_factors, 0.0, 40).unwrap();

    let ret_raw = apply_shocks(&betas_raw, &moves).unwrap();
    let ret_rel = apply_shocks(&betas_rel, &rel_moves).unwrap();
    for t in ["T0", "T1"] {
        assert!((ret_raw[t] - ret_rel[t]).abs() < 1e-12);
    }
}

#[test]
fn full_26_factor_portfolio_pnl_with_shapley_and_degradation() {
    let n = 80usize;
    let start = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
    let dates: Vec<NaiveDate> = (0..n).map(|i| start + Duration::weeks(i as i64)).collect();
    let factor_names: Vec<String> = FACTORS.iter().map(|f| f.name.to_string()).collect();

    let mut f_rows = Vec::with_capacity(n);
    for i in 0..n {
        let idx = i as f64;
        let common = 0.02 * (0.29 * idx + 0.3).sin();
        let row: Vec<f64> = (0..factor_names.len())
            .map(|c| {
                let cf = (c + 1) as f64;
                0.5 * common + 0.015 * ((0.37 * cf) * idx + 0.17 * cf).cos()
            })
            .collect();
        f_rows.push(row);
    }
    let raw_factors = TimeSeriesMatrix {
        dates: dates.clone(),
        columns: factor_names.clone(),
        rows: f_rows,
    };
    let history = demean_factor_history(&raw_factors, 52).unwrap();

    let mut beta_rows = vec![vec![0.0; factor_names.len()]; 2];
    beta_rows[0][0] = 1.1; // SPY
    beta_rows[0][3] = 0.6; // XLK
    beta_rows[1][0] = 0.8; // SPY
    beta_rows[1][19] = -0.2; // TNX
    let betas = BetaMatrix {
        tickers: vec!["AAPL".into(), "MSFT".into()],
        factors: factor_names,
        rows: beta_rows,
    };

    let holdings = IndexMap::from([("AAPL".into(), 0.6), ("MSFT".into(), 0.4)]);
    let portfolio = Portfolio::new("Tech", "test", holdings, None).unwrap();
    let shocks = IndexMap::from([("SPY".into(), -0.10), ("XLK".into(), -0.15)]);

    let pnl = portfolio_pnl(&portfolio, &betas, &shocks, None, Some(&history)).unwrap();
    let full = pnl.by_factor_conditional_shapley.as_ref().unwrap();
    let explicit = pnl.by_factor_conditional_shapley_explicit.as_ref().unwrap();
    let grouped = pnl.by_factor_conditional_shapley_grouped.as_ref().unwrap();

    assert!((full.values().sum::<f64>() - pnl.total_pnl).abs() < 1e-10);
    assert!((explicit.values().sum::<f64>() - pnl.total_pnl).abs() < 1e-10);
    assert!((grouped.values().sum::<f64>() - pnl.total_pnl).abs() < 1e-10);
    assert_eq!(explicit["ACWI"], 0.0);
    assert_eq!(grouped["ACWI"], 0.0); // Same group as SPY, unshocked -> 0

    // Degraded (< 52 rows) history yields None for all 3 Shapley maps while keeping naive P&L
    let tiny_hist = TimeSeriesMatrix {
        dates: history.dates[..10].to_vec(),
        columns: history.columns.clone(),
        rows: history.rows[..10].to_vec(),
    };
    let degraded = portfolio_pnl(&portfolio, &betas, &shocks, None, Some(&tiny_hist)).unwrap();
    assert!((degraded.total_pnl - pnl.total_pnl).abs() < 1e-12);
    assert!(degraded.by_factor_conditional_shapley.is_none());
    assert!(degraded.by_factor_conditional_shapley_explicit.is_none());
    assert!(degraded.by_factor_conditional_shapley_grouped.is_none());
}

#[test]
fn grouped_attribution_uniform_split_when_group_unshocked_and_error_checks() {
    let betas = BetaMatrix {
        tickers: vec!["T0".into()],
        factors: vec!["F0".into(), "F1".into(), "F2".into()],
        rows: vec![vec![1.0, 1.0, 0.5]],
    };
    let holdings = IndexMap::from([("T0".into(), 1.0)]);
    let shocks = IndexMap::from([("F0".into(), -0.10)]);
    let full = IndexMap::from([
        ("F0".into(), -0.06),
        ("F1".into(), -0.02),
        ("F2".into(), -0.02),
    ]);
    let gmap = HashMap::from([
        ("F0".into(), "g1".into()),
        ("F1".into(), "g2".into()),
        ("F2".into(), "g2".into()),
    ]);
    let grouped = grouped_attribution_from_full(&full, &betas, &shocks, &holdings, &gmap).unwrap();
    assert!((grouped["F0"] - (-0.06)).abs() < 1e-12);
    // Group g2 has total_naive == 0.0 -> sum(-0.04) split uniformly: -0.02 each
    assert!((grouped["F1"] - (-0.02)).abs() < 1e-12);
    assert!((grouped["F2"] - (-0.02)).abs() < 1e-12);

    // Unmapped factor error
    let incomplete = HashMap::from([("F0".into(), "g1".into())]);
    assert!(grouped_attribution_from_full(&full, &betas, &shocks, &holdings, &incomplete).is_err());
}

#[test]
fn diagnostics_boundary_non_fires_and_rally_index_leak() {
    let pnl = PortfolioPnL {
        total_pnl: -0.304, // within 50bps tolerance of replay [-0.35, -0.30] -> silent
        by_factor_naive: IndexMap::from([("SPY".into(), -0.304)]),
        by_factor_conditional_shapley: None,
        by_factor_conditional_shapley_explicit: None,
        by_factor_conditional_shapley_grouped: None,
        by_ticker_factor: IndexMap::from([("A".into(), -0.50)]),
        by_ticker_periphery: IndexMap::from([("A".into(), 0.0)]),
        by_ticker_total: IndexMap::from([("A".into(), -0.50)]), // -0.50 / 0.50 = -1.00 exactly -> non-fire
    };
    let holdings = IndexMap::from([("A".into(), 0.50)]);
    let periph = vec![PeripheryShock {
        ticker: "A".into(),
        shock: -0.35, // exactly at PeripheryMagnitude threshold -> non-fire (idio vol set high enough that z < 4)
        reasoning: "x".into(),
    }];
    let rq = RegressionQuality {
        estimator: "ridge-rel-v3".into(),
        lookback_weeks: 156,
        alpha: 0.1,
        min_obs: 40,
        by_ticker: IndexMap::from([(
            "A".into(),
            TickerRegressionQuality {
                r2: 0.30, // exactly at threshold -> non-fire
                n_obs: 100,
                idio_vol_weekly: 0.05, // 4w 1-sigma = 10%, so |-35%| / 10% = 3.5 < 4.0 -> non-fire
                r2_adj: Some(0.25),
                p_eff: None, // legacy payload -> low_regression_dof silent
            },
        )]),
    };
    let replay = AnalogReplay {
        per_event: vec![AnalogReplayEntry {
            event_id: "e1".into(),
            replay_pnl: -0.30,
            n_factors_covered: 20,
            n_factors_total: 26,
        }],
        min_pnl: -0.35,
        median_pnl: -0.32,
        max_pnl: -0.30,
    };

    // Rally index leak: SPY +10%, EFA +6%, ACWI +7.5% -> implied EM = (0.075 - 0.064 - 0.015)/0.11 = -3.64% <= -1%
    let shocks = vec![
        FactorShock {
            factor: "SPY".into(),
            shock: 0.10,
            reasoning: "rally".into(),
        },
        FactorShock {
            factor: "EFA".into(),
            shock: 0.06,
            reasoning: "rally".into(),
        },
        FactorShock {
            factor: "ACWI".into(),
            shock: 0.075,
            reasoning: "too mild".into(),
        },
    ];
    let mut env = FactorEnvelope::new();
    for f in ["SPY", "EFA", "ACWI"] {
        env.insert(
            f.into(),
            EnvelopeRow {
                mean: Some(0.05),
                p10: Some(0.01),
                p90: Some(0.15),
                min: Some(0.0),
                max: Some(0.18),
                count: 4,
            },
        );
    }

    let diags = generate_risk_diagnostics(
        &shocks,
        &env,
        None,
        &pnl,
        Some(&holdings),
        Some(&periph),
        Some(&rq),
        Some(&replay),
        None,
    );
    // Only index_consistency should fire!
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].kind, RiskDiagnosticKind::IndexConsistency);
    assert_eq!(diags[0].severity, RiskDiagnosticSeverity::Warning);
    match diags[0].evidence["implied_em"] {
        EvidenceValue::Float(v) => assert!(v < -0.01),
        _ => panic!("expected Float implied_em"),
    }
}

#[test]
fn regime_preserves_tnx_over_fred_and_aligns_vix_term_timestamps() {
    let d1 = NaiveDate::from_ymd_opt(2026, 11, 6).unwrap();
    let d2 = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
    let d3 = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();

    // ^VIX has a value on d3, ^VIX3M is NaN on d3 -> must align on d2 (20 / 25 = 0.80), not mix d3 & d2!
    let rp = TimeSeriesMatrix {
        dates: vec![d1, d2, d3],
        columns: vec!["^VIX".into(), "^VIX3M".into(), "^TNX".into()],
        rows: vec![
            vec![18.0, 22.0, 4.10],
            vec![20.0, 25.0, 4.20],
            vec![30.0, f64::NAN, 4.35],
        ],
    };
    let fred = TimeSeriesMatrix {
        dates: vec![d2, d3],
        columns: vec!["us2y_yield_pct".into(), "us10y_yield_pct".into()],
        rows: vec![vec![4.50, 4.90], vec![4.55, 4.99]],
    };

    let ctx = build_market_regime_context(d3, None, None, None, Some(&rp), Some(&fred)).unwrap();
    // ^TNX (4.35) must be preserved over FRED us10y_yield_pct (4.99), while FRED enriches us2y_yield_pct.
    assert_eq!(ctx["rates"]["us10y_yield_pct"], 4.35);
    assert_eq!(ctx["rates"]["us2y_yield_pct"], 4.55);
    // No credit block -> fred_as_of_date lands inside rates
    assert_eq!(ctx["rates"]["fred_as_of_date"], "2026-11-20");
    // Aligned VIX / VIX3M ratio uses d2 (20.0 / 25.0 = 0.8) instead of d3/d2 (30.0 / 25.0 = 1.2)!
    assert_eq!(ctx["volatility"]["vix_level"], 30.0);
    assert_eq!(ctx["volatility"]["vix3m_level"], 25.0);
    assert_eq!(ctx["volatility"]["vix_term_ratio"], 0.8);
    assert_eq!(ctx["volatility"]["vix_term_structure"], "contango");
}

#[test]
fn phase58_relative_basis_completion_reconciliation_student_t_and_empirical_resid() {
    let n = 100usize;
    let start = NaiveDate::from_ymd_opt(2023, 1, 2).unwrap();
    let dates: Vec<NaiveDate> = (0..n).map(|i| start + Duration::weeks(i as i64)).collect();
    let factor_names: Vec<String> = FACTORS.iter().map(|f| f.name.to_string()).collect();

    let mut f_rows = Vec::with_capacity(n);
    let mut t_rows = Vec::with_capacity(n);
    for i in 0..n {
        let idx = i as f64;
        let spy = 0.02 * (0.29 * idx + 0.3).sin() + 0.008 * (0.71 * idx).cos();
        let row: Vec<f64> = factor_names
            .iter()
            .enumerate()
            .map(|(c, name)| {
                let cf = (c + 1) as f64;
                if name == "SPY" {
                    spy
                } else if name == "TNX" {
                    0.0012 * (0.43 * idx + 0.2).sin()
                } else if name == "VIX" {
                    -3.5 * spy + 0.05 * (0.61 * idx).cos()
                } else {
                    0.85 * spy + 0.012 * ((0.37 * cf) * idx + 0.17 * cf).cos()
                }
            })
            .collect();
        // Correlated idiosyncratic residual shared across T0 & T1 to verify empirical > diagonal.
        let shared_idio = 0.02 * (1.13 * idx).sin();
        let y0 = 1.1 * spy + 0.4 * (row[4] - 0.85 * spy) + shared_idio + 0.003 * (1.7 * idx).cos();
        let y1 = 0.9 * spy - 0.2 * (row[4] - 0.85 * spy) + shared_idio - 0.003 * (1.9 * idx).sin();
        f_rows.push(row);
        t_rows.push(vec![y0, y1]);
    }
    let raw_factors = TimeSeriesMatrix {
        dates: dates.clone(),
        columns: factor_names,
        rows: f_rows,
    };
    let tickers = TimeSeriesMatrix {
        dates,
        columns: vec!["T0".into(), "T1".into()],
        rows: t_rows,
    };

    let basis = fit_equity_relative_basis(&raw_factors).unwrap();
    assert!(basis.loadings.contains_key("XLK"));
    assert!(basis.loadings.contains_key("EWJ"));
    assert!(!basis.loadings.contains_key("SPY"));
    assert!(!basis.loadings.contains_key("TNX"));
    assert!(!basis.loadings.contains_key("USDJPY"));

    let rel_factors = basis.transform_returns(&raw_factors);
    let (betas_rel, stats, residuals) =
        estimate_betas_stats_and_residuals(&tickers, &rel_factors, 0.1, 40).unwrap();
    let (cov_weekly, delta) = shrunk_covariance(&raw_factors).unwrap();

    let holdings = IndexMap::from([("T0".into(), 0.5), ("T1".into(), 0.5)]);
    let portfolio = Portfolio::new("Correlated", "test", holdings.clone(), None).unwrap();

    // Empirical residual vol must exceed diagonal because T0 and T1 share a common residual.
    let emp_vol =
        empirical_portfolio_idio_vol_weekly(&residuals, &holdings, Some(&stats), 40).unwrap();
    let diag_vol = ((0.5 * stats["T0"].idio_vol_weekly).powi(2)
        + (0.5 * stats["T1"].idio_vol_weekly).powi(2))
    .sqrt();
    assert!(emp_vol > diag_vol * 1.25);

    // Partial anchor shocks (only SPY and TNX) completed across all 28 factors.
    let anchors = IndexMap::from([("SPY".into(), -0.10), ("TNX".into(), 0.0075)]);
    let history_abs = demean_factor_history(&raw_factors, 52).unwrap();
    let completed = portfolio_pnl_completed(
        &portfolio,
        &betas_rel,
        &basis,
        &anchors,
        None,
        Some(&history_abs),
        &cov_weekly,
        delta,
        4.0,
    )
    .unwrap();

    // Exact 1e-12 reconciliation across all four attribution surfaces + completion payload.
    let total = completed.pnl.total_pnl;
    let naive_sum: f64 = completed.pnl.by_factor_naive.values().sum();
    let full_sum: f64 = completed
        .pnl
        .by_factor_conditional_shapley
        .as_ref()
        .unwrap()
        .values()
        .sum();
    let explicit_sum: f64 = completed
        .pnl
        .by_factor_conditional_shapley_explicit
        .as_ref()
        .unwrap()
        .values()
        .sum();
    let grouped_sum: f64 = completed
        .pnl
        .by_factor_conditional_shapley_grouped
        .as_ref()
        .unwrap()
        .values()
        .sum();
    assert!((naive_sum - total).abs() < 1e-12);
    assert!((full_sum - total).abs() < 1e-10);
    assert!((explicit_sum - total).abs() < 1e-10);
    assert!((grouped_sum - total).abs() < 1e-10);
    // Unanchored factors stay exact 0.0 in explicit attribution.
    assert_eq!(
        completed
            .pnl
            .by_factor_conditional_shapley_explicit
            .as_ref()
            .unwrap()["XLK"],
        0.0
    );
    let comp_meta = completed.completion.as_ref().unwrap();
    assert!((comp_meta.completed_pnl.unwrap() - total).abs() < 1e-12);
    assert!(comp_meta.student_t_tail_prob.unwrap() >= comp_meta.chi2_tail_prob);

    // AR(1) VIX horizon variance scaling is strictly sublinear for h > 1 and equals 1 at h = 1.
    assert!((factor_horizon_variance_scale("VIX", 1.0) - 1.0).abs() < 1e-12);
    assert!(factor_horizon_variance_scale("VIX", 13.0) < 7.0);
    assert!((factor_horizon_variance_scale("SPY", 13.0) - 13.0).abs() < 1e-12);

    // Heavy-tailed Student-t(5) gives strictly larger tail probability than chi2 at extreme d.
    let (p_chi2, _) = classify_plausibility(5.0, 8);
    let (p_t5, _) = classify_plausibility_student_t(5.0, 8, DEFAULT_STUDENT_T_NU);
    assert!(p_t5 > p_chi2 * 5.0);
}
