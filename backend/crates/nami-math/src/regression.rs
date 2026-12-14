use std::collections::HashMap;

use chrono::NaiveDate;
use indexmap::IndexMap;
use nalgebra::{DMatrix, SymmetricEigen};

use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::portfolio::Portfolio;

/// Result of one standardized ridge regression solve over a group of tickers sharing
/// the same non-NaN observation mask.
struct SolveResult {
    /// `n_factors x n_tickers` raw-unit betas.
    betas: DMatrix<f64>,
    /// Per-ticker in-sample R^2 clipped to `[0, 1]`.
    r2: Vec<f64>,
    /// Per-ticker dof-adjusted R^2 (`None` when `n_obs - p_eff - 1 < 1`).
    r2_adj: Vec<Option<f64>>,
    /// Per-ticker weekly residual volatility (`resid_dof = n_obs - p_eff - 1`, not annualized).
    idio: Vec<f64>,
    /// Ridge effective degrees of freedom `sum(s / (s + alpha))`.
    p_eff: f64,
    /// `n_factors x n_tickers` raw-unit ridge sandwich standard errors.
    beta_se: DMatrix<f64>,
    /// `n_obs x n_tickers` centered regression residuals `y_c - X_c B`.
    resid: DMatrix<f64>,
}

fn solve_standardized_ridge_weighted(
    x: &DMatrix<f64>,
    y: &DMatrix<f64>,
    alphas: &[f64],
) -> Result<SolveResult> {
    let n_obs = x.nrows();
    let n_factors = x.ncols();
    let n_tickers = y.ncols();
    let n_obs_f = n_obs as f64;
    if alphas.len() != n_factors {
        return Err(NamiError::Validation(format!(
            "alphas length {} must match factor count {n_factors}",
            alphas.len()
        )));
    }

    // Mean-center X and Y (equivalent to an unpenalized intercept absorbed and discarded).
    // Constant columns are zeroed explicitly so 1-ULP mean-rounding drift can never be
    // amplified into unit-variance noise during standardization.
    let mut x_centered = x.clone();
    let mut is_const_col = vec![false; n_factors];
    for f in 0..n_factors {
        let first = x[(0, f)];
        if (1..n_obs).all(|r| x[(r, f)] == first) {
            is_const_col[f] = true;
            for r in 0..n_obs {
                x_centered[(r, f)] = 0.0;
            }
        } else {
            let mean = x.column(f).sum() / n_obs_f;
            for r in 0..n_obs {
                x_centered[(r, f)] -= mean;
            }
        }
    }

    let mut y_centered = y.clone();
    for t in 0..n_tickers {
        let first = y[(0, t)];
        if (1..n_obs).all(|r| y[(r, t)] == first) {
            for r in 0..n_obs {
                y_centered[(r, t)] = 0.0;
            }
        } else {
            let mean = y.column(t).sum() / n_obs_f;
            for r in 0..n_obs {
                y_centered[(r, t)] -= mean;
            }
        }
    }

    // Sample standard deviation with ddof = 1 on centered X (two-pass for numerical accuracy).
    let mut sigma = vec![0.0_f64; n_factors];
    let mut live_indices = Vec::with_capacity(n_factors);
    if n_obs > 1 {
        let denom = (n_obs - 1) as f64;
        for (f, sig) in sigma.iter_mut().enumerate() {
            if is_const_col[f] {
                *sig = 0.0;
                continue;
            }
            let c_mean = x_centered.column(f).sum() / n_obs_f;
            let ss: f64 = x_centered
                .column(f)
                .iter()
                .map(|&v| {
                    let d = v - c_mean;
                    d * d
                })
                .sum();
            let sd = (ss / denom).sqrt();
            *sig = sd;
            if sd.is_finite() && sd > 0.0 {
                live_indices.push(f);
            }
        }
    }

    let mut betas = DMatrix::<f64>::zeros(n_factors, n_tickers);
    let mut beta_se = DMatrix::<f64>::zeros(n_factors, n_tickers);
    let mut p_eff = 0.0_f64;
    let mut sandwich_diag: Option<Vec<f64>> = None;

    if !live_indices.is_empty() {
        let k = live_indices.len();
        let mut x_std = DMatrix::<f64>::zeros(n_obs, k);
        for (li, &f) in live_indices.iter().enumerate() {
            let inv_sd = 1.0 / sigma[f];
            for r in 0..n_obs {
                x_std[(r, li)] = x_centered[(r, f)] * inv_sd;
            }
        }

        let gram = x_std.transpose() * &x_std;
        let mut a_mat = gram.clone();
        let mut uniform_alpha: Option<f64> = Some(alphas[live_indices[0]]);
        for (li, &f) in live_indices.iter().enumerate() {
            let af = alphas[f];
            a_mat[(li, li)] += af;
            if let Some(u) = uniform_alpha {
                if (af - u).abs() > 1e-12 {
                    uniform_alpha = None;
                }
            }
        }
        let rhs = x_std.transpose() * &y_centered;

        let b_std = a_mat
            .clone()
            .cholesky()
            .map(|chol| chol.solve(&rhs))
            .or_else(|| a_mat.clone().lu().solve(&rhs))
            .ok_or_else(|| {
                NamiError::Internal(
                    "Singular normal matrix in standardized ridge regression".to_string(),
                )
            })?;

        for (li, &f) in live_indices.iter().enumerate() {
            let inv_sd = 1.0 / sigma[f];
            for t in 0..n_tickers {
                betas[(f, t)] = b_std[(li, t)] * inv_sd;
            }
        }

        if let Some(alpha) = uniform_alpha {
            let eig = SymmetricEigen::new(gram);
            let mut eff = 0.0_f64;
            let mut eig_weights = vec![0.0_f64; k];
            for m in 0..k {
                let s = eig.eigenvalues[m].max(0.0);
                let denom = s + alpha;
                if denom > 0.0 {
                    eff += s / denom;
                    eig_weights[m] = s / (denom * denom);
                }
            }
            p_eff = eff;

            // diag(A^-1 G A^-1) = sum_m V_{li, m}^2 * s_m / (s_m + alpha)^2
            let mut sdiag = vec![0.0_f64; k];
            for (li, slot) in sdiag.iter_mut().enumerate() {
                let mut acc = 0.0_f64;
                for (m, &w) in eig_weights.iter().enumerate() {
                    let v = eig.eigenvectors[(li, m)];
                    acc += v * v * w;
                }
                *slot = acc.max(0.0);
            }
            sandwich_diag = Some(sdiag);
        } else {
            // Exact generalized ridge degrees of freedom `tr(A^-1 G)` and sandwich diagonal
            // `diag(A^-1 G A^-1)` for differential per-factor penalties `A = G + D_alpha`.
            let a_inv_g = a_mat
                .clone()
                .cholesky()
                .map(|chol| chol.solve(&gram))
                .or_else(|| a_mat.clone().lu().solve(&gram))
                .ok_or_else(|| {
                    NamiError::Internal(
                        "Singular normal matrix computing tiered ridge diagnostics".to_string(),
                    )
                })?;
            p_eff = (0..k)
                .map(|i| a_inv_g[(i, i)])
                .sum::<f64>()
                .clamp(0.0, k as f64);

            // Solve A * S = (A^-1 G)^T so S^T = A^-1 G A^-1.
            let a_inv_g_t = a_inv_g.transpose();
            let s_mat = a_mat
                .clone()
                .cholesky()
                .map(|chol| chol.solve(&a_inv_g_t))
                .or_else(|| a_mat.lu().solve(&a_inv_g_t));
            if let Some(sm) = s_mat {
                sandwich_diag = Some((0..k).map(|i| sm[(i, i)].max(0.0)).collect());
            }
        }
    }

    let resid = &y_centered - &x_centered * &betas;
    let mut r2 = vec![0.0_f64; n_tickers];
    let mut r2_adj = vec![None; n_tickers];
    let mut idio = vec![0.0_f64; n_tickers];

    let resid_dof = n_obs_f - p_eff - 1.0;

    for t in 0..n_tickers {
        let mut ss_res = 0.0_f64;
        let mut ss_tot = 0.0_f64;
        let mut resid_mean = 0.0_f64;
        for r in 0..n_obs {
            let rv = resid[(r, t)];
            let yv = y_centered[(r, t)];
            ss_res += rv * rv;
            ss_tot += yv * yv;
            resid_mean += rv;
        }
        resid_mean /= n_obs_f;

        let r2_val = if ss_tot > 0.0 {
            (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
        } else {
            0.0
        };
        r2[t] = r2_val;

        if n_obs > 1 {
            // Unbiased ridge residual variance uses `resid_dof = n_obs - p_eff - 1` when >= 1,
            // matching `sigma2_hat` in the ridge sandwich SE calculation (fixing the `n_obs - 1` bias).
            let var_denom = if resid_dof >= 1.0 {
                resid_dof
            } else {
                (n_obs - 1) as f64
            };
            let var_res: f64 = (0..n_obs)
                .map(|r| {
                    let d = resid[(r, t)] - resid_mean;
                    d * d
                })
                .sum::<f64>()
                / var_denom;
            idio[t] = var_res.max(0.0).sqrt();
        }

        if resid_dof >= 1.0 {
            r2_adj[t] = Some(1.0 - (1.0 - r2_val) * (n_obs_f - 1.0) / resid_dof);
            if let Some(ref sdiag) = sandwich_diag {
                let sigma2_hat = ss_res / resid_dof;
                for (li, &f) in live_indices.iter().enumerate() {
                    let se_std = (sdiag[li] * sigma2_hat).max(0.0).sqrt();
                    beta_se[(f, t)] = se_std / sigma[f];
                }
            }
        }
    }

    Ok(SolveResult {
        betas,
        r2,
        r2_adj,
        idio,
        p_eff,
        beta_se,
        resid,
    })
}

/// Tiered differential ridge multipliers relative to `base_alpha` (`ridge-rel-v4`).
/// Keeps `SPY` essentially unpenalized (`1x` = 0.1 at default) to avoid market-beta attenuation,
/// while strongly regularizing collinear regional spreads (`100x` = 10.0), sector/style spreads
/// (`400x` = 40.0), and unorthogonalized macro factors (`800x` = 80.0) on the 156-week Gram matrix.
pub const TIERED_ALPHA_MULT_REGIONAL: f64 = 100.0;
pub const TIERED_ALPHA_MULT_SECTOR_STYLE: f64 = 400.0;
pub const TIERED_ALPHA_MULT_MACRO: f64 = 800.0;

pub fn tiered_relative_alphas(factors: &[String], base_alpha: f64) -> Vec<f64> {
    use nami_core::universe::is_relativized_equity_factor;
    factors
        .iter()
        .map(|f| {
            if f == "SPY" {
                base_alpha
            } else if matches!(f.as_str(), "ACWI" | "EFA" | "EWJ") {
                base_alpha * TIERED_ALPHA_MULT_REGIONAL
            } else if is_relativized_equity_factor(f) {
                base_alpha * TIERED_ALPHA_MULT_SECTOR_STYLE
            } else {
                base_alpha * TIERED_ALPHA_MULT_MACRO
            }
        })
        .collect()
}

/// Standardized ridge OLS betas with per-factor penalties, per-ticker fit statistics, and
/// aligned weekly regression residuals (`ridge-rel-v4`).
pub fn estimate_betas_stats_and_residuals_weighted(
    ticker_returns: &TimeSeriesMatrix,
    factor_returns: &TimeSeriesMatrix,
    alphas: &[f64],
    min_obs: usize,
) -> Result<(
    BetaMatrix,
    IndexMap<String, TickerRegressionStats>,
    TimeSeriesMatrix,
)> {
    if alphas.len() != factor_returns.n_cols() {
        return Err(NamiError::Validation(format!(
            "alphas length {} must match factor count {}",
            alphas.len(),
            factor_returns.n_cols()
        )));
    }
    if let Some(&bad) = alphas.iter().find(|a| !a.is_finite() || **a < 0.0) {
        return Err(NamiError::Validation(format!(
            "alpha must be non-negative and finite; got {bad}"
        )));
    }

    let mut ticker_date_pos: HashMap<NaiveDate, usize> =
        HashMap::with_capacity(ticker_returns.dates.len());
    for (idx, &d) in ticker_returns.dates.iter().enumerate() {
        ticker_date_pos.entry(d).or_insert(idx);
    }

    let mut common_pairs: Vec<(usize, usize)> = Vec::new();
    for (fi, &d) in factor_returns.dates.iter().enumerate() {
        if let Some(&ti) = ticker_date_pos.get(&d) {
            common_pairs.push((fi, ti));
        }
    }

    if common_pairs.is_empty() {
        return Err(NamiError::Internal(
            "No overlapping dates between factor_returns and ticker_returns".to_string(),
        ));
    }

    // Drop rows where ANY factor is NaN / non-finite.
    let n_factors = factor_returns.n_cols();
    let n_tickers = ticker_returns.n_cols();
    let mut valid_pairs: Vec<(usize, usize)> = Vec::with_capacity(common_pairs.len());
    for &(fi, ti) in &common_pairs {
        if n_factors > 0 && factor_returns.rows[fi].iter().all(|v| v.is_finite()) {
            valid_pairs.push((fi, ti));
        }
    }

    if valid_pairs.is_empty() {
        return Err(NamiError::Internal(
            "All overlapping rows contained NaN factors; nothing to regress".to_string(),
        ));
    }

    let n_valid_rows = valid_pairs.len();
    let mut valid_mask = vec![vec![false; n_tickers]; n_valid_rows];
    let mut n_obs = vec![0usize; n_tickers];

    for (r, &(_, ti)) in valid_pairs.iter().enumerate() {
        let y_row = &ticker_returns.rows[ti];
        for j in 0..n_tickers {
            if y_row[j].is_finite() {
                valid_mask[r][j] = true;
                n_obs[j] += 1;
            }
        }
    }

    let too_short: Vec<String> = ticker_returns
        .columns
        .iter()
        .enumerate()
        .filter(|&(j, _)| n_obs[j] < min_obs)
        .map(|(j, ticker)| format!("{ticker} (n={})", n_obs[j]))
        .collect();

    if !too_short.is_empty() {
        let mut message = format!(
            "Insufficient weekly history for beta estimation: {}; minimum {min_obs} non-NaN weeks overlapping the factor matrix required",
            too_short.join(", ")
        );
        if n_obs.iter().any(|&n| n < min_obs && n == 0) {
            message.push_str(
                ". n=0 usually means the market-data fetch returned no prices for the ticker (a transient provider failure) — retry the run",
            );
        }
        return Err(NamiError::InsufficientHistory(message));
    }

    let mut betas_rows = vec![vec![0.0_f64; n_factors]; n_tickers];
    let mut r2_all = vec![0.0_f64; n_tickers];
    let mut r2_adj_all: Vec<Option<f64>> = vec![None; n_tickers];
    let mut idio_all = vec![0.0_f64; n_tickers];
    let mut p_eff_all = vec![0.0_f64; n_tickers];
    let mut beta_se_all = vec![vec![0.0_f64; n_factors]; n_tickers];
    let mut resid_rows = vec![vec![f64::NAN; n_tickers]; n_valid_rows];
    let resid_dates: Vec<NaiveDate> = valid_pairs
        .iter()
        .map(|&(fi, _)| factor_returns.dates[fi])
        .collect();

    // Group tickers sharing the exact same non-NaN mask pattern.
    let mut pattern_groups: IndexMap<Vec<u8>, Vec<usize>> = IndexMap::new();
    for j in 0..n_tickers {
        let key: Vec<u8> = valid_mask
            .iter()
            .map(|row_mask| u8::from(row_mask[j]))
            .collect();
        pattern_groups.entry(key).or_default().push(j);
    }

    for cols in pattern_groups.values() {
        let first_col = cols[0];
        let row_indices: Vec<usize> = (0..n_valid_rows)
            .filter(|&r| valid_mask[r][first_col])
            .collect();
        let m_rows = row_indices.len();
        let m_cols = cols.len();

        let mut x_mat = DMatrix::<f64>::zeros(m_rows, n_factors);
        let mut y_mat = DMatrix::<f64>::zeros(m_rows, m_cols);
        for (ri, &r) in row_indices.iter().enumerate() {
            let (fi, ti) = valid_pairs[r];
            let f_row = &factor_returns.rows[fi];
            for f in 0..n_factors {
                x_mat[(ri, f)] = f_row[f];
            }
            let t_row = &ticker_returns.rows[ti];
            for (ci, &col_idx) in cols.iter().enumerate() {
                y_mat[(ri, ci)] = t_row[col_idx];
            }
        }

        let solved = solve_standardized_ridge_weighted(&x_mat, &y_mat, alphas)?;
        for (ci, &col_idx) in cols.iter().enumerate() {
            for f in 0..n_factors {
                betas_rows[col_idx][f] = solved.betas[(f, ci)];
                beta_se_all[col_idx][f] = solved.beta_se[(f, ci)];
            }
            for (ri, &r) in row_indices.iter().enumerate() {
                resid_rows[r][col_idx] = solved.resid[(ri, ci)];
            }
            r2_all[col_idx] = solved.r2[ci];
            r2_adj_all[col_idx] = solved.r2_adj[ci];
            idio_all[col_idx] = solved.idio[ci];
            p_eff_all[col_idx] = solved.p_eff;
        }
    }

    let mut stats = IndexMap::with_capacity(n_tickers);
    for (j, ticker) in ticker_returns.columns.iter().enumerate() {
        let mut se_map = IndexMap::with_capacity(n_factors);
        for (f, fname) in factor_returns.columns.iter().enumerate() {
            se_map.insert(fname.clone(), beta_se_all[j][f]);
        }
        stats.insert(
            ticker.clone(),
            TickerRegressionStats {
                r2: r2_all[j],
                n_obs: n_obs[j],
                idio_vol_weekly: idio_all[j],
                r2_adj: r2_adj_all[j],
                p_eff: Some(p_eff_all[j]),
                beta_se: Some(se_map),
            },
        );
    }

    let beta_matrix = BetaMatrix {
        tickers: ticker_returns.columns.clone(),
        factors: factor_returns.columns.clone(),
        rows: betas_rows,
    };
    let residual_matrix = TimeSeriesMatrix {
        dates: resid_dates,
        columns: ticker_returns.columns.clone(),
        rows: resid_rows,
    };

    Ok((beta_matrix, stats, residual_matrix))
}

/// Standardized ridge OLS betas, per-ticker fit statistics, and aligned weekly regression
/// residuals (`valid_dates x tickers`, `NaN` where a ticker lacked an observation that week).
pub fn estimate_betas_stats_and_residuals(
    ticker_returns: &TimeSeriesMatrix,
    factor_returns: &TimeSeriesMatrix,
    alpha: f64,
    min_obs: usize,
) -> Result<(
    BetaMatrix,
    IndexMap<String, TickerRegressionStats>,
    TimeSeriesMatrix,
)> {
    if !alpha.is_finite() || alpha < 0.0 {
        return Err(NamiError::Validation(format!(
            "alpha must be non-negative; got {alpha}"
        )));
    }
    let alphas = vec![alpha; factor_returns.n_cols()];
    estimate_betas_stats_and_residuals_weighted(ticker_returns, factor_returns, &alphas, min_obs)
}

/// Market-orthogonal tiered standardized ridge (`ridge-rel-v4`): unpenalized `SPY` anchor +
/// stronger shrinkage on collinear regional/sector/style spreads and macro factors.
pub fn estimate_betas_stats_and_residuals_tiered(
    ticker_returns: &TimeSeriesMatrix,
    factor_returns_rel: &TimeSeriesMatrix,
    base_alpha: f64,
    min_obs: usize,
) -> Result<(
    BetaMatrix,
    IndexMap<String, TickerRegressionStats>,
    TimeSeriesMatrix,
)> {
    if !base_alpha.is_finite() || base_alpha < 0.0 {
        return Err(NamiError::Validation(format!(
            "alpha must be non-negative; got {base_alpha}"
        )));
    }
    let alphas = tiered_relative_alphas(&factor_returns_rel.columns, base_alpha);
    estimate_betas_stats_and_residuals_weighted(
        ticker_returns,
        factor_returns_rel,
        &alphas,
        min_obs,
    )
}

/// Standardized ridge OLS betas with per-ticker NaN masks and fit statistics.
pub fn estimate_betas_and_stats(
    ticker_returns: &TimeSeriesMatrix,
    factor_returns: &TimeSeriesMatrix,
    alpha: f64,
    min_obs: usize,
) -> Result<(BetaMatrix, IndexMap<String, TickerRegressionStats>)> {
    estimate_betas_stats_and_residuals(ticker_returns, factor_returns, alpha, min_obs)
        .map(|(b, s, _)| (b, s))
}

/// Empirical weekly portfolio idiosyncratic volatility computed directly from the weighted
/// residual time series `e_t = sum_i w_i * resid_{t,i}` on weeks where every active non-cash
/// holding has a finite residual. Captures cross-name residual correlation omitted by the
/// diagonal `sqrt(sum_i w_i^2 sigma_i^2)` approximation.
pub fn empirical_portfolio_idio_vol_weekly(
    residuals: &TimeSeriesMatrix,
    holdings: &IndexMap<String, f64>,
    stats: Option<&IndexMap<String, TickerRegressionStats>>,
    min_obs: usize,
) -> Option<f64> {
    let mut active: Vec<(usize, f64)> = Vec::new();
    let mut p_eff_weighted_sum = 0.0_f64;
    let mut p_eff_abs_weight = 0.0_f64;

    for (ticker, &w) in holdings {
        if nami_core::portfolio::is_usd_cash_ticker(ticker) || !w.is_finite() || w.abs() <= 1e-12 {
            continue;
        }
        let col_idx = residuals.col_index(ticker)?;
        active.push((col_idx, w));
        if let Some(st) = stats.and_then(|m| m.get(ticker)) {
            if let Some(p) = st.p_eff.filter(|v| v.is_finite() && *v >= 0.0) {
                p_eff_weighted_sum += w.abs() * p;
                p_eff_abs_weight += w.abs();
            }
        }
    }

    if active.is_empty() {
        return Some(0.0);
    }

    let mut port_resids = Vec::with_capacity(residuals.n_rows());
    for row in &residuals.rows {
        let mut all_ok = true;
        let mut sum = 0.0_f64;
        for &(ci, w) in &active {
            let v = row[ci];
            if !v.is_finite() {
                all_ok = false;
                break;
            }
            sum += w * v;
        }
        if all_ok {
            port_resids.push(sum);
        }
    }

    let n = port_resids.len();
    if n < min_obs || n < 2 {
        return None;
    }

    let n_f = n as f64;
    let mean = port_resids.iter().sum::<f64>() / n_f;
    let ss: f64 = port_resids.iter().map(|&v| (v - mean).powi(2)).sum();
    let avg_p_eff = if p_eff_abs_weight > 0.0 {
        p_eff_weighted_sum / p_eff_abs_weight
    } else {
        0.0
    };
    let resid_dof = n_f - avg_p_eff - 1.0;
    let denom = if resid_dof >= 1.0 {
        resid_dof
    } else {
        n_f - 1.0
    };
    let vol = (ss / denom).max(0.0).sqrt();
    if vol.is_finite() {
        Some(vol)
    } else {
        None
    }
}

/// Thin wrapper over `estimate_betas_and_stats` returning betas only.
pub fn estimate_betas(
    ticker_returns: &TimeSeriesMatrix,
    factor_returns: &TimeSeriesMatrix,
    alpha: f64,
    min_obs: usize,
) -> Result<BetaMatrix> {
    estimate_betas_and_stats(ticker_returns, factor_returns, alpha, min_obs).map(|(b, _)| b)
}

/// Estimate betas and fit stats for a portfolio, verifying every portfolio ticker is present.
pub fn estimate_betas_for_portfolio(
    portfolio: &Portfolio,
    ticker_returns: &TimeSeriesMatrix,
    factor_returns: &TimeSeriesMatrix,
    alpha: f64,
    min_obs: usize,
) -> Result<(BetaMatrix, IndexMap<String, TickerRegressionStats>)> {
    let (betas, stats) = estimate_betas_and_stats(ticker_returns, factor_returns, alpha, min_obs)?;

    let mut missing: Vec<String> = portfolio
        .tickers()
        .into_iter()
        .filter(|t| betas.ticker_index(t).is_none())
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(NamiError::Internal(format!(
            "yfinance returned no data for these portfolio tickers: {missing:?}"
        )));
    }

    Ok((betas, stats))
}

/// Drop factor columns with fewer than `min_obs` valid (finite) observations.
///
/// Preserves column order for kept factors; returns dropped factor names sorted alphabetically.
pub fn select_vintage_factors(
    factor_returns: &TimeSeriesMatrix,
    min_obs: usize,
) -> (TimeSeriesMatrix, Vec<String>) {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();

    for (ci, col) in factor_returns.columns.iter().enumerate() {
        let valid_count = factor_returns
            .rows
            .iter()
            .filter(|r| r[ci].is_finite())
            .count();
        if valid_count >= min_obs {
            kept.push(col.clone());
        } else {
            dropped.push(col.clone());
        }
    }

    dropped.sort();
    let filtered = factor_returns.select_columns(&kept, false);
    (filtered, dropped)
}

/// Drop rows with ANY NaN factor (never `fillna(0)`) and demean each remaining column.
pub fn demean_factor_history(
    raw: &TimeSeriesMatrix,
    min_complete_rows: usize,
) -> Result<TimeSeriesMatrix> {
    let complete = raw.dropna_any_rows();
    if complete.n_rows() < min_complete_rows {
        return Err(NamiError::Internal(format!(
            "Conditional Shapley background needs ≥{min_complete_rows} complete rows; got {} after dropna across {} factors. Try a more recent date range or a smaller factor universe.",
            complete.n_rows(),
            raw.n_cols(),
        )));
    }

    let n_rows = complete.n_rows();
    let n_cols = complete.n_cols();
    let mut means = vec![0.0_f64; n_cols];
    for row in &complete.rows {
        for (c, &v) in row.iter().enumerate() {
            means[c] += v;
        }
    }
    if n_rows > 0 {
        for m in &mut means {
            *m /= n_rows as f64;
        }
    }

    let rows = complete
        .rows
        .iter()
        .map(|row| row.iter().enumerate().map(|(c, &v)| v - means[c]).collect())
        .collect();

    Ok(TimeSeriesMatrix {
        dates: complete.dates,
        columns: complete.columns,
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    fn std_normal(rng: &mut StdRng) -> f64 {
        // Box-Muller transform for deterministic Gaussian draws.
        let u1: f64 = rng.gen::<f64>().clamp(1e-12, 1.0 - 1e-12);
        let u2: f64 = rng.gen::<f64>();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    fn make_factor_matrix(
        n_weeks: usize,
        n_factors: usize,
        mean: f64,
        seed: u64,
    ) -> TimeSeriesMatrix {
        let mut rng = StdRng::seed_from_u64(seed);
        let start = NaiveDate::from_ymd_opt(2020, 1, 6).unwrap();
        let dates: Vec<NaiveDate> = (0..n_weeks)
            .map(|i| start + Duration::weeks(i as i64))
            .collect();
        let columns: Vec<String> = (0..n_factors).map(|i| format!("F{i}")).collect();
        let rows: Vec<Vec<f64>> = (0..n_weeks)
            .map(|_| {
                (0..n_factors)
                    .map(|_| std_normal(&mut rng) * 0.02 + mean)
                    .collect()
            })
            .collect();
        TimeSeriesMatrix {
            dates,
            columns,
            rows,
        }
    }

    fn synth_tickers(
        factors: &TimeSeriesMatrix,
        true_betas: &[Vec<f64>], // tickers x factors
        noise: f64,
        seed: u64,
    ) -> TimeSeriesMatrix {
        let mut rng = StdRng::seed_from_u64(seed);
        let n_tickers = true_betas.len();
        let columns: Vec<String> = (0..n_tickers).map(|i| format!("T{i}")).collect();
        let rows: Vec<Vec<f64>> = factors
            .rows
            .iter()
            .map(|f_row| {
                (0..n_tickers)
                    .map(|t| {
                        let dot: f64 = f_row
                            .iter()
                            .zip(true_betas[t].iter())
                            .map(|(x, b)| x * b)
                            .sum();
                        dot + std_normal(&mut rng) * noise
                    })
                    .collect()
            })
            .collect();
        TimeSeriesMatrix {
            dates: factors.dates.clone(),
            columns,
            rows,
        }
    }

    #[test]
    fn recovers_known_betas_and_absorbs_nonzero_drift() {
        let factors = make_factor_matrix(200, 3, 0.05, 42);
        let true_betas = vec![vec![1.2, 0.0, -0.5], vec![0.5, 1.0, 0.2]];
        let tickers = synth_tickers(&factors, &true_betas, 1e-4, 7);

        let (betas, stats) = estimate_betas_and_stats(&tickers, &factors, 0.001, 40).unwrap();
        for t in 0..2 {
            for f in 0..3 {
                assert!(
                    (betas.rows[t][f] - true_betas[t][f]).abs() < 0.02,
                    "t={t} f={f}: got {} vs {}",
                    betas.rows[t][f],
                    true_betas[t][f]
                );
            }
        }
        assert!(stats["T0"].r2 > 0.99);
        assert_eq!(stats["T0"].n_obs, 200);
        assert!(stats["T0"].idio_vol_weekly < 0.001);
        assert!((stats["T0"].p_eff.unwrap() - 3.0).abs() < 0.01);
    }

    #[test]
    fn standardized_ridge_is_column_scale_invariant_for_betas_and_se() {
        let factors = make_factor_matrix(200, 3, 0.0, 11);
        let true_betas = vec![vec![1.2, 0.5, -0.3], vec![0.4, 1.0, 0.2]];
        let tickers = synth_tickers(&factors, &true_betas, 0.01, 13);

        let (base_b, base_s) = estimate_betas_and_stats(&tickers, &factors, 0.1, 40).unwrap();

        let mut scaled = factors.clone();
        for row in &mut scaled.rows {
            row[1] *= 100.0;
        }
        let (scaled_b, scaled_s) = estimate_betas_and_stats(&tickers, &scaled, 0.1, 40).unwrap();

        for t in 0..2 {
            assert!((scaled_b.rows[t][1] - base_b.rows[t][1] / 100.0).abs() < 1e-10);
            assert!((scaled_b.rows[t][0] - base_b.rows[t][0]).abs() < 1e-10);
            assert!((scaled_b.rows[t][2] - base_b.rows[t][2]).abs() < 1e-10);
        }
        let bse_base = base_s["T0"].beta_se.as_ref().unwrap();
        let bse_scaled = scaled_s["T0"].beta_se.as_ref().unwrap();
        assert!((bse_scaled["F1"] - bse_base["F1"] / 100.0).abs() < 1e-10);
        assert!((bse_scaled["F0"] - bse_base["F0"]).abs() < 1e-10);
    }

    #[test]
    fn zero_variance_factor_gets_exact_zero_beta_and_se() {
        let mut factors = make_factor_matrix(120, 2, 0.0, 9);
        factors.columns.push("CONST".to_string());
        for row in &mut factors.rows {
            row.push(0.0123);
        }
        let true_betas = vec![vec![1.0, 0.5, 0.0]];
        let tickers = synth_tickers(&factors, &true_betas, 1e-4, 15);

        let (betas, stats) = estimate_betas_and_stats(&tickers, &factors, 0.1, 40).unwrap();
        assert_eq!(betas.rows[0][2], 0.0);
        assert_eq!(stats["T0"].beta_se.as_ref().unwrap()["CONST"], 0.0);
        assert!((betas.rows[0][0] - 1.0).abs() < 0.05);
    }

    #[test]
    fn per_ticker_mask_does_not_truncate_other_tickers() {
        let factors = make_factor_matrix(120, 3, 0.0, 3);
        let true_betas = vec![vec![1.2, 0.0, -0.5], vec![0.5, 1.0, 0.2]];
        let mut tickers = synth_tickers(&factors, &true_betas, 1e-4, 5);
        for row in tickers.rows.iter_mut().take(70) {
            row[1] = f64::NAN;
        }

        let (b_joint, s_joint) = estimate_betas_and_stats(&tickers, &factors, 0.1, 40).unwrap();
        let solo_tickers = tickers.select_columns(&["T0".to_string()], false);
        let (b_solo, _) = estimate_betas_and_stats(&solo_tickers, &factors, 0.1, 40).unwrap();

        for f in 0..3 {
            assert!((b_joint.rows[0][f] - b_solo.rows[0][f]).abs() < 1e-12);
        }
        assert_eq!(s_joint["T0"].n_obs, 120);
        assert_eq!(s_joint["T1"].n_obs, 50);
    }

    #[test]
    fn insufficient_history_messages_match_python_including_n_zero_suffix() {
        let factors = make_factor_matrix(100, 2, 0.0, 1);
        let true_betas = vec![vec![1.0, 0.2], vec![0.8, -0.1]];
        let mut tickers = synth_tickers(&factors, &true_betas, 1e-4, 2);
        for row in tickers.rows.iter_mut().take(90) {
            row[1] = f64::NAN;
        }

        let err = estimate_betas_and_stats(&tickers, &factors, 0.1, 40).unwrap_err();
        assert!(matches!(err, NamiError::InsufficientHistory(_)));
        let msg = err.to_string();
        assert!(msg.contains("T1 (n=10)"));
        assert!(!msg.contains("n=0 usually means"));

        // Make T1 completely NaN -> n=0 triggers retry suffix.
        for row in &mut tickers.rows {
            row[1] = f64::NAN;
        }
        let err0 = estimate_betas_and_stats(&tickers, &factors, 0.1, 40).unwrap_err();
        let msg0 = err0.to_string();
        assert!(msg0.contains("T1 (n=0)"));
        assert!(msg0.contains("transient provider failure"));
    }

    #[test]
    fn select_vintage_factors_and_demean_factor_history() {
        let mut factors = make_factor_matrix(100, 3, 0.02, 21);
        factors.columns = vec!["SPY".into(), "XLC".into(), "GLD".into()];
        // XLC only has 20 valid rows
        for row in factors.rows.iter_mut().take(80) {
            row[1] = f64::NAN;
        }
        let (kept, dropped) = select_vintage_factors(&factors, 40);
        assert_eq!(kept.columns, vec!["SPY", "GLD"]);
        assert_eq!(dropped, vec!["XLC"]);

        // demean_factor_history drops NaN rows (never fills with 0) and fails below min_complete_rows
        let err = demean_factor_history(&factors, 52).unwrap_err();
        assert!(err.to_string().contains("≥52 complete rows"));

        let demeaned = demean_factor_history(&kept, 52).unwrap();
        assert_eq!(demeaned.n_rows(), 100);
        for c in 0..2 {
            let mean: f64 = demeaned.rows.iter().map(|r| r[c]).sum::<f64>() / 100.0;
            assert!(mean.abs() < 1e-12);
        }
    }

    #[test]
    fn r2_adj_can_be_negative_and_p_eff_shrinks_with_alpha() {
        let factors = make_factor_matrix(45, 20, 0.0, 5);
        let mut rng = StdRng::seed_from_u64(99);
        let noise = TimeSeriesMatrix {
            dates: factors.dates.clone(),
            columns: vec!["NOISE".into()],
            rows: (0..45).map(|_| vec![std_normal(&mut rng) * 0.03]).collect(),
        };
        let (_, stats_ols) = estimate_betas_and_stats(&noise, &factors, 1e-9, 30).unwrap();
        let (_, stats_big) = estimate_betas_and_stats(&noise, &factors, 50.0, 30).unwrap();
        let s = &stats_ols["NOISE"];
        assert!(s.r2_adj.unwrap() < s.r2);
        assert!(stats_big["NOISE"].p_eff.unwrap() < s.p_eff.unwrap());
    }

    #[test]
    fn estimate_betas_for_portfolio_rejects_missing_holding() {
        let factors = make_factor_matrix(80, 2, 0.0, 4);
        let tickers = synth_tickers(&factors, &[vec![1.0, 0.5]], 1e-4, 8);
        let mut holdings = IndexMap::new();
        holdings.insert("T0".to_string(), 0.5);
        holdings.insert("GHOST".to_string(), 0.5);
        let portfolio = Portfolio::new("p", "d", holdings, None).unwrap();

        let err =
            estimate_betas_for_portfolio(&portfolio, &tickers, &factors, 0.1, 40).unwrap_err();
        assert!(err.to_string().contains("GHOST"));
    }

    #[test]
    fn tiered_relative_ridge_shrinks_spurious_macro_betas_and_lowers_p_eff() {
        let mut factors = make_factor_matrix(120, 5, 0.0, 21);
        factors.columns = vec![
            "SPY".into(),
            "EWJ".into(),
            "XLK".into(),
            "TNX".into(),
            "VIX".into(),
        ];
        let alphas = tiered_relative_alphas(&factors.columns, 0.1);
        assert!((alphas[0] - 0.1).abs() < 1e-12);
        assert!((alphas[1] - 10.0).abs() < 1e-12);
        assert!((alphas[2] - 40.0).abs() < 1e-12);
        assert!((alphas[3] - 80.0).abs() < 1e-12);
        assert!((alphas[4] - 80.0).abs() < 1e-12);

        // True DGP loads on SPY (0.9) and EWJ (0.6), zero on noisy XLK/TNX/VIX.
        let tickers = synth_tickers(&factors, &[vec![0.9, 0.6, 0.0, 0.0, 0.0]], 0.025, 33);
        let (b_flat, s_flat, _) =
            estimate_betas_stats_and_residuals(&tickers, &factors, 0.1, 40).unwrap();
        let (b_tier, s_tier, _) =
            estimate_betas_stats_and_residuals_tiered(&tickers, &factors, 0.1, 40).unwrap();

        // Effective degrees of freedom drops sharply while preserving SPY signal.
        assert!(s_tier["T0"].p_eff.unwrap() < s_flat["T0"].p_eff.unwrap() - 1.0);
        assert!((b_tier.rows[0][0] - 0.9).abs() < 0.18);
        // Spurious macro loadings (TNX, VIX) are strongly shrunk vs flat ridge.
        let flat_macro_norm = b_flat.rows[0][3].abs() + b_flat.rows[0][4].abs();
        let tier_macro_norm = b_tier.rows[0][3].abs() + b_tier.rows[0][4].abs();
        assert!(tier_macro_norm < flat_macro_norm);
    }
}
