use super::*;

/// Build the full asset risk model from fitted relative-basis betas, shrunk factor covariance,
/// specific vols, benchmark betas, scenarios, and Black–Litterman views.
pub(super) fn build_risk_model(
    input: &OptimizePortfolioInput<'_>,
    w0: &DVector<f64>,
    risk_aversion: f64,
    warnings: &mut Vec<String>,
) -> Result<RiskModel> {
    let tickers = input.universe_tickers.to_vec();
    let n = tickers.len();
    if n == 0 {
        return Err(NamiError::Validation(
            "Optimizer requires at least one ticker.".to_string(),
        ));
    }

    let factors = input.betas_rel.factors.clone();
    let k = factors.len();
    let factor_idx: IndexMap<&str, usize> = factors
        .iter()
        .enumerate()
        .map(|(i, f)| (f.as_str(), i))
        .collect();

    let is_cash: Vec<bool> = tickers
        .iter()
        .map(|t| nami_core::portfolio::is_usd_cash_ticker(t))
        .collect();
    let mut b_rel = DMatrix::<f64>::zeros(k, n);
    let mut specific_var_ann = DVector::<f64>::zeros(n);

    for (j, ticker) in tickers.iter().enumerate() {
        if is_cash[j] {
            continue;
        }
        let Some(row_idx) = input.betas_rel.ticker_index(ticker) else {
            return Err(NamiError::Validation(format!(
                "Missing factor betas for ticker '{ticker}'."
            )));
        };
        for f in 0..k {
            let b = input.betas_rel.rows[row_idx][f];
            b_rel[(f, j)] = if b.is_finite() { b } else { 0.0 };
        }
        let idio_w = input
            .stats
            .get(ticker)
            .map(|s| s.idio_vol_weekly)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.025)
            .max(MIN_TICKER_IDIO_WEEKLY);
        specific_var_ann[j] = WEEKS_PER_YEAR * idio_w * idio_w;
    }

    // Build T^T so b_abs = T^T * b_rel (matches Book Profile `exposures_to_absolute`).
    let mut t_mat = DMatrix::<f64>::identity(k, k);
    if let Some(mkt_pos) = factors.iter().position(|f| f == &input.basis.market) {
        for (i, f) in factors.iter().enumerate() {
            if let Some(&b) = input.basis.loadings.get(f) {
                t_mat[(i, mkt_pos)] -= b;
            }
        }
    }
    let b_abs = t_mat.transpose() * &b_rel;

    let sigma_f_rel_ann = build_relative_factor_cov_ann(&factors, input.basis, input.cov_1w_abs);
    let sigma_fac_ann_raw = b_rel.transpose() * &sigma_f_rel_ann * &b_rel;
    let sigma_fac_ann = (&sigma_fac_ann_raw + sigma_fac_ann_raw.transpose()) * 0.5;
    let mut sigma_ann = &sigma_fac_ann + DMatrix::from_diagonal(&specific_var_ann);
    sigma_ann = (&sigma_ann + sigma_ann.transpose()) * 0.5;

    // Benchmark tracking error terms.
    let bench_in_universe_idx = input
        .benchmark_ticker
        .and_then(|bt| tickers.iter().position(|t| t.eq_ignore_ascii_case(bt)));

    let (bench_linear_c, bench_const) = if let Some(ib) = bench_in_universe_idx {
        let mut e_b = DVector::<f64>::zeros(n);
        e_b[ib] = 1.0;
        let c = &sigma_ann * &e_b;
        let c0 = e_b.dot(&c);
        (Some(c), Some(c0))
    } else if let (Some(bt), Some(bb)) = (input.benchmark_ticker, input.benchmark_betas_rel) {
        if let Some(b_row) = bb.ticker_index(bt) {
            let mut b_vec = DVector::<f64>::zeros(k);
            for (f_i, f_name) in bb.factors.iter().enumerate() {
                if let Some(&dst_i) = factor_idx.get(f_name.as_str()) {
                    let v = bb.rows[b_row][f_i];
                    if v.is_finite() {
                        b_vec[dst_i] = v;
                    }
                }
            }
            let sb = &sigma_f_rel_ann * &b_vec;
            let c = b_rel.transpose() * &sb;
            let idio_b_var = input
                .benchmark_idio_weekly
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|s| WEEKS_PER_YEAR * s * s)
                .unwrap_or(0.0);
            let c0 = b_vec.dot(&sb) + idio_b_var;
            (Some(c), Some(c0))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    // Per-scenario asset modeled returns via relative-basis shocks.
    let mut scenario_returns = Vec::with_capacity(input.scenarios.len());
    for sc in input.scenarios {
        let mkt_move = sc
            .shocks_abs
            .get(&input.basis.market)
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let mut s_rel = DVector::<f64>::zeros(k);
        for (f_i, f_name) in factors.iter().enumerate() {
            if let Some(&raw) = sc.shocks_abs.get(f_name) {
                if raw.is_finite() {
                    let rel_val = if let Some(&loading) = input.basis.loadings.get(f_name) {
                        raw - loading * mkt_move
                    } else {
                        raw
                    };
                    s_rel[f_i] = rel_val;
                }
            }
        }
        // Asset returns = B_rel^T * s_rel (CASH stays 0.0 automatically).
        let mut r_vec = b_rel.transpose() * s_rel;
        for (i, val) in r_vec.iter_mut().enumerate() {
            if is_cash[i] {
                *val = 0.0;
            } else {
                // Limited-liability equity floor at -100% for single-period stress pricing.
                *val = val.max(-1.0);
            }
        }
        scenario_returns.push(r_vec);
    }

    // Reverse-optimized equilibrium returns π = δ Σ w_eq, then optional Black–Litterman posterior.
    let mut w_eq = w0.clone();
    if w_eq.iter().map(|v| v.abs()).sum::<f64>() < 1e-6 {
        let non_cash = is_cash.iter().filter(|&&c| !c).count().max(1) as f64;
        for i in 0..n {
            w_eq[i] = if is_cash[i] { 0.0 } else { 1.0 / non_cash };
        }
    }
    let pi = &sigma_ann * &w_eq * risk_aversion;
    let expected_returns =
        compute_black_litterman_returns(&tickers, &is_cash, &sigma_ann, &pi, input.views, warnings);

    Ok(RiskModel {
        tickers,
        is_cash,
        factors,
        b_rel,
        b_abs,
        sigma_f_rel_ann,
        sigma_fac_ann,
        specific_var_ann,
        sigma_ann,
        bench_linear_c,
        bench_const,
        bench_in_universe_idx,
        scenario_returns,
        expected_returns,
    })
}

/// Blend reverse-optimized equilibrium returns `pi` with optional absolute/relative views via
/// the Idzorek/He–Litterman Black–Litterman closed form (computed in the non-cash subspace).
pub(super) fn compute_black_litterman_returns(
    tickers: &[String],
    is_cash: &[bool],
    sigma_ann: &DMatrix<f64>,
    pi: &DVector<f64>,
    views: &[OptimizerView],
    warnings: &mut Vec<String>,
) -> DVector<f64> {
    if views.is_empty() {
        return pi.clone();
    }

    let n = tickers.len();
    let idx_map: IndexMap<String, usize> = tickers
        .iter()
        .enumerate()
        .map(|(i, t)| (t.to_ascii_uppercase(), i))
        .collect();

    let mut p_rows: Vec<DVector<f64>> = Vec::new();
    let mut q_vals: Vec<f64> = Vec::new();
    let mut conf_vals: Vec<f64> = Vec::new();

    for view in views {
        if !view.expected_return_annual.is_finite() {
            continue;
        }
        let primary = view.ticker.trim().to_ascii_uppercase();
        let Some(&i1) = idx_map.get(&primary) else {
            warnings.push(format!(
                "Ignored expected-return view for '{primary}' (not in portfolio or candidates)."
            ));
            continue;
        };
        if is_cash[i1] {
            warnings.push("Ignored expected-return view on CASH (zero-risk sleeve).".to_string());
            continue;
        }
        let mut row = DVector::<f64>::zeros(n);
        row[i1] = 1.0;
        if let Some(ref vs_raw) = view.vs_ticker {
            let vs_t = vs_raw.trim().to_ascii_uppercase();
            if !vs_t.is_empty() {
                let Some(&i2) = idx_map.get(&vs_t) else {
                    warnings.push(format!(
                        "Ignored relative view '{primary} vs {vs_t}' ('{vs_t}' not in universe)."
                    ));
                    continue;
                };
                if i1 == i2 {
                    warnings.push(format!("Ignored self-relative view '{primary} vs {vs_t}'."));
                    continue;
                }
                row[i2] = -1.0;
            }
        }
        let conf = if view.confidence.is_finite() {
            view.confidence.clamp(0.05, 0.99)
        } else {
            0.5
        };
        p_rows.push(row);
        q_vals.push(view.expected_return_annual.clamp(-1.0, 2.0));
        conf_vals.push(conf);
    }

    if p_rows.is_empty() {
        return pi.clone();
    }

    let m = p_rows.len();
    let mut p_mat = DMatrix::<f64>::zeros(m, n);
    for (r, row) in p_rows.iter().enumerate() {
        for c in 0..n {
            p_mat[(r, c)] = row[c];
        }
    }
    let q_vec = DVector::from_vec(q_vals);

    // Woodbury / matrix-identity Black–Litterman form (works even when CASH makes Σ singular!):
    // μ_BL = π + (τ Σ) P^T [ P (τ Σ) P^T + Ω ]^{-1} (Q - P π)
    let tau_sigma = sigma_ann * BL_TAU;
    let pt = p_mat.transpose();
    let tau_s_pt = &tau_sigma * &pt;
    let p_tau_s_pt = &p_mat * &tau_s_pt;

    let mut omega = DMatrix::<f64>::zeros(m, m);
    for r in 0..m {
        let diag_var = p_tau_s_pt[(r, r)].max(1e-8);
        let c = conf_vals[r];
        omega[(r, r)] = ((1.0 - c) / c) * diag_var;
    }

    let inner = symmetrize_psd(&(&p_tau_s_pt + omega), 1e-10);
    let diff = q_vec - &p_mat * pi;
    let Some(sol) = inner.cholesky().map(|chol| chol.solve(&diff)) else {
        warnings.push("Black–Litterman view blend fell back to equilibrium returns.".to_string());
        return pi.clone();
    };
    let mut mu = pi + &tau_s_pt * sol;
    for i in 0..n {
        if is_cash[i] {
            mu[i] = 0.0;
        }
    }
    mu
}
