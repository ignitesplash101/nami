use super::*;

fn synthetic_fixture() -> (
    Vec<String>,
    BetaMatrix,
    RelativeBasis,
    CovarianceMatrix,
    IndexMap<String, TickerRegressionStats>,
    Vec<OptimizerScenarioInput>,
) {
    let factors = vec![
        "SPY".to_string(),
        "XLK".to_string(),
        "TNX".to_string(),
        "GLD".to_string(),
    ];
    // Universe: HIGHBETA (tech), STEADY (staples), HEDGE_TLT (rates/defensive), GLD_ETF, CASH
    let tickers = vec![
        "NVDA".to_string(),
        "JNJ".to_string(),
        "TLT".to_string(),
        "GLD".to_string(),
        "CASH".to_string(),
    ];
    let fit_tickers = vec![
        "NVDA".to_string(),
        "JNJ".to_string(),
        "TLT".to_string(),
        "GLD".to_string(),
    ];
    // 4 non-cash tickers x 4 factors (row-major: rows[ticker_idx][factor_idx])
    let b_rows = vec![
        // SPY   XLK(rel)  TNX    GLD
        vec![1.60, 0.90, -0.50, -0.05],  // NVDA
        vec![0.55, -0.20, 0.05, 0.05],   // JNJ
        vec![-0.25, -0.10, -3.50, 0.20], // TLT
        vec![0.05, -0.05, -0.60, 0.95],  // GLD
    ];
    let betas_rel = BetaMatrix {
        tickers: fit_tickers,
        factors: factors.clone(),
        rows: b_rows,
    };

    let mut loadings = IndexMap::new();
    loadings.insert("XLK".to_string(), 1.15);
    let basis = RelativeBasis {
        market: "SPY".to_string(),
        loadings,
    };

    // Weekly factor covariance (PD)
    let cov_1w = CovarianceMatrix {
        factors,
        data: vec![
            vec![0.00050, 0.00060, -0.00001, 0.00003],
            vec![0.00060, 0.00090, -0.00002, 0.00002],
            vec![-0.00001, -0.00002, 0.000004, -0.000003],
            vec![0.00003, 0.00002, -0.000003, 0.00030],
        ],
    };

    let mut stats = IndexMap::new();
    stats.insert(
        "NVDA".to_string(),
        TickerRegressionStats {
            r2: 0.65,
            r2_adj: Some(0.62),
            p_eff: Some(3.5),
            n_obs: 156,
            idio_vol_weekly: 0.045,
            beta_se: None,
        },
    );
    stats.insert(
        "JNJ".to_string(),
        TickerRegressionStats {
            r2: 0.45,
            r2_adj: Some(0.42),
            p_eff: Some(3.5),
            n_obs: 156,
            idio_vol_weekly: 0.018,
            beta_se: None,
        },
    );
    stats.insert(
        "TLT".to_string(),
        TickerRegressionStats {
            r2: 0.85,
            r2_adj: Some(0.84),
            p_eff: Some(3.5),
            n_obs: 156,
            idio_vol_weekly: 0.010,
            beta_se: None,
        },
    );
    stats.insert(
        "GLD".to_string(),
        TickerRegressionStats {
            r2: 0.90,
            r2_adj: Some(0.89),
            p_eff: Some(3.5),
            n_obs: 156,
            idio_vol_weekly: 0.008,
            beta_se: None,
        },
    );

    let mut s_crash = IndexMap::new();
    s_crash.insert("SPY".to_string(), -0.18);
    s_crash.insert("XLK".to_string(), -0.25);
    s_crash.insert("TNX".to_string(), -0.005);
    s_crash.insert("GLD".to_string(), 0.08);

    let mut s_rates = IndexMap::new();
    s_rates.insert("SPY".to_string(), -0.10);
    s_rates.insert("XLK".to_string(), -0.16);
    s_rates.insert("TNX".to_string(), 0.012);
    s_rates.insert("GLD".to_string(), -0.03);

    let scenarios = vec![
        OptimizerScenarioInput {
            key: "equity_crash".to_string(),
            name: "Equity Crash".to_string(),
            shocks_abs: s_crash,
            is_custom: false,
            include_in_objective: true,
            include_in_comparison: true,
        },
        OptimizerScenarioInput {
            key: "rates_surge".to_string(),
            name: "Rates Surge".to_string(),
            shocks_abs: s_rates,
            is_custom: false,
            include_in_objective: true,
            include_in_comparison: true,
        },
    ];

    (tickers, betas_rel, basis, cov_1w, stats, scenarios)
}

#[test]
fn analytical_gradients_match_central_finite_differences_for_all_goals() {
    let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    let mut current = IndexMap::new();
    current.insert("NVDA".to_string(), 0.50);
    current.insert("JNJ".to_string(), 0.30);
    current.insert("TLT".to_string(), 0.15);
    current.insert("GLD".to_string(), 0.05);
    let cands = HashSet::new();
    let views = vec![OptimizerView {
        ticker: "NVDA".to_string(),
        expected_return_annual: 0.18,
        confidence: 0.6,
        vs_ticker: None,
    }];
    let fb = IndexMap::new();
    let tb = IndexMap::new();

    let input = OptimizePortfolioInput {
        portfolio_name: "Test",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: Some("NVDA"),
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: Some(100_000.0),
        scenarios: &scenarios,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: None,
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 10.0,
        risk_aversion: Some(2.5),
        factor_bounds: &fb,
        ticker_bounds: &tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &views,
        include_frontier: false,
    };
    let w0 = DVector::from_vec(vec![0.50, 0.30, 0.15, 0.05, 0.0]);
    let mut warns = Vec::new();
    let model = build_risk_model(&input, &w0, 2.5, &mut warns).unwrap();
    let w_test = DVector::from_vec(vec![0.35, 0.25, 0.20, 0.15, 0.05]);
    let sc_idx = vec![0, 1];
    let eps = 1e-6;

    for goal in [
        OptimizationGoal::MinVolatility,
        OptimizationGoal::RiskParity,
        OptimizationGoal::StressHardened,
        OptimizationGoal::FactorTarget,
        OptimizationGoal::MaxSharpe,
        OptimizationGoal::TrackBenchmark,
    ] {
        let (_f0, grad) =
            eval_goal_objective(goal, &model, &w_test, &w0, 0.001, 2.5, &sc_idx, None);
        for i in 0..w_test.len() {
            let mut wp = w_test.clone();
            let mut wm = w_test.clone();
            wp[i] += eps;
            wm[i] -= eps;
            let (fp, _) = eval_goal_objective(goal, &model, &wp, &w0, 0.001, 2.5, &sc_idx, None);
            let (fm, _) = eval_goal_objective(goal, &model, &wm, &w0, 0.001, 2.5, &sc_idx, None);
            let fd = (fp - fm) / (2.0 * eps);
            assert!(
                (grad[i] - fd).abs() < 1e-5,
                "gradient mismatch for {goal:?} idx={i}: analytical={} fd={}",
                grad[i],
                fd
            );
        }
    }
}

#[test]
fn min_vol_risk_parity_stress_hardened_and_euler_identities_hold() {
    let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    // Start heavily concentrated in high-beta NVDA (80% NVDA, 20% JNJ); TLT/GLD/CASH are candidates.
    let mut current = IndexMap::new();
    current.insert("NVDA".to_string(), 0.80);
    current.insert("JNJ".to_string(), 0.20);
    let cands: HashSet<String> = ["TLT", "GLD", "CASH"]
        .into_iter()
        .map(String::from)
        .collect();
    let fb = IndexMap::new();
    let tb = IndexMap::new();

    // 1. MinVolatility lowers annualized volatility substantially and sums Euler risk shares to 1.0.
    let mv = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "Concentrated Tech",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: Some(1_000_000.0),
        scenarios: &scenarios,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(0.45),
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.005,
        transaction_cost_bps: 10.0,
        risk_aversion: None,
        factor_bounds: &fb,
        ticker_bounds: &tb,
        locked_tickers: &[],
        excluded_tickers: &["CASH".to_string()],
        max_stress_loss: None,
        views: &[],
        include_frontier: true,
    })
    .unwrap();
    assert!(mv.feasible);
    assert!(mv.optimized.annualized_vol < mv.current.annualized_vol * 0.65);
    assert!((mv.optimized.net_exposure - 1.0).abs() < 1e-6);
    let sum_pcr: f64 = mv.optimized.risk_contribution_by_ticker.values().sum();
    assert!(
        (sum_pcr - 1.0).abs() < 1e-8,
        "Euler ticker PCR sum={sum_pcr}"
    );
    let sum_grp: f64 = mv.optimized.factor_risk_by_group.values().sum();
    assert!(
        (sum_grp - 1.0).abs() < 1e-8,
        "Euler group risk sum={sum_grp}"
    );
    assert!(mv.frontier.len() >= 3);
    let eligible_non_terminal: Vec<&OptimizerFrontierPoint> = mv.frontier[1..mv.frontier.len() - 1]
        .iter()
        .filter(|pt| pt.eligible)
        .collect();
    assert!(!eligible_non_terminal.is_empty());
    for point in &mv.frontier[..mv.frontier.len() - 1] {
        if !point.eligible && !point.label.starts_with("Current") {
            assert!(
                point.detail.is_none(),
                "Infeasible frontier candidate '{}' must not expose trade detail",
                point.label
            );
            assert!(point.infeasibility_reason.is_some());
            continue;
        }
        let detail = point.detail.as_ref().unwrap();
        assert_eq!(detail.summary.holdings, point.holdings);
        assert_eq!(detail.summary.worst_stress_pnl, point.worst_stress_pnl);
        for trade in &detail.trades {
            let weight = point
                .holdings
                .get(&trade.ticker)
                .copied()
                .unwrap_or_default();
            assert!((weight - trade.optimized_weight).abs() < 1e-6);
        }
    }
    let baseline_point = mv.frontier[0].detail.as_ref().unwrap();
    assert!(baseline_point
        .stress_comparison
        .iter()
        .all(|row| row.delta_pnl.abs() < 1e-10));
    assert!(baseline_point
        .trades
        .iter()
        .all(|row| (row.optimized_risk_share - row.current_risk_share).abs() < 1e-10));
    assert!(mv.frontier.last().unwrap().annualized_vol <= mv.frontier[0].annualized_vol + 1e-4);

    // 2. RiskParity equalizes risk shares across the 4 non-CASH holdings.
    let non_cash_tickers = vec![
        "NVDA".to_string(),
        "JNJ".to_string(),
        "TLT".to_string(),
        "GLD".to_string(),
    ];
    let rp = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "RP Test",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &non_cash_tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::RiskParity,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(0.95),
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &fb,
        ticker_bounds: &tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    })
    .unwrap();
    assert!(rp.feasible);
    for t in &non_cash_tickers {
        let rc = rp
            .optimized
            .risk_contribution_by_ticker
            .get(t)
            .copied()
            .unwrap_or(0.0);
        assert!(
            (rc - 0.25).abs() < 0.015,
            "ERC risk share for {t} should be ~0.25, got {rc:.4}"
        );
    }

    // 3. StressHardened cuts worst stress drawdown significantly vs concentrated NVDA book.
    let sh = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "Stress Hardened",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::StressHardened,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(0.50),
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.005,
        transaction_cost_bps: 5.0,
        risk_aversion: None,
        factor_bounds: &fb,
        ticker_bounds: &tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    })
    .unwrap();
    assert!(sh.feasible);
    assert!(
        sh.optimized.worst_stress_pnl > sh.current.worst_stress_pnl + 0.10,
        "StressHardened should slash worst crisis loss: cur={} opt={}",
        sh.current.worst_stress_pnl,
        sh.optimized.worst_stress_pnl
    );
}

#[test]
fn factor_bounds_turnover_cap_bl_views_ls_and_infeasibility_diagnostics() {
    let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    let mut current = IndexMap::new();
    current.insert("NVDA".to_string(), 0.70);
    current.insert("JNJ".to_string(), 0.30);
    let cands: HashSet<String> = ["TLT", "GLD", "CASH"]
        .into_iter()
        .map(String::from)
        .collect();
    let tb = IndexMap::new();

    // 1. FactorTarget with SPY <= 0.50 and max_turnover <= 0.65.
    let mut fb = IndexMap::new();
    fb.insert(
        "SPY".to_string(),
        OptimizerBound {
            min: None,
            max: Some(0.50),
            target: None,
        },
    );
    let ft = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "Factor Hedge",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::FactorTarget,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(0.60),
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: Some(0.65),
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &fb,
        ticker_bounds: &tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    })
    .unwrap();
    assert!(ft.feasible, "diagnostics={:?}", ft.constraint_diagnostics);
    assert!(ft.optimized.factor_exposures["SPY"] <= 0.505);
    assert!(
        ft.turnover_one_way <= 0.65 + 1e-8,
        "FactorTarget turnover {} exceeded 0.65 cap",
        ft.turnover_one_way
    );

    // 2. Black–Litterman MaxSharpe view tilts toward GLD when bullish on GLD.
    let empty_fb = IndexMap::new();
    let views = vec![OptimizerView {
        ticker: "GLD".to_string(),
        expected_return_annual: 0.25,
        confidence: 0.85,
        vs_ticker: None,
    }];
    let bl = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "BL Views",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::MaxSharpe,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(0.60),
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &empty_fb,
        ticker_bounds: &tb,
        locked_tickers: &[],
        excluded_tickers: &["CASH".to_string()],
        max_stress_loss: None,
        views: &views,
        include_frontier: false,
    })
    .unwrap();
    assert!(bl.optimized.holdings.get("GLD").copied().unwrap_or(0.0) > 0.20);

    // 3. DollarNeutral maintains ~0 net exposure and non-degenerate gross exposure.
    let dn = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "DN Book",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::DollarNeutral,
        max_weight: Some(0.40),
        min_weight: Some(-0.40),
        max_gross_exposure: Some(1.6),
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &empty_fb,
        ticker_bounds: &tb,
        locked_tickers: &[],
        excluded_tickers: &["CASH".to_string()],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    })
    .unwrap();
    assert!(dn.optimized.net_exposure.abs() < 1e-4);
    assert!(dn.optimized.gross_exposure >= 0.80);

    // 4. Impossible max_weight (5% across 5 tickers = 25% < 100%) returns clear diagnostic, not panic.
    let inf = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "Infeasible Test",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(0.05),
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &empty_fb,
        ticker_bounds: &tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    })
    .unwrap();
    assert!(!inf.feasible);
    assert_eq!(inf.solver_status, "proven_infeasible");
    assert_eq!(inf.is_relaxed_illustration, Some(true));
    assert_eq!(inf.trade_ready, Some(false));
    assert!(inf
        .constraint_diagnostics
        .iter()
        .any(|d| d.constraint == "max_weight"
            && (d.status == "infeasible" || d.status == "violated")));
    assert!((inf.optimized.net_exposure - 1.0).abs() < 1e-6);
}

#[test]
fn locked_position_above_its_maximum_is_infeasible_even_with_a_minimum() {
    let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    let current: IndexMap<String, f64> = [("NVDA", 0.50), ("JNJ", 0.30), ("TLT", 0.20)]
        .map(|(t, w)| (t.to_string(), w))
        .into();
    let locked = ["NVDA".to_string()];
    for (min, max, feasible) in [
        (Some(0.05), Some(0.20), false),
        (None, Some(0.20), false),
        (Some(0.60), Some(0.80), false),
        (Some(0.05), Some(0.60), true),
    ] {
        let bounds = IndexMap::from([(
            "NVDA".to_string(),
            OptimizerBound {
                min,
                max,
                target: None,
            },
        )]);
        let result = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Locked",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &HashSet::new(),
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: Some(100_000.0),
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.70),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: None,
            min_position_weight: 0.0,
            transaction_cost_bps: 10.0,
            risk_aversion: None,
            factor_bounds: &IndexMap::new(),
            ticker_bounds: &bounds,
            locked_tickers: &locked,
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        assert_eq!(result.feasible, feasible, "{min:?} {max:?}");
        // Every sale and purchase costs money; the change in cash is not a trade.
        let traded: f64 = result
            .trades
            .iter()
            .filter(|t| t.ticker != "CASH")
            .map(|t| t.delta_weight.abs())
            .sum();
        assert!((result.estimated_cost_bps - traded * 10.0).abs() < 1e-6);
    }
}

#[test]
fn rejects_invalid_bounds_and_excessive_constraint_counts() {
    let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    let mut current = IndexMap::new();
    current.insert("NVDA".to_string(), 0.50);
    current.insert("JNJ".to_string(), 0.30);
    current.insert("TLT".to_string(), 0.15);
    current.insert("GLD".to_string(), 0.05);
    let cands = HashSet::new();
    let empty_fb = IndexMap::new();
    let empty_tb = IndexMap::new();

    // 1. Negative CASH lower bound in LongOnly must return Validation error (never panic).
    let mut neg_cash_tb = IndexMap::new();
    neg_cash_tb.insert(
        "CASH".to_string(),
        OptimizerBound {
            min: Some(-0.20),
            max: Some(0.10),
            target: None,
        },
    );
    let err = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "Neg Cash",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: None,
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &empty_fb,
        ticker_bounds: &neg_cash_tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    })
    .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));

    // 2. Excessively many Black-Litterman views (> 32) rejected fail-closed.
    let too_many_views: Vec<OptimizerView> = (0..33)
        .map(|_| OptimizerView {
            ticker: "NVDA".to_string(),
            expected_return_annual: 0.10,
            confidence: 0.5,
            vs_ticker: None,
        })
        .collect();
    let err = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "Too Many Views",
        as_of: "2026-12-12",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::MaxSharpe,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: None,
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &empty_fb,
        ticker_bounds: &empty_tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &too_many_views,
        include_frontier: false,
    })
    .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));
}

#[test]
fn extended_optimizer_enforces_tag_bounds_and_computes_exact_executable_shares() {
    let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    let mut current = IndexMap::new();
    current.insert("NVDA".to_string(), 0.60);
    current.insert("JNJ".to_string(), 0.25);
    current.insert("TLT".to_string(), 0.10);
    current.insert("CASH".to_string(), 0.05);

    let cands: HashSet<String> = ["GLD".to_string()].into_iter().collect();
    let empty_fb = IndexMap::new();
    let empty_tb = IndexMap::new();

    // Cap tag "Semiconductors" (NVDA) at <= 30% and compute executable integer shares for $100k NAV.
    let group_bounds = vec![GroupWeightBound {
        label: "Tag: Semiconductors".to_string(),
        tickers: vec!["NVDA".to_string()],
        min_weight: None,
        max_weight: Some(0.30),
    }];

    let mut quotes = IndexMap::new();
    quotes.insert(
        "NVDA".to_string(),
        ExecutablePositionQuote {
            ticker: "NVDA".to_string(),
            instrument_name: "NVIDIA Corp".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(120.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(500.0),
            current_mtm_reporting: Some(60_000.0),
            account_scope: Some("Taxable".to_string()),
            owner_scope: Some("Personal".to_string()),
            binding_constraints: vec!["Tag: Semiconductors <= 30%".to_string()],
            account_lots: Vec::new(),
        },
    );
    quotes.insert(
        "JNJ".to_string(),
        ExecutablePositionQuote {
            ticker: "JNJ".to_string(),
            instrument_name: "Johnson & Johnson".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(160.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(156.25),
            current_mtm_reporting: Some(25_000.0),
            account_scope: Some("Taxable".to_string()),
            owner_scope: Some("Personal".to_string()),
            binding_constraints: vec![],
            account_lots: Vec::new(),
        },
    );
    quotes.insert(
        "TLT".to_string(),
        ExecutablePositionQuote {
            ticker: "TLT".to_string(),
            instrument_name: "20+ Year Treasury ETF".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(90.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(111.11),
            current_mtm_reporting: Some(10_000.0),
            account_scope: Some("Taxable".to_string()),
            owner_scope: Some("Personal".to_string()),
            binding_constraints: vec![],
            account_lots: Vec::new(),
        },
    );
    quotes.insert(
        "GLD".to_string(),
        ExecutablePositionQuote {
            ticker: "GLD".to_string(),
            instrument_name: "SPDR Gold Shares".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(250.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(0.0),
            current_mtm_reporting: Some(0.0),
            account_scope: None,
            owner_scope: None,
            binding_constraints: vec![],
            account_lots: Vec::new(),
        },
    );

    let exec_in = ExecutablePlanInput {
        reporting_currency: "USD".to_string(),
        current_nav_reporting: 100_000.0,
        usd_to_reporting_rate: Some(1.0),
        rounding_mode: ShareRoundingMode::Integer,
        min_trade_amount_reporting: 50.0,
        quotes,
        household_notes: vec!["Synthetic test".to_string()],
        account_cash_seeds: vec![],
        available_cash_only: false,
        owner_isolation: false,
        proxy_mappings: vec![],
        is_hypothetical_weights: false,
        has_declared_nav: true,
    };

    let resp = optimize_portfolio_math_extended(
        &OptimizePortfolioInput {
            portfolio_name: "Household Synthetic",
            as_of: "2026-12-12",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: Some(100_000.0),
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.60),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: Some(0.50),
            min_position_weight: 0.0,
            transaction_cost_bps: 10.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        },
        &group_bounds,
        Some(&exec_in),
    )
    .unwrap();

    let nvda_w = resp.optimized.holdings.get("NVDA").copied().unwrap_or(0.0);
    assert!(
        nvda_w <= 0.305,
        "NVDA weight {nvda_w} exceeded 30% tag bound"
    );

    let plan = resp.executable_plan.as_ref().expect("executable plan");
    assert_eq!(plan.reporting_currency, "USD");
    assert!(plan.post_rounding_vol.unwrap() > 0.0);
    let nvda_row = plan.rows.iter().find(|r| r.ticker == "NVDA").unwrap();
    assert!(nvda_row.delta_shares.unwrap() < 0.0);
    // Rounded target shares must be an integer
    let tr = nvda_row.target_shares_rounded.unwrap();
    assert!((tr - tr.round()).abs() < 1e-9);
    // ExchangeLot mode gives 100-share lots for Tokyo stocks
    assert_eq!(
        default_lot_size_for_ticker("7203.T", ShareRoundingMode::ExchangeLot),
        100.0
    );

    // Allocation drift check
    let mut prices = IndexMap::new();
    prices.insert("NVDA".to_string(), 120.0);
    prices.insert("JNJ".to_string(), 160.0);
    let drift = compute_allocation_drift(
        "opt_1",
        "Target MinVol",
        "USD",
        &resp.optimized.holdings,
        &current,
        Some(100_000.0),
        &prices,
        ShareRoundingMode::Integer,
    );
    assert!(drift.max_abs_drift > 0.20);
    let nvda_drift = drift.rows.iter().find(|r| r.ticker == "NVDA").unwrap();
    assert_eq!(nvda_drift.action, "sell");
    assert!(nvda_drift.rebalance_shares.unwrap() < 0.0);
}

#[test]
fn five_asset_turnover_and_cap_boundary_regression() {
    // Exact 5-asset long-only regression:
    // Start w0 = [0.36, 0.26, 0.18, 0.12, 0.08], net=1, zero costs, no extra constraints.
    let factors = vec![
        "SPY".to_string(),
        "XLK".to_string(),
        "TNX".to_string(),
        "GLD".to_string(),
    ];
    let tickers = vec![
        "SYN1".to_string(),
        "SYN2".to_string(),
        "SYN3".to_string(),
        "SYN4".to_string(),
        "SYN5".to_string(),
    ];
    let betas_rel = BetaMatrix {
        tickers: tickers.clone(),
        factors: factors.clone(),
        rows: vec![
            vec![1.55, 0.85, -0.45, -0.05],
            vec![1.35, 0.55, -0.30, -0.02],
            vec![0.95, 0.10, -0.10, 0.02],
            vec![0.55, -0.20, 0.10, 0.10],
            vec![0.10, -0.10, -1.80, 0.40],
        ],
    };
    let mut loadings = IndexMap::new();
    loadings.insert("XLK".to_string(), 1.15);
    let basis = RelativeBasis {
        market: "SPY".to_string(),
        loadings,
    };
    let cov_1w = CovarianceMatrix {
        factors,
        data: vec![
            vec![0.00050, 0.00060, -0.00001, 0.00003],
            vec![0.00060, 0.00090, -0.00002, 0.00002],
            vec![-0.00001, -0.00002, 0.000004, -0.000003],
            vec![0.00003, 0.00002, -0.000003, 0.00030],
        ],
    };
    let mut stats = IndexMap::new();
    for (tk, vol) in [
        ("SYN1", 0.045),
        ("SYN2", 0.038),
        ("SYN3", 0.025),
        ("SYN4", 0.018),
        ("SYN5", 0.011),
    ] {
        stats.insert(
            tk.to_string(),
            TickerRegressionStats {
                r2: 0.60,
                r2_adj: Some(0.58),
                p_eff: Some(3.5),
                n_obs: 156,
                idio_vol_weekly: vol,
                beta_se: None,
            },
        );
    }
    let mut s_crash = IndexMap::new();
    s_crash.insert("SPY".to_string(), -0.18);
    s_crash.insert("XLK".to_string(), -0.25);
    s_crash.insert("TNX".to_string(), -0.005);
    s_crash.insert("GLD".to_string(), 0.08);
    let scenarios = vec![OptimizerScenarioInput {
        key: "equity_crash".to_string(),
        name: "Equity Crash".to_string(),
        shocks_abs: s_crash,
        is_custom: false,
        include_in_objective: true,
        include_in_comparison: true,
    }];

    let mut current = IndexMap::new();
    current.insert("SYN1".to_string(), 0.36);
    current.insert("SYN2".to_string(), 0.26);
    current.insert("SYN3".to_string(), 0.18);
    current.insert("SYN4".to_string(), 0.12);
    current.insert("SYN5".to_string(), 0.08);

    let cands = HashSet::new();
    let fb = IndexMap::new();
    let tb = IndexMap::new();

    let run_case = |max_w: f64, max_to: f64| {
        optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Five Asset Regression",
            as_of: "2026-12-07",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::StressHardened,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(max_w),
            min_weight: Some(0.0),
            max_gross_exposure: None,
            max_turnover: Some(max_to),
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap()
    };

    let recompute_to = |resp: &PortfolioOptimizeResponse| -> f64 {
        0.5 * tickers
            .iter()
            .map(|t| {
                let w0 = current.get(t).copied().unwrap_or(0.0);
                let w1 = resp.optimized.holdings.get(t).copied().unwrap_or(0.0);
                (w1 - w0).abs()
            })
            .sum::<f64>()
    };

    // Case 1: max_weight=0.25, max_turnover=0.10 -> PROVEN INFEASIBLE (at least 12% must move)
    let c_infeas = run_case(0.25, 0.10);
    let to_infeas = recompute_to(&c_infeas);
    eprintln!(
        "CASE 1 (cap=25%, to=10%): feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}, max_w={:.8}",
        c_infeas.feasible,
        c_infeas.solver_status,
        c_infeas.turnover_one_way,
        to_infeas,
        c_infeas.optimized.holdings.values().copied().fold(0.0_f64, f64::max),
    );

    // Case 2: max_weight=0.25, max_turnover=0.12 -> FEASIBLE boundary (witness [0.25,0.25,0.20,0.17,0.13])
    let c_exact12 = run_case(0.25, 0.12);
    let to_exact12 = recompute_to(&c_exact12);
    eprintln!(
        "CASE 2 (cap=25%, to=12%): feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}, max_w={:.8}",
        c_exact12.feasible,
        c_exact12.solver_status,
        c_exact12.turnover_one_way,
        to_exact12,
        c_exact12.optimized.holdings.values().copied().fold(0.0_f64, f64::max),
    );

    // Case 3: max_weight=0.40, max_turnover=0.00 -> FEASIBLE unchanged portfolio
    let c_zero = run_case(0.40, 0.00);
    let to_zero = recompute_to(&c_zero);
    eprintln!(
        "CASE 3 (cap=40%, to=0%):  feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}, max_w={:.8}",
        c_zero.feasible,
        c_zero.solver_status,
        c_zero.turnover_one_way,
        to_zero,
        c_zero.optimized.holdings.values().copied().fold(0.0_f64, f64::max),
    );

    // Case 4: max_weight=0.40, max_turnover=0.10 -> FEASIBLE with strict turnover <= 0.10 + 1e-8
    let c_40_10 = run_case(0.40, 0.10);
    let to_40_10 = recompute_to(&c_40_10);
    eprintln!(
        "CASE 4 (cap=40%, to=10%): feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}, max_w={:.8}",
        c_40_10.feasible,
        c_40_10.solver_status,
        c_40_10.turnover_one_way,
        to_40_10,
        c_40_10.optimized.holdings.values().copied().fold(0.0_f64, f64::max),
    );

    assert!(
        !c_infeas.feasible,
        "25% cap with 10% turnover MUST be infeasible (min turnover = 12%)"
    );
    assert!(
        c_exact12.feasible,
        "25% cap with 12% turnover MUST be feasible"
    );
    assert!(
        to_exact12 <= 0.12 + 1e-8,
        "25%/12% turnover {to_exact12} exceeded cap"
    );
    assert!(c_zero.feasible, "40% cap with 0% turnover MUST be feasible");
    assert!(to_zero <= 1e-8, "40%/0% turnover {to_zero} exceeded 0");
    assert!(
        c_40_10.feasible,
        "40% cap with 10% turnover MUST be feasible"
    );
    assert!(
        to_40_10 <= 0.10 + 1e-8,
        "40%/10% turnover {to_40_10} exceeded 10% cap"
    );
}

#[test]
fn twenty_three_asset_skewed_book_turnover_cap_regression() {
    // Synthetic 23-name skewed long-only book (top two weights ~36% + 26% = 62%, tail names down to 0.3%)
    // Reproduces observed false feasibility when max_turnover=0.10 under default cap, 40% cap,
    // dust=0.005, and dust=0.0.
    let factors = vec![
        "SPY".to_string(),
        "XLK".to_string(),
        "TNX".to_string(),
        "GLD".to_string(),
    ];
    let raw_weights: [f64; 23] = [
        0.360, 0.258, 0.072, 0.044, 0.041, 0.036, 0.035, 0.022, 0.018, 0.015, 0.013, 0.012, 0.011,
        0.010, 0.009, 0.008, 0.007, 0.006, 0.006, 0.005, 0.004, 0.004, 0.004,
    ];
    let tickers: Vec<String> = (1..=23).map(|i| format!("SYN{i:02}")).collect();
    let mut current = IndexMap::new();
    let mut b_rows = Vec::with_capacity(23);
    let mut stats = IndexMap::new();
    for (idx, (tk, &w)) in tickers.iter().zip(raw_weights.iter()).enumerate() {
        current.insert(tk.clone(), w);
        let beta_spy = if idx < 2 {
            1.75
        } else if idx < 8 {
            1.25 - (idx as f64) * 0.05
        } else if idx < 18 {
            0.85 - ((idx - 8) as f64) * 0.04
        } else {
            0.15
        };
        let beta_xlk = if idx < 4 { 0.85 } else { -0.10 };
        let beta_tnx = if idx >= 18 { -2.4 } else { -0.30 };
        let beta_gld = if idx >= 20 { 0.70 } else { 0.02 };
        b_rows.push(vec![beta_spy, beta_xlk, beta_tnx, beta_gld]);
        stats.insert(
            tk.clone(),
            TickerRegressionStats {
                r2: 0.55,
                r2_adj: Some(0.52),
                p_eff: Some(3.5),
                n_obs: 156,
                idio_vol_weekly: if idx < 2 { 0.055 } else { 0.022 },
                beta_se: None,
            },
        );
    }
    let betas_rel = BetaMatrix {
        tickers: tickers.clone(),
        factors: factors.clone(),
        rows: b_rows,
    };
    let mut loadings = IndexMap::new();
    loadings.insert("XLK".to_string(), 1.15);
    let basis = RelativeBasis {
        market: "SPY".to_string(),
        loadings,
    };
    let cov_1w = CovarianceMatrix {
        factors,
        data: vec![
            vec![0.00050, 0.00060, -0.00001, 0.00003],
            vec![0.00060, 0.00090, -0.00002, 0.00002],
            vec![-0.00001, -0.00002, 0.000004, -0.000003],
            vec![0.00003, 0.00002, -0.000003, 0.00030],
        ],
    };
    let mut s_crash = IndexMap::new();
    s_crash.insert("SPY".to_string(), -0.22);
    s_crash.insert("XLK".to_string(), -0.32);
    s_crash.insert("TNX".to_string(), -0.006);
    s_crash.insert("GLD".to_string(), 0.09);
    let scenarios = vec![OptimizerScenarioInput {
        key: "tech_crash".to_string(),
        name: "Tech Crash".to_string(),
        shocks_abs: s_crash,
        is_custom: false,
        include_in_objective: true,
        include_in_comparison: true,
    }];
    let cands = HashSet::new();
    let fb = IndexMap::new();
    let tb = IndexMap::new();

    for (label, max_w, dust) in [
        ("default_cap/dust=0.005", None, 0.005),
        ("cap=0.40/dust=0.005", Some(0.40), 0.005),
        ("cap=0.40/dust=0.0", Some(0.40), 0.0),
        ("cap=0.25/dust=0.0", Some(0.25), 0.0),
    ] {
        let resp = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "Skewed 23",
            as_of: "2026-12-07",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::StressHardened,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: max_w,
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: Some(0.10),
            min_position_weight: dust,
            transaction_cost_bps: 10.0,
            risk_aversion: None,
            factor_bounds: &fb,
            ticker_bounds: &tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();
        let recomputed_to: f64 = 0.5
            * tickers
                .iter()
                .map(|t| {
                    let w0 = current.get(t).copied().unwrap_or(0.0);
                    let w1 = resp.optimized.holdings.get(t).copied().unwrap_or(0.0);
                    (w1 - w0).abs()
                })
                .sum::<f64>();
        eprintln!(
            "23-ASSET [{label}]: feasible={}, status={}, reported_to={:.8}, recomputed_to={:.8}",
            resp.feasible, resp.solver_status, resp.turnover_one_way, recomputed_to
        );
        if matches!(max_w, Some(0.40)) {
            assert!(resp.feasible, "{label} MUST be feasible");
            assert_eq!(resp.trade_ready, Some(true));
            assert!(
                recomputed_to <= 0.10 + 1e-8,
                "{label}: recomputed turnover {recomputed_to:.8} exceeded 0.10"
            );
        } else {
            assert!(
                !resp.feasible,
                "{label}: default/0.25 cap requires 11.8% turnover > 10% cap, MUST be infeasible"
            );
            assert_eq!(resp.solver_status, "proven_infeasible");
            assert_eq!(resp.trade_ready, Some(false));
            assert_eq!(resp.is_relaxed_illustration, Some(true));
            let min_req = resp.min_required_turnover.expect("min_required_turnover");
            assert!(
                (min_req - 0.118).abs() < 1e-9,
                "{label}: expected min_required_turnover=0.118, got {min_req}"
            );
        }
    }
}

#[test]
fn property_suite_all_goals_modes_edge_cases_rounding_funding_and_randomized_books() {
    use rand::{rngs::StdRng, Rng, SeedableRng};

    let (tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    let mut current = IndexMap::new();
    current.insert("NVDA".to_string(), 0.45);
    current.insert("JNJ".to_string(), 0.30);
    current.insert("TLT".to_string(), 0.15);
    current.insert("GLD".to_string(), 0.05);
    current.insert("CASH".to_string(), 0.05);

    let cands = HashSet::new();
    let empty_fb = IndexMap::new();
    let empty_tb = IndexMap::new();

    // 1. All 6 goals x 3 book modes under tight 10% turnover cap with frontier validation
    for goal in [
        OptimizationGoal::MinVolatility,
        OptimizationGoal::RiskParity,
        OptimizationGoal::StressHardened,
        OptimizationGoal::FactorTarget,
        OptimizationGoal::MaxSharpe,
        OptimizationGoal::TrackBenchmark,
    ] {
        for mode in [
            OptimizationBookMode::LongOnly,
            OptimizationBookMode::FundedLongShort,
            OptimizationBookMode::DollarNeutral,
        ] {
            let mut start_book = current.clone();
            if mode == OptimizationBookMode::DollarNeutral {
                start_book.clear();
                start_book.insert("NVDA".to_string(), 0.40);
                start_book.insert("JNJ".to_string(), 0.20);
                start_book.insert("TLT".to_string(), -0.35);
                start_book.insert("GLD".to_string(), -0.25);
                start_book.insert("CASH".to_string(), 0.0);
            }
            let resp = optimize_portfolio_math(&OptimizePortfolioInput {
                portfolio_name: "PropTest",
                as_of: "2026-12-07",
                current_holdings: &start_book,
                universe_tickers: &tickers,
                candidate_tickers: &cands,
                betas_rel: &betas_rel,
                basis: &basis,
                cov_1w_abs: &cov_1w,
                stats: &stats,
                benchmark_ticker: Some("NVDA"),
                benchmark_betas_rel: None,
                benchmark_idio_weekly: None,
                portfolio_nav: Some(100_000.0),
                scenarios: &scenarios,
                goal,
                book_mode: mode,
                max_weight: Some(0.50),
                min_weight: if mode == OptimizationBookMode::LongOnly {
                    Some(0.0)
                } else {
                    Some(-0.40)
                },
                max_gross_exposure: if mode == OptimizationBookMode::LongOnly {
                    None
                } else {
                    Some(1.6)
                },
                max_turnover: Some(0.10),
                min_position_weight: 0.005,
                transaction_cost_bps: 10.0,
                risk_aversion: None,
                factor_bounds: &empty_fb,
                ticker_bounds: &empty_tb,
                locked_tickers: &[],
                excluded_tickers: &[],
                max_stress_loss: None,
                views: &[],
                include_frontier: true,
            })
            .unwrap();

            let recomputed_to: f64 = 0.5
                * tickers
                    .iter()
                    .map(|t| {
                        let w0 = start_book.get(t).copied().unwrap_or(0.0);
                        let w1 = resp.optimized.holdings.get(t).copied().unwrap_or(0.0);
                        (w1 - w0).abs()
                    })
                    .sum::<f64>();

            assert!(
                resp.feasible,
                "Expected feasible for {goal:?}/{mode:?}, got status={} conflicts={:?}",
                resp.solver_status, resp.conflicting_constraints
            );
            assert!(
                recomputed_to <= 0.10 + TOL_TURNOVER,
                "{goal:?}/{mode:?} turnover {recomputed_to:.10} exceeded 0.10 + 1e-8"
            );
            for pt in &resp.frontier {
                if pt.eligible {
                    assert!(pt.feasible, "Eligible frontier point must be feasible");
                    assert!(
                        pt.turnover <= 0.10 + TOL_TURNOVER,
                        "Eligible frontier point turnover {:.10} exceeded cap",
                        pt.turnover
                    );
                }
            }
        }
    }

    // 2. Reject malformed parameters loudly instead of dropping/clamping
    let bad_to = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "BadTO",
        as_of: "2026-12-07",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(0.50),
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: Some(-0.05),
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &empty_fb,
        ticker_bounds: &empty_tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    });
    assert!(matches!(bad_to, Err(NamiError::Validation(_))));

    // 3. Conflicting lock + exclude on held ticker -> proven infeasible
    let conflict = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "ConflictLock",
        as_of: "2026-12-07",
        current_holdings: &current,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: None,
        scenarios: &scenarios,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(0.60),
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &empty_fb,
        ticker_bounds: &empty_tb,
        locked_tickers: &["NVDA".to_string()],
        excluded_tickers: &["NVDA".to_string()],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    })
    .unwrap();
    assert!(!conflict.feasible);
    assert_eq!(conflict.solver_status, "proven_infeasible");
    assert_eq!(conflict.trade_ready, Some(false));

    // 4. Cash-only portfolio (100% CASH) with 0% turnover stays exact 100% CASH
    let mut cash_only = IndexMap::new();
    cash_only.insert("CASH".to_string(), 1.0);
    let co = optimize_portfolio_math(&OptimizePortfolioInput {
        portfolio_name: "CashOnly",
        as_of: "2026-12-07",
        current_holdings: &cash_only,
        universe_tickers: &tickers,
        candidate_tickers: &cands,
        betas_rel: &betas_rel,
        basis: &basis,
        cov_1w_abs: &cov_1w,
        stats: &stats,
        benchmark_ticker: None,
        benchmark_betas_rel: None,
        benchmark_idio_weekly: None,
        portfolio_nav: Some(50_000.0),
        scenarios: &scenarios,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::LongOnly,
        max_weight: Some(1.0),
        min_weight: Some(0.0),
        max_gross_exposure: None,
        max_turnover: Some(0.0),
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: &empty_fb,
        ticker_bounds: &empty_tb,
        locked_tickers: &[],
        excluded_tickers: &[],
        max_stress_loss: None,
        views: &[],
        include_frontier: false,
    })
    .unwrap();
    assert!(co.feasible);
    assert!((co.optimized.holdings.get("CASH").copied().unwrap_or(0.0) - 1.0).abs() < 1e-8);
    assert!(co.turnover_one_way <= TOL_TURNOVER);

    // 5. Valid continuous target whose rounded executable plan fails per-account funding
    //    (Account B needs to buy GLD with $0 cash; Account A sells NVDA — never cross-net!)
    let mut acct_quotes = IndexMap::new();
    acct_quotes.insert(
        "NVDA".to_string(),
        ExecutablePositionQuote {
            ticker: "NVDA".to_string(),
            instrument_name: "Syn NVDA".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(100.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(450.0),
            current_mtm_reporting: Some(45_000.0),
            account_scope: Some("Account-A".to_string()),
            owner_scope: Some("Owner-A".to_string()),
            binding_constraints: vec![],
            account_lots: Vec::new(),
        },
    );
    acct_quotes.insert(
        "JNJ".to_string(),
        ExecutablePositionQuote {
            ticker: "JNJ".to_string(),
            instrument_name: "Syn JNJ".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(100.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(300.0),
            current_mtm_reporting: Some(30_000.0),
            account_scope: Some("Account-B".to_string()),
            owner_scope: Some("Owner-B".to_string()),
            binding_constraints: vec![],
            account_lots: Vec::new(),
        },
    );
    acct_quotes.insert(
        "TLT".to_string(),
        ExecutablePositionQuote {
            ticker: "TLT".to_string(),
            instrument_name: "Syn TLT".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(100.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(150.0),
            current_mtm_reporting: Some(15_000.0),
            account_scope: Some("Account-B".to_string()),
            owner_scope: Some("Owner-B".to_string()),
            binding_constraints: vec![],
            account_lots: Vec::new(),
        },
    );
    acct_quotes.insert(
        "GLD".to_string(),
        ExecutablePositionQuote {
            ticker: "GLD".to_string(),
            instrument_name: "Syn GLD".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(100.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(50.0),
            current_mtm_reporting: Some(5_000.0),
            account_scope: Some("Account-B".to_string()),
            owner_scope: Some("Owner-B".to_string()),
            binding_constraints: vec![],
            account_lots: Vec::new(),
        },
    );
    let acct_exec = ExecutablePlanInput {
        reporting_currency: "USD".to_string(),
        current_nav_reporting: 100_000.0,
        usd_to_reporting_rate: Some(1.0),
        rounding_mode: ShareRoundingMode::Integer,
        min_trade_amount_reporting: 10.0,
        quotes: acct_quotes,
        household_notes: vec![],
        account_cash_seeds: vec![
            AccountCashSeed {
                account: "Account-A".to_string(),
                owner: Some("Owner-A".to_string()),
                currency: "USD".to_string(),
                available_cash_reporting: 5_000.0,
            },
            AccountCashSeed {
                account: "Account-B".to_string(),
                owner: Some("Owner-B".to_string()),
                currency: "USD".to_string(),
                available_cash_reporting: 0.0,
            },
        ],
        available_cash_only: false,
        owner_isolation: false,
        proxy_mappings: vec![],
        is_hypothetical_weights: false,
        has_declared_nav: true,
    };
    let acct_resp = optimize_portfolio_math_extended(
        &OptimizePortfolioInput {
            portfolio_name: "CrossAccountFunding",
            as_of: "2026-12-07",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: Some(100_000.0),
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.50),
            min_weight: Some(0.0),
            max_gross_exposure: None,
            max_turnover: Some(0.25),
            min_position_weight: 0.0,
            transaction_cost_bps: 10.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        },
        &[],
        Some(&acct_exec),
    )
    .unwrap();
    assert!(acct_resp.feasible, "Continuous target is valid");
    let plan = acct_resp.executable_plan.as_ref().unwrap();
    // Account-B has $0 starting cash and buys defensive TLT/GLD/JNJ -> cannot cross-net from Account-A!
    assert_eq!(plan.rounded_feasible, Some(false));
    assert_eq!(
        acct_resp.feasibility_status.as_deref(),
        Some("rounded_plan_infeasible")
    );
    assert_eq!(acct_resp.trade_ready, Some(false));
    assert!(plan
        .account_funding_checks
        .iter()
        .any(|c| c.account == "Account-B" && !c.funding_ok));

    // 6. Japanese mutual fund unit_multiplier=0.0001 (quoted per 10,000 units) prices exact units!
    let mut jp_quotes = IndexMap::new();
    jp_quotes.insert(
        "NVDA".to_string(),
        ExecutablePositionQuote {
            ticker: "NVDA".to_string(),
            instrument_name: "Syn JP Mutual Fund".to_string(),
            currency: "JPY".to_string(),
            mark_price_local: Some(25_000.0), // 25,000 JPY per 10,000 units = 2.5 JPY/unit
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 0.0001,
            current_shares: Some(180_000.0), // 180,000 * 2.5 = 450,000 JPY
            current_mtm_reporting: Some(450_000.0),
            account_scope: Some("JP-NISA".to_string()),
            owner_scope: Some("Personal".to_string()),
            binding_constraints: vec![],
            account_lots: Vec::new(),
        },
    );
    let jp_exec = ExecutablePlanInput {
        reporting_currency: "JPY".to_string(),
        current_nav_reporting: 1_000_000.0,
        usd_to_reporting_rate: Some(150.0),
        rounding_mode: ShareRoundingMode::Integer,
        min_trade_amount_reporting: 100.0,
        quotes: jp_quotes,
        household_notes: vec![],
        account_cash_seeds: vec![],
        available_cash_only: false,
        owner_isolation: false,
        proxy_mappings: vec![],
        is_hypothetical_weights: false,
        has_declared_nav: true,
    };
    let jp_resp = optimize_portfolio_math_extended(
        &OptimizePortfolioInput {
            portfolio_name: "JP Unit Mult",
            as_of: "2026-12-07",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: Some(1_000_000.0),
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.50),
            min_weight: Some(0.0),
            max_gross_exposure: None,
            max_turnover: Some(0.10),
            min_position_weight: 0.0,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        },
        &[],
        Some(&jp_exec),
    )
    .unwrap();
    let jp_row = jp_resp
        .executable_plan
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .find(|r| r.ticker == "NVDA")
        .unwrap();
    // Target MTM ~350,000 JPY / 2.5 JPY per unit = ~140,000 units (NOT 0.0014 units!)
    let ts = jp_row.target_shares_exact.unwrap();
    assert!(
        ts > 100_000.0 && ts < 200_000.0,
        "Expected ~140k fund units, got {ts}"
    );

    // 7. Randomized small books (25 seeds) independently verified against hard limits
    let mut rng = StdRng::seed_from_u64(20261213);
    for trial in 0..25 {
        let mut raw = [0.0_f64; 5];
        let mut s = 0.0;
        for v in &mut raw {
            *v = rng.gen_range(0.02..1.0);
            s += *v;
        }
        let mut rand_book = IndexMap::new();
        for (tk, v) in tickers.iter().zip(raw.iter()) {
            rand_book.insert(tk.clone(), *v / s);
        }
        let cap = rng.gen_range(0.22..0.55);
        let to_cap = rng.gen_range(0.03..0.25);
        let d_down: f64 = rand_book.values().map(|&w| (w - cap).max(0.0)).sum();

        let r = optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "RandTrial",
            as_of: "2026-12-07",
            current_holdings: &rand_book,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal: OptimizationGoal::StressHardened,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(cap),
            min_weight: Some(0.0),
            max_gross_exposure: None,
            max_turnover: Some(to_cap),
            min_position_weight: 0.005,
            transaction_cost_bps: 10.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        })
        .unwrap();

        let actual_to: f64 = 0.5
            * tickers
                .iter()
                .map(|t| {
                    let w0 = rand_book.get(t).copied().unwrap_or(0.0);
                    let w1 = r.optimized.holdings.get(t).copied().unwrap_or(0.0);
                    (w1 - w0).abs()
                })
                .sum::<f64>();
        let max_achieved_w = r
            .optimized
            .holdings
            .values()
            .copied()
            .fold(0.0_f64, f64::max);
        let sum_achieved_w: f64 = r.optimized.holdings.values().sum();

        if d_down > to_cap + TOL_TURNOVER {
            assert!(
                !r.feasible,
                "Trial {trial}: min_to={d_down:.6} > cap={to_cap:.6} MUST be infeasible"
            );
        } else {
            assert!(
                r.feasible,
                "Trial {trial}: min_to={d_down:.6} <= cap={to_cap:.6} MUST be feasible"
            );
            assert!(
                actual_to <= to_cap + TOL_TURNOVER,
                "Trial {trial}: actual_to={actual_to:.10} > cap={to_cap:.10}"
            );
            assert!(
                max_achieved_w <= cap + TOL_BOX,
                "Trial {trial}: max_w={max_achieved_w:.8} > cap={cap:.8}"
            );
            assert!(
                (sum_achieved_w - 1.0).abs() <= TOL_NET_SUM,
                "Trial {trial}: net={sum_achieved_w:.8}"
            );
        }
    }

    // 8. Revalidate saved legacy false-feasible optimization run
    let mut stale = co.clone();
    stale.feasible = true;
    stale.effective_constraints = Some(OptimizerConstraintSummary {
        max_turnover: Some(0.10),
        max_weight: Some(0.40),
        net_exposure_target: 1.0,
        ..Default::default()
    });
    stale.optimized.holdings.clear();
    stale.optimized.holdings.insert("NVDA".to_string(), 0.40);
    stale.optimized.holdings.insert("CASH".to_string(), 0.60);
    // Turnover from 100% CASH is 40% > 10% saved cap!
    assert!(!revalidate_saved_optimization(&mut stale));
    assert!(!stale.feasible);
    assert_eq!(stale.trade_ready, Some(false));
}

#[test]
fn public_five_ticker_matrix_pinned_targets_conflicts_and_integer_rounding_gates() {
    // Independent arithmetic helpers (outside production validator)
    let indep_turnover = |w0: &IndexMap<String, f64>, w1: &IndexMap<String, f64>| -> f64 {
        let mut all_keys: Vec<&String> = w0.keys().chain(w1.keys()).collect();
        all_keys.sort();
        all_keys.dedup();
        0.5 * all_keys
            .iter()
            .map(|k| {
                let a = w0.get(*k).copied().unwrap_or(0.0);
                let b = w1.get(*k).copied().unwrap_or(0.0);
                (b - a).abs()
            })
            .sum::<f64>()
    };

    let factors = vec![
        "SPY".to_string(),
        "XLK".to_string(),
        "TLT".to_string(),
        "GLD".to_string(),
    ];
    let cov_1w = CovarianceMatrix {
        factors: factors.clone(),
        data: vec![
            vec![0.00042, 0.00044, -0.00009, 0.0],
            vec![0.00044, 0.00072, 0.0, 0.0],
            vec![-0.00009, 0.0, 0.00024, 0.0],
            vec![0.0, 0.0, 0.0, 0.00028],
        ],
    };
    let mut loadings = IndexMap::new();
    loadings.insert("XLK".to_string(), 1.10);
    let basis = RelativeBasis {
        market: "SPY".to_string(),
        loadings,
    };

    let tickers: Vec<String> = ["AAPL", "MSFT", "GOOG", "AMZN", "NVDA"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let betas_rel = BetaMatrix {
        tickers: tickers.clone(),
        factors: factors.clone(),
        rows: vec![
            vec![1.20, 0.55, -0.10, 0.00],  // AAPL
            vec![1.05, 0.45, -0.05, 0.00],  // MSFT
            vec![0.95, 0.30, 0.05, 0.05],   // GOOG
            vec![0.85, 0.20, 0.12, 0.10],   // AMZN
            vec![1.65, 1.05, -0.22, -0.05], // NVDA
        ],
    };

    let mut stats = IndexMap::new();
    for (tk, iv) in [
        ("AAPL", 0.032),
        ("MSFT", 0.025),
        ("GOOG", 0.022),
        ("AMZN", 0.020),
        ("NVDA", 0.055),
    ] {
        stats.insert(
            tk.to_string(),
            TickerRegressionStats {
                r2: 0.72,
                r2_adj: Some(0.70),
                n_obs: 156,
                p_eff: Some(3.0),
                idio_vol_weekly: iv,
                beta_se: None,
            },
        );
    }

    let mut current = IndexMap::new();
    current.insert("AAPL".to_string(), 0.36);
    current.insert("MSFT".to_string(), 0.26);
    current.insert("GOOG".to_string(), 0.18);
    current.insert("AMZN".to_string(), 0.12);
    current.insert("NVDA".to_string(), 0.08);

    let scenarios = vec![
        OptimizerScenarioInput {
            key: "tech_selloff".to_string(),
            name: "Tech Selloff".to_string(),
            shocks_abs: IndexMap::from([
                ("SPY".to_string(), -0.14),
                ("XLK".to_string(), -0.24),
                ("TLT".to_string(), 0.05),
                ("GLD".to_string(), 0.03),
            ]),
            is_custom: false,
            include_in_objective: true,
            include_in_comparison: true,
        },
        OptimizerScenarioInput {
            key: "rates_shock".to_string(),
            name: "Rates Shock".to_string(),
            shocks_abs: IndexMap::from([
                ("SPY".to_string(), -0.09),
                ("XLK".to_string(), -0.13),
                ("TLT".to_string(), -0.11),
                ("GLD".to_string(), -0.02),
            ]),
            is_custom: false,
            include_in_objective: true,
            include_in_comparison: true,
        },
    ];

    let empty_fb = IndexMap::new();
    let empty_tb = IndexMap::new();
    let empty_cands: HashSet<String> = HashSet::new();

    let run_case = |goal: OptimizationGoal,
                    max_w: f64,
                    max_to: f64,
                    min_pos: f64,
                    tb: &IndexMap<String, OptimizerBound>,
                    locked: &[String],
                    excluded: &[String],
                    frontier: bool| {
        optimize_portfolio_math(&OptimizePortfolioInput {
            portfolio_name: "PublicFive",
            as_of: "2026-12-11",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &empty_cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: None,
            scenarios: &scenarios,
            goal,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(max_w),
            min_weight: None,
            max_gross_exposure: None,
            max_turnover: Some(max_to),
            min_position_weight: min_pos,
            transaction_cost_bps: 0.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: tb,
            locked_tickers: locked,
            excluded_tickers: excluded,
            max_stress_loss: None,
            views: &[],
            include_frontier: frontier,
        })
        .unwrap()
    };

    // Case 1: 25% cap / 10% turnover -> proven infeasible, min 12%, gap 2 pp, frontier Current marked reference
    let c1 = run_case(
        OptimizationGoal::MinVolatility,
        0.25,
        0.10,
        0.005,
        &empty_tb,
        &[],
        &[],
        true,
    );
    assert!(!c1.feasible);
    assert_eq!(c1.trade_ready, Some(false));
    assert_eq!(c1.feasibility_status.as_deref(), Some("proven_infeasible"));
    assert_ne!(c1.solver_status, "optimal");
    assert!((c1.min_required_turnover.unwrap() - 0.12).abs() < 1e-9);
    assert_eq!(c1.frontier[0].label, "Current (reference)");
    assert!(!c1.frontier[0].eligible);
    assert_ne!(c1.frontier.last().unwrap().label, "Optimal");
    assert!(!c1.frontier.last().unwrap().eligible);

    // Case 2: 25% cap / 12% turnover -> exact feasible boundary at 12% within 1e-8 (unpinned)
    for goal in [
        OptimizationGoal::MinVolatility,
        OptimizationGoal::StressHardened,
    ] {
        let c2 = run_case(goal, 0.25, 0.12, 0.0, &empty_tb, &[], &[], false);
        assert!(c2.feasible, "25%/12% {goal:?} must be feasible");
        assert_eq!(c2.trade_ready, Some(true));
        let to = indep_turnover(&current, &c2.optimized.holdings);
        assert!(
            (to - 0.12).abs() <= 1e-8,
            "25%/12% {goal:?} independent turnover {to:.12} != 0.12"
        );
        assert!(
            (to - c2.turnover_one_way).abs() <= 1e-10,
            "reported turnover {} must match public holdings turnover {}",
            c2.turnover_one_way,
            to
        );
        for (&_, &w) in &c2.optimized.holdings {
            assert!(w <= 0.25 + TOL_BOX);
            assert!(w >= -TOL_BOX);
        }
        let net: f64 = c2.optimized.holdings.values().sum();
        assert!((net - 1.0).abs() <= TOL_NET_SUM);
    }

    // Case 3: 40% cap / 0% turnover -> original weights unchanged
    let c3 = run_case(
        OptimizationGoal::MinVolatility,
        0.40,
        0.0,
        0.005,
        &empty_tb,
        &[],
        &[],
        false,
    );
    assert!(c3.feasible);
    assert_eq!(c3.trade_ready, Some(true));
    let to3 = indep_turnover(&current, &c3.optimized.holdings);
    assert!(
        to3 <= 1e-8,
        "0% turnover cap must keep weights unchanged, got {to3}"
    );
    for (tk, &w0) in &current {
        let w1 = c3.optimized.holdings.get(tk).copied().unwrap_or(0.0);
        assert!((w1 - w0).abs() <= 1e-8, "{tk} moved from {w0} to {w1}");
    }

    // Case 4: 40% cap / 10% turnover (MinVolatility) -> <= 10% AND strictly improves volatility!
    let c4 = run_case(
        OptimizationGoal::MinVolatility,
        0.40,
        0.10,
        0.005,
        &empty_tb,
        &[],
        &[],
        false,
    );
    assert!(c4.feasible);
    assert_eq!(c4.trade_ready, Some(true));
    let to4 = indep_turnover(&current, &c4.optimized.holdings);
    assert!(to4 <= 0.10 + 1e-8, "40%/10% min_vol to={to4}");
    assert!(
        c4.optimized.annualized_vol < c4.current.annualized_vol - 1e-4,
        "MinVolatility must improve objective: opt={} vs cur={}",
        c4.optimized.annualized_vol,
        c4.current.annualized_vol
    );

    // Case 5: 40% cap / 10% turnover (StressHardened, min_position_weight=0) -> <= 10%
    let c5 = run_case(
        OptimizationGoal::StressHardened,
        0.40,
        0.10,
        0.0,
        &empty_tb,
        &[],
        &[],
        false,
    );
    assert!(c5.feasible);
    assert_eq!(c5.trade_ready, Some(true));
    let to5 = indep_turnover(&current, &c5.optimized.holdings);
    assert!(to5 <= 0.10 + 1e-8, "40%/10% stress_hardened to={to5}");
    assert!(c5.optimized.worst_stress_pnl >= c5.current.worst_stress_pnl - 1e-6);

    // Case 6: Deterministic pinned ticker_bounds witness at 10% (infeasible) vs 12% (feasible)
    let mut pinned = IndexMap::new();
    for (tk, tgt) in [
        ("AAPL", 0.25),
        ("MSFT", 0.25),
        ("GOOG", 0.20),
        ("AMZN", 0.17),
        ("NVDA", 0.13),
    ] {
        pinned.insert(
            tk.to_string(),
            OptimizerBound {
                min: None,
                max: None,
                target: Some(tgt),
            },
        );
    }
    let p10 = run_case(
        OptimizationGoal::MinVolatility,
        0.25,
        0.10,
        0.0,
        &pinned,
        &[],
        &[],
        false,
    );
    assert!(
        !p10.feasible,
        "Pinned witness at 10% cap MUST be infeasible"
    );
    assert_eq!(p10.feasibility_status.as_deref(), Some("proven_infeasible"));
    assert!((p10.min_required_turnover.unwrap() - 0.12).abs() < 1e-9);

    let p12 = run_case(
        OptimizationGoal::MinVolatility,
        0.25,
        0.12,
        0.0,
        &pinned,
        &[],
        &[],
        false,
    );
    assert!(p12.feasible, "Pinned witness at 12% cap MUST be feasible");
    assert_eq!(p12.trade_ready, Some(true));
    let p12_to = indep_turnover(&current, &p12.optimized.holdings);
    assert!((p12_to - 0.12).abs() <= 1e-8);
    assert!((p12.optimized.holdings["AAPL"] - 0.25).abs() <= 1e-8);
    assert!((p12.optimized.holdings["NVDA"] - 0.13).abs() <= 1e-8);

    // Case 7: Conflicting locked / excluded vs ticker_bounds must be detected as proven_infeasible
    let mut conflict_tb = IndexMap::new();
    conflict_tb.insert(
        "AAPL".to_string(),
        OptimizerBound {
            min: None,
            max: Some(0.25),
            target: None,
        },
    );
    let lock_conflict = run_case(
        OptimizationGoal::MinVolatility,
        0.40,
        0.20,
        0.0,
        &conflict_tb,
        &["AAPL".to_string()],
        &[],
        false,
    );
    assert!(
        !lock_conflict.feasible,
        "Locked AAPL@36% + ticker_bounds max 25% must be proven infeasible"
    );
    assert_eq!(
        lock_conflict.feasibility_status.as_deref(),
        Some("proven_infeasible")
    );

    let mut excl_tb = IndexMap::new();
    excl_tb.insert(
        "AAPL".to_string(),
        OptimizerBound {
            min: Some(0.10),
            max: None,
            target: None,
        },
    );
    let excl_conflict = run_case(
        OptimizationGoal::MinVolatility,
        0.40,
        0.50,
        0.0,
        &excl_tb,
        &[],
        &["AAPL".to_string()],
        false,
    );
    assert!(
        !excl_conflict.feasible,
        "Excluded AAPL + ticker_bounds min 10% must be proven infeasible"
    );
    assert_eq!(
        excl_conflict.feasibility_status.as_deref(),
        Some("proven_infeasible")
    );

    // Case 8: Exact 2-asset integer share rounding:
    //  (a) 10 sh @ 60 (600) + 10 sh @ 40 (400), NAV=1000, max_w=50%, max_to=10%, 0 fee:
    //      Continuous 50/50 is valid, integer plan MUST be blocked (selling >= 120 breaks 10% cap).
    //  (b) Positive control: 6 sh @ 100 (600) + 8 sh @ 50 (400), NAV=1000, max_w=50%, max_to=10%:
    //      Continuous AND integer plan valid, ending with 5 and 10 shares respectively.
    let t2 = vec!["AAPL".to_string(), "MSFT".to_string()];
    let mut h2 = IndexMap::new();
    h2.insert("AAPL".to_string(), 0.60);
    h2.insert("MSFT".to_string(), 0.40);

    let run_two_asset_int =
        |sh_a: f64, px_a: f64, sh_b: f64, px_b: f64, missing_px: bool, missing_fx: bool| {
            let mut quotes = IndexMap::new();
            quotes.insert(
                "AAPL".to_string(),
                ExecutablePositionQuote {
                    ticker: "AAPL".to_string(),
                    instrument_name: "Apple".to_string(),
                    currency: if missing_fx { "JPY" } else { "USD" }.to_string(),
                    mark_price_local: if missing_px { None } else { Some(px_a) },
                    fx_rate_to_reporting: if missing_fx { None } else { Some(1.0) },
                    unit_multiplier: 1.0,
                    current_shares: Some(sh_a),
                    current_mtm_reporting: Some(sh_a * px_a),
                    account_scope: Some("Main".to_string()),
                    owner_scope: Some("Personal".to_string()),
                    binding_constraints: Vec::new(),
                    account_lots: Vec::new(),
                },
            );
            quotes.insert(
                "MSFT".to_string(),
                ExecutablePositionQuote {
                    ticker: "MSFT".to_string(),
                    instrument_name: "Microsoft".to_string(),
                    currency: "USD".to_string(),
                    mark_price_local: Some(px_b),
                    fx_rate_to_reporting: Some(1.0),
                    unit_multiplier: 1.0,
                    current_shares: Some(sh_b),
                    current_mtm_reporting: Some(sh_b * px_b),
                    account_scope: Some("Main".to_string()),
                    owner_scope: Some("Personal".to_string()),
                    binding_constraints: Vec::new(),
                    account_lots: Vec::new(),
                },
            );
            let exec_in = ExecutablePlanInput {
                reporting_currency: "USD".to_string(),
                current_nav_reporting: 1000.0,
                usd_to_reporting_rate: Some(1.0),
                rounding_mode: ShareRoundingMode::Integer,
                min_trade_amount_reporting: 0.0,
                quotes,
                household_notes: Vec::new(),
                account_cash_seeds: vec![AccountCashSeed {
                    account: "Main".to_string(),
                    owner: Some("Personal".to_string()),
                    currency: "USD".to_string(),
                    available_cash_reporting: 0.0,
                }],
                available_cash_only: false,
                owner_isolation: false,
                proxy_mappings: Vec::new(),
                is_hypothetical_weights: false,
                has_declared_nav: true,
            };
            optimize_portfolio_math_extended(
                &OptimizePortfolioInput {
                    portfolio_name: "TwoAssetInt",
                    as_of: "2026-12-11",
                    current_holdings: &h2,
                    universe_tickers: &t2,
                    candidate_tickers: &empty_cands,
                    betas_rel: &betas_rel,
                    basis: &basis,
                    cov_1w_abs: &cov_1w,
                    stats: &stats,
                    benchmark_ticker: None,
                    benchmark_betas_rel: None,
                    benchmark_idio_weekly: None,
                    portfolio_nav: Some(1000.0),
                    scenarios: &scenarios,
                    goal: OptimizationGoal::MinVolatility,
                    book_mode: OptimizationBookMode::LongOnly,
                    max_weight: Some(0.50),
                    min_weight: Some(0.0),
                    max_gross_exposure: None,
                    max_turnover: Some(0.10),
                    min_position_weight: 0.0,
                    transaction_cost_bps: 0.0,
                    risk_aversion: None,
                    factor_bounds: &empty_fb,
                    ticker_bounds: &empty_tb,
                    locked_tickers: &[],
                    excluded_tickers: &[],
                    max_stress_loss: None,
                    views: &[],
                    include_frontier: false,
                },
                &[],
                Some(&exec_in),
            )
            .unwrap()
        };

    // 8a. 10@60 + 10@40: continuous 50/50 valid, integer plan BLOCKED
    let int_blocked = run_two_asset_int(10.0, 60.0, 10.0, 40.0, false, false);
    assert!(
        int_blocked.feasible,
        "10@60 + 10@40 continuous 50/50 target MUST be feasible"
    );
    assert_eq!(int_blocked.is_relaxed_illustration, Some(false));
    assert!(
        (int_blocked.turnover_one_way - 0.10).abs() <= 1e-8,
        "Continuous turnover must be 10%, got {}",
        int_blocked.turnover_one_way
    );
    assert_eq!(
        int_blocked.trade_ready,
        Some(false),
        "10@60 + 10@40 integer plan MUST be blocked (needs >=120 sell > 10% cap)"
    );
    assert_eq!(
        int_blocked.feasibility_status.as_deref(),
        Some("rounded_plan_infeasible")
    );
    let blk_plan = int_blocked.executable_plan.as_ref().unwrap();
    assert_eq!(blk_plan.rounded_feasible, Some(false));
    assert!(
        !blk_plan.rounding_diagnostics.is_empty(),
        "Blocked integer plan must explain rounding/turnover failure"
    );

    // 8b. Positive control: 6@100 + 8@50 -> valid integer plan ending at 5 and 10 shares
    let int_ok = run_two_asset_int(6.0, 100.0, 8.0, 50.0, false, false);
    assert!(int_ok.feasible);
    assert_eq!(int_ok.trade_ready, Some(true));
    assert_eq!(
        int_ok.feasibility_status.as_deref(),
        Some("validated_feasible")
    );
    let ok_plan = int_ok.executable_plan.as_ref().unwrap();
    assert_eq!(ok_plan.rounded_feasible, Some(true));
    assert!(ok_plan.residual_cash_reporting.abs() < 1e-6);
    assert!((ok_plan.rounded_turnover_one_way.unwrap() - 0.10).abs() <= 1e-8);
    let aapl_row = ok_plan.rows.iter().find(|r| r.ticker == "AAPL").unwrap();
    let msft_row = ok_plan.rows.iter().find(|r| r.ticker == "MSFT").unwrap();
    assert_eq!(aapl_row.target_shares_rounded, Some(5.0));
    assert_eq!(msft_row.target_shares_rounded, Some(10.0));

    // 8c. Missing mark price blocks execution
    let miss_px = run_two_asset_int(6.0, 100.0, 8.0, 50.0, true, false);
    assert!(miss_px.feasible);
    assert_eq!(miss_px.trade_ready, Some(false));
    assert_eq!(
        miss_px.executable_plan.as_ref().unwrap().rounded_feasible,
        Some(false)
    );

    // 8d. Missing required FX blocks execution
    let miss_fx = run_two_asset_int(6.0, 100.0, 8.0, 50.0, false, true);
    assert!(miss_fx.feasible);
    assert_eq!(miss_fx.trade_ready, Some(false));
    assert_eq!(
        miss_fx.executable_plan.as_ref().unwrap().rounded_feasible,
        Some(false)
    );
}

#[test]
fn phase73_blocker_a_multi_account_order_allocation_eth_ethx_proxy_and_ceil_turnover() {
    // 1. Ceiling turnover rounding: 11.9925% MUST suggest 12.00%, never 11.99%.
    assert!((ceil_pct_2dp(0.119925) - 12.00).abs() < 1e-12);
    assert!((ceil_pct_2dp(0.12) - 12.00).abs() < 1e-12);
    assert!((ceil_pct_2dp(0.120001) - 12.01).abs() < 1e-12);

    // 2. Multi-account 425-unit sell (208 + 107 + 110) must NEVER assign a 260-unit sell to Account-1.
    let (_tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    let mut current = IndexMap::new();
    current.insert("NVDA".to_string(), 0.55);
    current.insert("JNJ".to_string(), 0.25);
    current.insert("TLT".to_string(), 0.20);
    let tickers = vec!["NVDA".to_string(), "JNJ".to_string(), "TLT".to_string()];
    let cands = HashSet::new();
    let empty_fb = IndexMap::new();
    let empty_tb = IndexMap::new();

    // NAV = $77,272.73 -> NVDA = 425 shares @ $100 ($42,500 = 55%) across 3 accounts (208, 107, 110).
    let nav = 42_500.0 / 0.55;
    let mut quotes = IndexMap::new();
    quotes.insert(
        "NVDA".to_string(),
        ExecutablePositionQuote {
            ticker: "NVDA".to_string(),
            instrument_name: "NVIDIA Corp".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(100.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some(425.0),
            current_mtm_reporting: Some(42_500.0),
            account_scope: Some("Acct-1".to_string()),
            owner_scope: Some("Personal".to_string()),
            binding_constraints: Vec::new(),
            account_lots: vec![
                AccountLotQuote {
                    account: "Acct-1".to_string(),
                    owner: Some("Personal".to_string()),
                    tax_wrapper: Some("Taxable".to_string()),
                    instrument_id: Some("eq_nvda".to_string()),
                    actual_ticker: "NVDA".to_string(),
                    instrument_name: "NVIDIA Corp".to_string(),
                    currency: "USD".to_string(),
                    mark_price_local: Some(100.0),
                    fx_rate_to_reporting: Some(1.0),
                    unit_multiplier: 1.0,
                    current_shares: Some(208.0),
                    current_mtm_reporting: 20_800.0,
                    locked: false,
                    is_proxy_mapped: false,
                    proxy_weight: 1.0,
                },
                AccountLotQuote {
                    account: "Acct-2".to_string(),
                    owner: Some("Personal".to_string()),
                    tax_wrapper: Some("Taxable".to_string()),
                    instrument_id: Some("eq_nvda".to_string()),
                    actual_ticker: "NVDA".to_string(),
                    instrument_name: "NVIDIA Corp".to_string(),
                    currency: "USD".to_string(),
                    mark_price_local: Some(100.0),
                    fx_rate_to_reporting: Some(1.0),
                    unit_multiplier: 1.0,
                    current_shares: Some(107.0),
                    current_mtm_reporting: 10_700.0,
                    locked: false,
                    is_proxy_mapped: false,
                    proxy_weight: 1.0,
                },
                AccountLotQuote {
                    account: "Acct-3".to_string(),
                    owner: Some("Personal".to_string()),
                    tax_wrapper: Some("Taxable".to_string()),
                    instrument_id: Some("eq_nvda".to_string()),
                    actual_ticker: "NVDA".to_string(),
                    instrument_name: "NVIDIA Corp".to_string(),
                    currency: "USD".to_string(),
                    mark_price_local: Some(100.0),
                    fx_rate_to_reporting: Some(1.0),
                    unit_multiplier: 1.0,
                    current_shares: Some(110.0),
                    current_mtm_reporting: 11_000.0,
                    locked: false,
                    is_proxy_mapped: false,
                    proxy_weight: 1.0,
                },
            ],
        },
    );
    // Distinct instruments ETH-USD + ETHX-USD sharing a single risk sleeve (`JNJ` in synthetic model)
    // must never be pooled into one token quantity or price!
    quotes.insert(
        "JNJ".to_string(),
        ExecutablePositionQuote {
            ticker: "JNJ".to_string(),
            instrument_name: "ETH Exposure Sleeve".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(3000.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: None,
            current_mtm_reporting: Some(nav * 0.25),
            account_scope: None,
            owner_scope: None,
            binding_constraints: Vec::new(),
            account_lots: vec![
                AccountLotQuote {
                    account: "Exchange".to_string(),
                    owner: Some("Personal".to_string()),
                    tax_wrapper: Some("Taxable".to_string()),
                    instrument_id: Some("crypto_eth".to_string()),
                    actual_ticker: "ETH-USD".to_string(),
                    instrument_name: "Ethereum".to_string(),
                    currency: "USD".to_string(),
                    mark_price_local: Some(3000.0),
                    fx_rate_to_reporting: Some(1.0),
                    unit_multiplier: 1.0,
                    current_shares: Some((nav * 0.15) / 3000.0),
                    current_mtm_reporting: nav * 0.15,
                    locked: false,
                    is_proxy_mapped: false,
                    proxy_weight: 1.0,
                },
                AccountLotQuote {
                    account: "Cold Wallet".to_string(),
                    owner: Some("Personal".to_string()),
                    tax_wrapper: Some("Taxable".to_string()),
                    instrument_id: Some("crypto_stader_ethx".to_string()),
                    actual_ticker: "ETHX-USD".to_string(),
                    instrument_name: "Stader ETHx".to_string(),
                    currency: "USD".to_string(),
                    mark_price_local: Some(3180.0),
                    fx_rate_to_reporting: Some(1.0),
                    unit_multiplier: 1.0,
                    current_shares: Some((nav * 0.10) / 3180.0),
                    current_mtm_reporting: nav * 0.10,
                    locked: false,
                    is_proxy_mapped: true,
                    proxy_weight: 1.0,
                },
            ],
        },
    );
    quotes.insert(
        "TLT".to_string(),
        ExecutablePositionQuote {
            ticker: "TLT".to_string(),
            instrument_name: "20+ Yr Treasury ETF".to_string(),
            currency: "USD".to_string(),
            mark_price_local: Some(100.0),
            fx_rate_to_reporting: Some(1.0),
            unit_multiplier: 1.0,
            current_shares: Some((nav * 0.20) / 100.0),
            current_mtm_reporting: Some(nav * 0.20),
            account_scope: Some("Acct-1".to_string()),
            owner_scope: Some("Personal".to_string()),
            binding_constraints: Vec::new(),
            account_lots: Vec::new(),
        },
    );

    let exec_in = ExecutablePlanInput {
        reporting_currency: "USD".to_string(),
        current_nav_reporting: nav,
        usd_to_reporting_rate: Some(1.0),
        rounding_mode: ShareRoundingMode::Integer,
        min_trade_amount_reporting: 10.0,
        quotes,
        household_notes: Vec::new(),
        account_cash_seeds: vec![
            AccountCashSeed {
                account: "Acct-1".to_string(),
                owner: Some("Personal".to_string()),
                currency: "USD".to_string(),
                available_cash_reporting: 25_000.0,
            },
            AccountCashSeed {
                account: "Acct-2".to_string(),
                owner: Some("Personal".to_string()),
                currency: "USD".to_string(),
                available_cash_reporting: 0.0,
            },
            AccountCashSeed {
                account: "Acct-3".to_string(),
                owner: Some("Personal".to_string()),
                currency: "USD".to_string(),
                available_cash_reporting: 0.0,
            },
            AccountCashSeed {
                account: "Exchange".to_string(),
                owner: Some("Personal".to_string()),
                currency: "USD".to_string(),
                available_cash_reporting: 25_000.0,
            },
            AccountCashSeed {
                account: "Cold Wallet".to_string(),
                owner: Some("Personal".to_string()),
                currency: "USD".to_string(),
                available_cash_reporting: 0.0,
            },
        ],
        available_cash_only: false,
        owner_isolation: false,
        proxy_mappings: Vec::new(),
        is_hypothetical_weights: false,
        has_declared_nav: true,
    };
    let mut resp = optimize_portfolio_math_extended(
        &OptimizePortfolioInput {
            portfolio_name: "MultiAcctBlockerA",
            as_of: "2026-12-13",
            current_holdings: &current,
            universe_tickers: &tickers,
            candidate_tickers: &cands,
            betas_rel: &betas_rel,
            basis: &basis,
            cov_1w_abs: &cov_1w,
            stats: &stats,
            benchmark_ticker: None,
            benchmark_betas_rel: None,
            benchmark_idio_weekly: None,
            portfolio_nav: Some(nav),
            scenarios: &scenarios,
            goal: OptimizationGoal::MinVolatility,
            book_mode: OptimizationBookMode::LongOnly,
            max_weight: Some(0.50),
            min_weight: Some(0.0),
            max_gross_exposure: None,
            max_turnover: Some(0.30),
            min_position_weight: 0.0,
            transaction_cost_bps: 10.0,
            risk_aversion: None,
            factor_bounds: &empty_fb,
            ticker_bounds: &empty_tb,
            locked_tickers: &[],
            excluded_tickers: &[],
            max_stress_loss: None,
            views: &[],
            include_frontier: false,
        },
        &[],
        Some(&exec_in),
    )
    .unwrap();
    let plan = resp.executable_plan.as_ref().unwrap();
    let nvda_rows: Vec<_> = plan.rows.iter().filter(|r| r.ticker == "NVDA").collect();
    assert_eq!(
        nvda_rows.len(),
        3,
        "NVDA must emit one row per actual account"
    );
    for r in &nvda_rows {
        let avail = r.available_shares_in_account.unwrap();
        let tgt = r.target_shares_rounded.unwrap();
        let ds = r.delta_shares.unwrap();
        assert!(
            tgt >= -1e-6 && ds >= -(avail + 1e-6),
            "Account {:?} oversold: avail={avail}, delta={ds}, target={tgt}",
            r.account_scope
        );
    }
    // ETH-USD and ETHX-USD must appear as separate rows with distinct instrument IDs & prices!
    let eth_row = plan
        .rows
        .iter()
        .find(|r| r.instrument_id.as_deref() == Some("crypto_eth"))
        .expect("ETH-USD row missing");
    let ethx_row = plan
        .rows
        .iter()
        .find(|r| r.instrument_id.as_deref() == Some("crypto_stader_ethx"))
        .expect("ETHX-USD row missing");
    assert_eq!(eth_row.ticker, "ETH-USD");
    assert_eq!(ethx_row.ticker, "ETHX-USD");
    assert_eq!(ethx_row.is_proxy_mapped, Some(true));
    assert_ne!(eth_row.mark_price_local, ethx_row.mark_price_local);

    // Tamper one row to simulate the legacy bug (selling 260 from Acct-1 holding 208):
    // revalidate_saved_optimization MUST reject it!
    if let Some(p) = resp.executable_plan.as_mut() {
        if let Some(r) = p
            .rows
            .iter_mut()
            .find(|r| r.account_scope.as_deref() == Some("Acct-1") && r.ticker == "NVDA")
        {
            r.delta_shares = Some(-260.0);
            r.target_shares_rounded = Some(-52.0);
        }
    }
    assert!(
        !revalidate_saved_optimization(&mut resp),
        "Oversold account plan must fail server-side revalidation"
    );
    assert_eq!(resp.trade_ready, Some(false));
}

#[test]
fn phase73_blocker_d1_estimated_cost_usd_stays_in_usd_across_all_nine_currencies() {
    let (_tickers, betas_rel, basis, cov_1w, stats, scenarios) = synthetic_fixture();
    let mut current = IndexMap::new();
    current.insert("NVDA".to_string(), 0.60);
    current.insert("JNJ".to_string(), 0.25);
    current.insert("TLT".to_string(), 0.15);
    let tickers = vec!["NVDA".to_string(), "JNJ".to_string(), "TLT".to_string()];
    let cands = HashSet::new();
    let empty_fb = IndexMap::new();
    let empty_tb = IndexMap::new();

    let nav_usd = 200_000.0;
    let rates: [(&str, f64); 9] = [
        ("USD", 1.0),
        ("SGD", 1.2976),
        ("JPY", 161.55),
        ("HKD", 7.78),
        ("EUR", 0.92),
        ("GBP", 0.79),
        ("CAD", 1.41),
        ("AUD", 1.56),
        ("CHF", 0.89),
    ];
    let mut baseline_cost_usd: Option<f64> = None;
    for (ccy, usd_to_rep) in rates {
        let nav_rep = nav_usd * usd_to_rep;
        let exec_in = ExecutablePlanInput {
            reporting_currency: ccy.to_string(),
            current_nav_reporting: nav_rep,
            usd_to_reporting_rate: Some(usd_to_rep),
            rounding_mode: ShareRoundingMode::Fractional,
            min_trade_amount_reporting: 0.0,
            quotes: IndexMap::new(),
            household_notes: Vec::new(),
            account_cash_seeds: Vec::new(),
            available_cash_only: false,
            owner_isolation: false,
            proxy_mappings: Vec::new(),
            is_hypothetical_weights: true,
            has_declared_nav: true,
        };
        let resp = optimize_portfolio_math_extended(
            &OptimizePortfolioInput {
                portfolio_name: "NineCcyCostParity",
                as_of: "2026-12-13",
                current_holdings: &current,
                universe_tickers: &tickers,
                candidate_tickers: &cands,
                betas_rel: &betas_rel,
                basis: &basis,
                cov_1w_abs: &cov_1w,
                stats: &stats,
                benchmark_ticker: None,
                benchmark_betas_rel: None,
                benchmark_idio_weekly: None,
                portfolio_nav: Some(nav_rep),
                scenarios: &scenarios,
                goal: OptimizationGoal::MinVolatility,
                book_mode: OptimizationBookMode::LongOnly,
                max_weight: Some(0.45),
                min_weight: Some(0.0),
                max_gross_exposure: None,
                max_turnover: Some(0.25),
                min_position_weight: 0.0,
                transaction_cost_bps: 10.0,
                risk_aversion: None,
                factor_bounds: &empty_fb,
                ticker_bounds: &empty_tb,
                locked_tickers: &[],
                excluded_tickers: &[],
                max_stress_loss: None,
                views: &[],
                include_frontier: false,
            },
            &[],
            Some(&exec_in),
        )
        .unwrap();
        let c_usd = resp.estimated_cost_usd.expect("estimated_cost_usd present");
        let c_rep = resp
            .estimated_cost_reporting
            .expect("estimated_cost_reporting present");
        assert!(
            (c_rep - c_usd * usd_to_rep).abs() < 1e-6,
            "{ccy}: reporting cost {c_rep} != usd {c_usd} * {usd_to_rep}"
        );
        if let Some(base) = baseline_cost_usd {
            assert!(
                (c_usd - base).abs() < 1e-6,
                "{ccy}: estimated_cost_usd drifted ({c_usd} vs USD baseline {base})"
            );
        } else {
            baseline_cost_usd = Some(c_usd);
        }
        for row in &resp.trades {
            let d_usd = row.notional_delta_usd.unwrap();
            let d_rep = row.notional_delta_reporting.unwrap();
            assert!(
                (d_rep - d_usd * usd_to_rep).abs() < 1e-5,
                "{ccy} {}: notional_delta_reporting {d_rep} != usd {d_usd} * {usd_to_rep}",
                row.ticker
            );
        }
    }
}
