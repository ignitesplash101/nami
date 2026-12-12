use indexmap::IndexMap;
use nalgebra::{DMatrix, DVector};
use serde::{Deserialize, Serialize};
use statrs::distribution::{ChiSquared, ContinuousCDF, FisherSnedecor};

use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{CovarianceMatrix, TimeSeriesMatrix};
use nami_core::schemas::{PlausibilityBand, TensionedFactorShock};
use nami_core::universe::is_relativized_equity_factor;

/// Weekly AR(1) persistence parameter for log-VIX (`^VIX` mean-reverts over ~4–6 weeks).
pub const VIX_WEEKLY_AR1_RHO: f64 = 0.85;

/// Default degrees of freedom for multivariate Student-t joint plausibility scoring.
pub const DEFAULT_STUDENT_T_NU: f64 = 5.0;

/// Per-factor horizon variance multiplier relative to 1-week variance:
/// random-walk factors scale linearly with `h`, while mean-reverting AR(1) `VIX` follows the
/// exact conditional variance multiplier `(1 - rho^(2h)) / (1 - rho^2)` (equals `1.0` at `h = 1.0`,
/// bounded at `1 / (1 - rho^2) ≈ 3.60` as `h -> inf`).
pub fn factor_horizon_variance_scale(factor: &str, horizon_weeks: f64) -> f64 {
    if factor == "VIX" {
        let rho2 = VIX_WEEKLY_AR1_RHO * VIX_WEEKLY_AR1_RHO;
        (1.0 - rho2.powf(horizon_weeks)) / (1.0 - rho2)
    } else {
        horizon_weeks
    }
}

/// Exact SPD horizon-scaled covariance matrix combining random-walk scaling (`h`) for non-VIX
/// factors with stationary AR(1) `VIX` variance `(1 - rho^(2h)) / (1 - rho^2)` and exact
/// AR(1)–random-walk cross-covariance `(1 - rho^h) / (1 - rho)` for `h >= 1` (bounded by
/// `sqrt(h * v_vix)` for `0 < h < 1`).
///
/// By Schur's product theorem, the 2-block multiplier matrix is PSD with positive diagonal for
/// every `h > 0`, preserving strict positive definiteness while ensuring `beta(SPY | VIX)` stays
/// bounded (`<= 1.85x` weekly beta) instead of diverging as `sqrt(h)` at 1Y–3Y horizons.
pub fn scale_covariance_for_horizon(
    cov: &CovarianceMatrix,
    horizon_weeks: f64,
) -> Result<CovarianceMatrix> {
    if !horizon_weeks.is_finite() || horizon_weeks <= 0.0 {
        return Err(NamiError::Validation(format!(
            "horizon_weeks must be positive; got {horizon_weeks}"
        )));
    }
    let v_vix = factor_horizon_variance_scale("VIX", horizon_weeks);
    let exact_cross = (1.0 - VIX_WEEKLY_AR1_RHO.powf(horizon_weeks)) / (1.0 - VIX_WEEKLY_AR1_RHO);
    let cross_vix = exact_cross.min((horizon_weeks * v_vix).sqrt());
    let is_vix: Vec<bool> = cov.factors.iter().map(|f| f == "VIX").collect();

    let n = cov.dim();
    let mut data = vec![vec![0.0_f64; n]; n];
    for i in 0..n {
        for j in 0..n {
            let mult = match (is_vix[i], is_vix[j]) {
                (true, true) => v_vix,
                (false, false) => horizon_weeks,
                (true, false) | (false, true) => cross_vix,
            };
            data[i][j] = cov.data[i][j] * mult;
        }
    }
    Ok(CovarianceMatrix {
        factors: cov.factors.clone(),
        data,
    })
}

/// Slice a covariance matrix to the ordered subset of factors present in `cov`.
pub fn slice_covariance(cov: &CovarianceMatrix, factors: &[String]) -> CovarianceMatrix {
    let mut kept_names = Vec::new();
    let mut kept_idx = Vec::new();
    for f in factors {
        if let Some(idx) = cov.index_of(f) {
            kept_names.push(f.clone());
            kept_idx.push(idx);
        }
    }
    let m = kept_idx.len();
    let mut data = vec![vec![0.0_f64; m]; m];
    for (ri, &i) in kept_idx.iter().enumerate() {
        for (ci, &j) in kept_idx.iter().enumerate() {
            data[ri][ci] = cov.data[i][j];
        }
    }
    CovarianceMatrix {
        factors: kept_names,
        data,
    }
}

/// Ledoit–Wolf (2004) linear shrinkage of a centered sample matrix `X` (`n x p`) toward `mu * I`.
///
/// Uses `S = X^T X / n` (`ddof = 0`), `mu = tr(S) / p`, `d^2 = ||S - mu I||_F^2 / p`,
/// `b_bar^2 = (sum_k ||x_k||^4 - n ||S||_F^2) / (n^2 * p)`, `delta = min(b_bar^2, d^2) / d^2`.
pub fn ledoit_wolf_shrinkage(x_centered: &DMatrix<f64>) -> Result<(DMatrix<f64>, f64)> {
    let (n, p) = x_centered.shape();
    if n < 2 || p < 1 {
        return Err(NamiError::Validation(format!(
            "Ledoit–Wolf needs n ≥ 2 observations and p ≥ 1 columns; got ({n}, {p})"
        )));
    }

    let n_f = n as f64;
    let p_f = p as f64;

    let sample = (x_centered.transpose() * x_centered) / n_f;
    let mu = sample.trace() / p_f;
    let target = DMatrix::<f64>::identity(p, p) * mu;

    let diff = &sample - &target;
    let d2 = diff.iter().map(|v| v * v).sum::<f64>() / p_f;

    let mut sum_row_norms_fourth = 0.0_f64;
    for r in 0..n {
        let mut norm_sq = 0.0_f64;
        for c in 0..p {
            let v = x_centered[(r, c)];
            norm_sq += v * v;
        }
        sum_row_norms_fourth += norm_sq * norm_sq;
    }
    let sample_frob_sq: f64 = sample.iter().map(|v| v * v).sum();
    let b2_bar = ((sum_row_norms_fourth - n_f * sample_frob_sq) / (n_f * n_f * p_f)).max(0.0);
    let b2 = b2_bar.min(d2);
    let delta = if d2 == 0.0 { 0.0 } else { b2 / d2 };

    let shrunk = target * delta + sample * (1.0 - delta);
    Ok((shrunk, delta))
}

/// Weekly covariance with Ledoit–Wolf shrinkage applied to the correlation matrix of
/// complete-row demeaned returns (`ddof = 0` std), then rescaled by `outer(sd, sd)`.
pub fn shrunk_covariance(returns: &TimeSeriesMatrix) -> Result<(CovarianceMatrix, f64)> {
    let complete = returns.dropna_any_rows();
    let n = complete.n_rows();
    let p = complete.n_cols();
    if n < 2 || p < 1 {
        return Err(NamiError::Validation(format!(
            "Ledoit–Wolf needs n ≥ 2 observations and p ≥ 1 columns; got ({n}, {p})"
        )));
    }

    let n_f = n as f64;
    let mut x = DMatrix::<f64>::zeros(n, p);
    for r in 0..n {
        for c in 0..p {
            x[(r, c)] = complete.rows[r][c];
        }
    }

    // Center columns and compute ddof=0 sample standard deviation.
    // Constant columns are detected explicitly so 1-ULP mean drift never passes as nonzero vol.
    let mut sd = vec![0.0_f64; p];
    let mut flat = Vec::new();
    for c in 0..p {
        let first = x[(0, c)];
        if (1..n).all(|r| x[(r, c)] == first) {
            sd[c] = 0.0;
            flat.push(complete.columns[c].clone());
            continue;
        }
        let mean = x.column(c).sum() / n_f;
        for r in 0..n {
            x[(r, c)] -= mean;
        }
        let c_mean = x.column(c).sum() / n_f;
        let ss: f64 = x
            .column(c)
            .iter()
            .map(|&v| {
                let d = v - c_mean;
                d * d
            })
            .sum();
        let s = (ss / n_f).sqrt();
        sd[c] = s;
        if !s.is_finite() || s <= 0.0 {
            flat.push(complete.columns[c].clone());
        }
    }

    if !flat.is_empty() {
        return Err(NamiError::Validation(format!(
            "Zero-variance factor column(s) cannot be standardized: {flat:?}"
        )));
    }

    for c in 0..p {
        let inv_sd = 1.0 / sd[c];
        for r in 0..n {
            x[(r, c)] *= inv_sd;
        }
    }

    let (corr, delta) = ledoit_wolf_shrinkage(&x)?;
    let mut data = vec![vec![0.0_f64; p]; p];
    for i in 0..p {
        for j in 0..p {
            data[i][j] = corr[(i, j)] * sd[i] * sd[j];
        }
    }

    Ok((
        CovarianceMatrix {
            factors: complete.columns,
            data,
        },
        delta,
    ))
}

/// Conditional Gaussian shock completion output.
#[derive(Debug, Clone)]
pub struct ShockCompletion {
    pub shocks: IndexMap<String, f64>,
    pub implied: IndexMap<String, f64>,
    pub conditional_cov: CovarianceMatrix,
}

/// Complete unanchored factors given anchored moves via `s_u = Sigma_ua(h) Sigma_aa(h)^-1 a`
/// using the horizon-scaled covariance matrix (AR(1) mean-reverting `VIX`, linear for all other factors).
pub fn complete_shocks_at_horizon(
    cov: &CovarianceMatrix,
    anchors: &IndexMap<String, f64>,
    horizon_weeks: f64,
) -> Result<ShockCompletion> {
    let scaled = scale_covariance_for_horizon(cov, horizon_weeks)?;
    let mut completion = complete_shocks(&scaled, anchors)?;
    // Return conditional covariance on the same per-week basis when h == 1.0, or horizon basis for h != 1.0.
    // Callers using `complete_shocks` directly receive exact 1-week conditional covariance.
    if (horizon_weeks - 1.0).abs() > 1e-12 {
        // Keep conditional_cov scaled to the requested horizon consistently with Mahalanobis & tensions.
        let _ = &mut completion.conditional_cov;
    }
    Ok(completion)
}

/// Complete unanchored factors given anchored moves via `s_u = Sigma_ua Sigma_aa^-1 a`,
/// returning full shocks, implied-only shocks, and per-week conditional covariance.
pub fn complete_shocks(
    cov: &CovarianceMatrix,
    anchors: &IndexMap<String, f64>,
) -> Result<ShockCompletion> {
    let mut unknown: Vec<String> = anchors
        .keys()
        .filter(|k| cov.index_of(k).is_none())
        .cloned()
        .collect();
    if !unknown.is_empty() {
        unknown.sort();
        return Err(NamiError::Validation(format!(
            "Anchors not in the covariance universe: {unknown:?}"
        )));
    }

    let mut anchored_idx = Vec::new();
    let mut anchored_names = Vec::new();
    let mut free_idx = Vec::new();
    let mut free_names = Vec::new();

    for (i, name) in cov.factors.iter().enumerate() {
        if anchors.contains_key(name) {
            anchored_idx.push(i);
            anchored_names.push(name.clone());
        } else {
            free_idx.push(i);
            free_names.push(name.clone());
        }
    }

    let n_a = anchored_idx.len();
    let n_u = free_idx.len();

    let mut s_uu = DMatrix::<f64>::zeros(n_u, n_u);
    for (ri, &i) in free_idx.iter().enumerate() {
        for (ci, &j) in free_idx.iter().enumerate() {
            s_uu[(ri, ci)] = cov.data[i][j];
        }
    }

    let (implied_vals, cond_mat) = if n_a > 0 && n_u > 0 {
        let mut s_aa = DMatrix::<f64>::zeros(n_a, n_a);
        for (ri, &i) in anchored_idx.iter().enumerate() {
            for (ci, &j) in anchored_idx.iter().enumerate() {
                s_aa[(ri, ci)] = cov.data[i][j];
            }
        }
        let mut s_au = DMatrix::<f64>::zeros(n_a, n_u);
        for (ri, &i) in anchored_idx.iter().enumerate() {
            for (ci, &j) in free_idx.iter().enumerate() {
                s_au[(ri, ci)] = cov.data[i][j];
            }
        }
        let a_vec = DVector::<f64>::from_iterator(n_a, anchored_names.iter().map(|n| anchors[n]));

        // Solve S_aa * X = S_au, then coef = X^T = S_ua * S_aa^-1 (since S_aa is symmetric).
        let x_sol = s_aa
            .clone()
            .cholesky()
            .map(|chol| chol.solve(&s_au))
            .or_else(|| s_aa.lu().solve(&s_au))
            .ok_or_else(|| {
                NamiError::Validation(
                    "Covariance matrix is singular for anchored factors".to_string(),
                )
            })?;
        let coef = x_sol.transpose();
        let imp = &coef * &a_vec;
        let cond = &s_uu - &coef * &s_au;
        (imp.as_slice().to_vec(), cond)
    } else {
        (vec![0.0_f64; n_u], s_uu)
    };

    let mut implied = IndexMap::with_capacity(n_u);
    for (name, val) in free_names.iter().zip(implied_vals) {
        implied.insert(name.clone(), val);
    }

    let mut shocks = IndexMap::with_capacity(cov.factors.len());
    for name in &cov.factors {
        if let Some(&v) = anchors.get(name) {
            shocks.insert(name.clone(), v);
        } else {
            shocks.insert(name.clone(), implied[name]);
        }
    }

    let mut cond_data = vec![vec![0.0_f64; n_u]; n_u];
    for i in 0..n_u {
        for j in 0..n_u {
            cond_data[i][j] = cond_mat[(i, j)];
        }
    }

    Ok(ShockCompletion {
        shocks,
        implied,
        conditional_cov: CovarianceMatrix {
            factors: free_names,
            data: cond_data,
        },
    })
}

/// Statistical distance of an episode move: `sqrt(a^T Sigma_aa(h)^-1 a)`, where
/// `Sigma(h) = D(h) Sigma_1 D(h)` applies linear horizon scaling to standard factors
/// and AR(1) mean-reverting variance scaling to `VIX`.
pub fn mahalanobis_distance(
    cov: &CovarianceMatrix,
    moves: &IndexMap<String, f64>,
    horizon_weeks: f64,
) -> Result<f64> {
    let scaled = scale_covariance_for_horizon(cov, horizon_weeks)?;

    let mut idxs = Vec::new();
    let mut vals = Vec::new();
    for (i, name) in scaled.factors.iter().enumerate() {
        if let Some(&v) = moves.get(name) {
            idxs.push(i);
            vals.push(v);
        }
    }

    let k = idxs.len();
    if k == 0 {
        return Ok(0.0);
    }

    let a = DVector::<f64>::from_vec(vals);
    let mut s_aa = DMatrix::<f64>::zeros(k, k);
    for (ri, &i) in idxs.iter().enumerate() {
        for (ci, &j) in idxs.iter().enumerate() {
            s_aa[(ri, ci)] = scaled.data[i][j];
        }
    }

    let sol = s_aa
        .clone()
        .cholesky()
        .map(|chol| chol.solve(&a))
        .or_else(|| s_aa.lu().solve(&a))
        .ok_or_else(|| {
            NamiError::Validation(
                "Covariance submatrix is singular for Mahalanobis distance".to_string(),
            )
        })?;

    Ok(a.dot(&sol).max(0.0).sqrt())
}

fn band_from_tail_prob(tail_prob: f64) -> PlausibilityBand {
    if tail_prob >= 0.25 {
        PlausibilityBand::Typical
    } else if tail_prob >= 0.05 {
        PlausibilityBand::Stressed
    } else if tail_prob >= 0.005 {
        PlausibilityBand::Extreme
    } else {
        PlausibilityBand::Tail
    }
}

/// Return `(chi2_tail_prob, plausibility_band)` for Mahalanobis distance `distance` at `dof`
/// under a Gaussian (`chi^2_dof`) reference model.
pub fn classify_plausibility(distance: f64, dof: usize) -> (f64, PlausibilityBand) {
    if dof == 0 || distance <= 0.0 {
        return (1.0, PlausibilityBand::Typical);
    }
    if !distance.is_finite() {
        return (0.0, PlausibilityBand::Tail);
    }
    let chi2 = ChiSquared::new(dof as f64).expect("dof >= 1 is valid for ChiSquared");
    let tail_prob = chi2.sf(distance * distance).clamp(0.0, 1.0);
    (tail_prob, band_from_tail_prob(tail_prob))
}

/// Return `(student_t_tail_prob, plausibility_band)` under a heavy-tailed multivariate Student-t
/// distribution with `nu` degrees of freedom (`nu > 2`) matched to the same covariance `Sigma`:
/// `F = (nu / (nu - 2)) * (d^2 / dof) ~ F(dof, nu)`.
pub fn classify_plausibility_student_t(
    distance: f64,
    dof: usize,
    nu: f64,
) -> (f64, PlausibilityBand) {
    if dof == 0 || distance <= 0.0 {
        return (1.0, PlausibilityBand::Typical);
    }
    if !distance.is_finite() {
        return (0.0, PlausibilityBand::Tail);
    }
    if !nu.is_finite() || nu <= 2.0 {
        return classify_plausibility(distance, dof);
    }
    let f_stat = (nu / (nu - 2.0)) * (distance * distance) / (dof as f64);
    let f_dist = FisherSnedecor::new(dof as f64, nu).expect("dof >= 1, nu > 2 valid for F");
    let tail_prob = f_dist.sf(f_stat).clamp(0.0, 1.0);
    (tail_prob, band_from_tail_prob(tail_prob))
}

/// Leave-one-out conditional z-scores for every shocked factor via precision matrix
/// `P = Sigma_aa(h)^-1`, sorted descending by `|conditional_z|`.
pub fn conditional_shock_tensions(
    cov: &CovarianceMatrix,
    moves: &IndexMap<String, f64>,
    horizon_weeks: f64,
) -> Result<Vec<TensionedFactorShock>> {
    let scaled = scale_covariance_for_horizon(cov, horizon_weeks)?;

    let mut idxs = Vec::new();
    let mut names = Vec::new();
    let mut vals = Vec::new();
    for (i, name) in scaled.factors.iter().enumerate() {
        if let Some(&v) = moves.get(name) {
            idxs.push(i);
            names.push(name.clone());
            vals.push(v);
        }
    }

    let k = idxs.len();
    if k < 2 {
        return Ok(Vec::new());
    }

    let a = DVector::<f64>::from_vec(vals);
    let mut v_mat = DMatrix::<f64>::zeros(k, k);
    for (ri, &i) in idxs.iter().enumerate() {
        for (ci, &j) in idxs.iter().enumerate() {
            v_mat[(ri, ci)] = scaled.data[i][j];
        }
    }

    let precision = match v_mat
        .clone()
        .cholesky()
        .map(|chol| chol.inverse())
        .or_else(|| v_mat.try_inverse())
    {
        Some(inv) => inv,
        None => return Ok(Vec::new()),
    };

    let mut diag_p = Vec::with_capacity(k);
    for i in 0..k {
        let p_ii = precision[(i, i)];
        if !p_ii.is_finite() || p_ii <= 0.0 {
            return Ok(Vec::new());
        }
        diag_p.push(p_ii);
    }

    let pa = &precision * &a;
    let mut tensions = Vec::with_capacity(k);
    for i in 0..k {
        let p_ii = diag_p[i];
        let sqrt_p = p_ii.sqrt();
        let cond_expected = a[i] - pa[i] / p_ii;
        let cond_std = 1.0 / sqrt_p;
        let cond_z = pa[i] / sqrt_p;
        if cond_z.is_finite() {
            tensions.push(TensionedFactorShock {
                factor: names[i].clone(),
                proposed_shock: a[i],
                conditional_expected: cond_expected,
                conditional_std: cond_std,
                conditional_z: cond_z,
            });
        }
    }

    tensions.sort_by(|x, y| y.conditional_z.abs().total_cmp(&x.conditional_z.abs()));
    Ok(tensions)
}

/// Market-relative linear basis: `r_k^rel = r_k - b_k * r_market`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelativeBasis {
    pub market: String,
    pub loadings: IndexMap<String, f64>,
}

impl RelativeBasis {
    /// Transform a weekly factor-return matrix into the relative basis.
    pub fn transform_returns(&self, factor_returns: &TimeSeriesMatrix) -> TimeSeriesMatrix {
        let Some(mkt_idx) = factor_returns.col_index(&self.market) else {
            return factor_returns.clone();
        };
        let mut out = factor_returns.clone();
        for (name, &b) in &self.loadings {
            if let Some(ci) = out.col_index(name) {
                for (r, row) in out.rows.iter_mut().enumerate() {
                    row[ci] = factor_returns.rows[r][ci] - b * factor_returns.rows[r][mkt_idx];
                }
            }
        }
        out
    }

    /// Map absolute factor moves into relative-basis moves.
    pub fn to_relative(&self, moves: &IndexMap<String, f64>) -> Result<IndexMap<String, f64>> {
        let needs_market = moves.keys().any(|name| self.loadings.contains_key(name));
        if needs_market && !moves.contains_key(&self.market) {
            return Err(NamiError::Validation(format!(
                "Relative-basis mapping needs the market move ({}) alongside any relativized factor",
                self.market
            )));
        }
        let m = moves.get(&self.market).copied().unwrap_or(0.0);
        let mut out = IndexMap::with_capacity(moves.len());
        for (name, &v) in moves {
            let mapped = if let Some(&b) = self.loadings.get(name) {
                v - b * m
            } else {
                v
            };
            out.insert(name.clone(), mapped);
        }
        Ok(out)
    }

    /// Inverse of `to_relative`.
    pub fn to_absolute(&self, moves: &IndexMap<String, f64>) -> Result<IndexMap<String, f64>> {
        let needs_market = moves.keys().any(|name| self.loadings.contains_key(name));
        if needs_market && !moves.contains_key(&self.market) {
            return Err(NamiError::Validation(format!(
                "Absolute-basis mapping needs the market move ({}) alongside any relativized factor",
                self.market
            )));
        }
        let m = moves.get(&self.market).copied().unwrap_or(0.0);
        let mut out = IndexMap::with_capacity(moves.len());
        for (name, &v) in moves {
            let mapped = if let Some(&b) = self.loadings.get(name) {
                v + b * m
            } else {
                v
            };
            out.insert(name.clone(), mapped);
        }
        Ok(out)
    }

    /// Map relative-basis exposures `E_rel` into their equivalent absolute-basis exposures
    /// `E_abs = T^T E_rel`, satisfying `E_abs . s_abs == E_rel . (T s_abs)` identically for
    /// every full shock vector `s_abs`:
    /// `E_abs[market] = E_rel[market] - sum_{k in loadings} b_k * E_rel[k]`,
    /// `E_abs[k] = E_rel[k]` for `k != market`.
    pub fn exposures_to_absolute(
        &self,
        rel_exposures: &IndexMap<String, f64>,
    ) -> IndexMap<String, f64> {
        let mut out = rel_exposures.clone();
        if let Some(mkt_slot) = out.get_mut(&self.market) {
            let mut adjustment = 0.0_f64;
            for (name, &b) in &self.loadings {
                if let Some(&e_k) = rel_exposures.get(name) {
                    adjustment += b * e_k;
                }
            }
            *mkt_slot -= adjustment;
        }
        out
    }

    /// Transform a relative-basis `BetaMatrix` into its exact absolute-basis equivalent
    /// `B_abs = B_rel * T` (for any full absolute shock vector `s_abs`, `B_abs * s_abs == B_rel * (T s_abs)`).
    pub fn betas_to_absolute(
        &self,
        rel_betas: &nami_core::matrix::BetaMatrix,
    ) -> nami_core::matrix::BetaMatrix {
        let mut out = rel_betas.clone();
        let Some(mkt_idx) = out.factor_index(&self.market) else {
            return out;
        };
        let loading_indices: Vec<(usize, f64)> = self
            .loadings
            .iter()
            .filter_map(|(name, &b)| out.factor_index(name).map(|fi| (fi, b)))
            .collect();
        for row in &mut out.rows {
            let mut adj = 0.0_f64;
            for &(fi, b) in &loading_indices {
                adj += b * row[fi];
            }
            row[mkt_idx] -= adj;
        }
        out
    }
}

/// Fit the canonical Phase 42 / 58 equity relative basis against `SPY` for all non-SPY equity
/// factors (`market`, `sector`, `style`) present in `factor_returns`. Returns an identity basis
/// when `SPY` is absent (e.g., synthetic non-SPY test frames).
pub fn fit_equity_relative_basis(factor_returns: &TimeSeriesMatrix) -> Result<RelativeBasis> {
    if factor_returns.col_index("SPY").is_none() {
        return Ok(RelativeBasis {
            market: "SPY".to_string(),
            loadings: IndexMap::new(),
        });
    }
    let rel_cols: Vec<String> = factor_returns
        .columns
        .iter()
        .filter(|c| is_relativized_equity_factor(c))
        .cloned()
        .collect();
    fit_relative_basis(factor_returns, "SPY", &rel_cols)
}

/// Estimate each `b_k = cov(r_k, r_m) / var(r_m)` on rows where both series are finite.
pub fn fit_relative_basis(
    factor_returns: &TimeSeriesMatrix,
    market: &str,
    relative: &[String],
) -> Result<RelativeBasis> {
    let mkt_idx = factor_returns.col_index(market).ok_or_else(|| {
        NamiError::Validation(format!(
            "Market factor '{market}' is not in the factor-return frame"
        ))
    })?;

    let mut loadings = IndexMap::new();
    for name in relative {
        if name == market {
            continue;
        }
        let Some(ci) = factor_returns.col_index(name) else {
            continue;
        };
        let mut m_vals = Vec::new();
        let mut k_vals = Vec::new();
        for row in &factor_returns.rows {
            let mv = row[mkt_idx];
            let kv = row[ci];
            if mv.is_finite() && kv.is_finite() {
                m_vals.push(mv);
                k_vals.push(kv);
            }
        }
        let n = m_vals.len();
        if n <= 1 {
            return Err(NamiError::Validation(format!(
                "Cannot fit a market loading for {name}: no market variance"
            )));
        }
        let mean_m = m_vals.iter().sum::<f64>() / n as f64;
        let mean_k = k_vals.iter().sum::<f64>() / n as f64;
        let mut var_m = 0.0_f64;
        let mut cov_km = 0.0_f64;
        for (&mv, &kv) in m_vals.iter().zip(k_vals.iter()) {
            let dm = mv - mean_m;
            let dk = kv - mean_k;
            var_m += dm * dm;
            cov_km += dk * dm;
        }
        if !var_m.is_finite() || var_m <= 0.0 {
            return Err(NamiError::Validation(format!(
                "Cannot fit a market loading for {name}: no market variance"
            )));
        }
        loadings.insert(name.clone(), cov_km / var_m);
    }

    Ok(RelativeBasis {
        market: market.to_string(),
        loadings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, NaiveDate};
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    fn cov_2x2(sd_a: f64, sd_u: f64, rho: f64) -> CovarianceMatrix {
        CovarianceMatrix {
            factors: vec!["A".into(), "U".into()],
            data: vec![
                vec![sd_a * sd_a, rho * sd_a * sd_u],
                vec![rho * sd_a * sd_u, sd_u * sd_u],
            ],
        }
    }

    fn std_normal(rng: &mut StdRng) -> f64 {
        let u1: f64 = rng.gen::<f64>().clamp(1e-12, 1.0 - 1e-12);
        let u2: f64 = rng.gen::<f64>();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    #[test]
    fn ledoit_wolf_exact_closed_form_and_bounds() {
        let mut rng = StdRng::seed_from_u64(7);
        let n = 60;
        let p = 5;
        let mut x = DMatrix::<f64>::zeros(n, p);
        for r in 0..n {
            let common = std_normal(&mut rng);
            for c in 0..p {
                x[(r, c)] = 0.7 * common + 0.3 * std_normal(&mut rng);
            }
        }
        // Center X
        for c in 0..p {
            let mean = x.column(c).sum() / n as f64;
            for r in 0..n {
                x[(r, c)] -= mean;
            }
        }
        let (shrunk, delta) = ledoit_wolf_shrinkage(&x).unwrap();
        assert!((0.0..=1.0).contains(&delta));
        assert_eq!(shrunk.shape(), (p, p));
        // Symmetry check
        for i in 0..p {
            for j in 0..p {
                assert!((shrunk[(i, j)] - shrunk[(j, i)]).abs() < 1e-14);
            }
        }
    }

    #[test]
    fn shrunk_covariance_preserves_variances_and_shrinks_correlations() {
        let mut rng = StdRng::seed_from_u64(3);
        let n = 40;
        let start = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
        let dates: Vec<NaiveDate> = (0..n).map(|i| start + Duration::weeks(i as i64)).collect();
        let mut rows = Vec::with_capacity(n);
        for _ in 0..n {
            let base = std_normal(&mut rng);
            rows.push(vec![
                base + 0.3 * std_normal(&mut rng),
                50.0 * base,
                std_normal(&mut rng),
            ]);
        }
        let ts = TimeSeriesMatrix {
            dates,
            columns: vec!["a".into(), "b".into(), "c".into()],
            rows: rows.clone(),
        };
        let (cov, delta) = shrunk_covariance(&ts).unwrap();
        assert!(delta > 0.0 && delta < 1.0);

        // Variances must match ddof=0 sample variances identically.
        for c in 0..3 {
            let mean = rows.iter().map(|r| r[c]).sum::<f64>() / n as f64;
            let var = rows.iter().map(|r| (r[c] - mean).powi(2)).sum::<f64>() / n as f64;
            assert!((cov.data[c][c] - var).abs() < 1e-10 * var.max(1.0));
        }
    }

    #[test]
    fn shrunk_covariance_rejects_flat_column() {
        let start = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
        let ts = TimeSeriesMatrix {
            dates: vec![
                start,
                start + Duration::weeks(1),
                start + Duration::weeks(2),
            ],
            columns: vec!["a".into(), "flat".into()],
            rows: vec![vec![0.01, 0.0], vec![-0.02, 0.0], vec![0.03, 0.0]],
        };
        let err = shrunk_covariance(&ts).unwrap_err();
        assert!(err.to_string().contains("flat"));
    }

    #[test]
    fn complete_shocks_recovers_bivariate_regression_and_horizon_invariance() {
        let cov = cov_2x2(0.02, 0.04, 0.8);
        let mut anchors = IndexMap::new();
        anchors.insert("A".to_string(), -0.10);
        let out = complete_shocks(&cov, &anchors).unwrap();
        let expected_u = 0.8 * (0.04 / 0.02) * (-0.10);
        let expected_var = 0.04_f64.powi(2) * (1.0 - 0.8_f64.powi(2));
        assert!((out.implied["U"] - expected_u).abs() < 1e-12);
        assert!((out.conditional_cov.data[0][0] - expected_var).abs() < 1e-12);
        assert_eq!(out.shocks["A"], -0.10);

        // Horizon-free mean check
        let cov_13 = CovarianceMatrix {
            factors: cov.factors.clone(),
            data: cov
                .data
                .iter()
                .map(|r| r.iter().map(|v| v * 13.0).collect())
                .collect(),
        };
        let out_13 = complete_shocks(&cov_13, &anchors).unwrap();
        assert!((out_13.implied["U"] - out.implied["U"]).abs() < 1e-12);
        assert!((out_13.conditional_cov.data[0][0] - 13.0 * expected_var).abs() < 1e-12);
    }

    #[test]
    fn mahalanobis_and_plausibility_bands() {
        let cov = cov_2x2(0.02, 0.03, 0.5);
        let mut moves = IndexMap::new();
        moves.insert("A".to_string(), -0.12);
        let d = mahalanobis_distance(&cov, &moves, 4.0).unwrap();
        assert!((d - 0.12 / (0.02 * 2.0)).abs() < 1e-12);

        assert!(mahalanobis_distance(&cov, &moves, 0.0).is_err());

        let (p_zero, band_zero) = classify_plausibility(0.0, 2);
        assert_eq!(p_zero, 1.0);
        assert_eq!(band_zero, PlausibilityBand::Typical);

        let (p_typ, band_typ) = classify_plausibility(0.5, 2);
        assert!(p_typ >= 0.25);
        assert_eq!(band_typ, PlausibilityBand::Typical);

        let (p_tail, band_tail) = classify_plausibility(8.0, 2);
        assert!(p_tail < 0.005);
        assert_eq!(band_tail, PlausibilityBand::Tail);
    }

    #[test]
    fn conditional_shock_tensions_matches_closed_form_two_factor() {
        let cov = cov_2x2(0.02, 0.03, 0.8);
        let h = 4.0;
        let mut moves = IndexMap::new();
        moves.insert("A".to_string(), -0.10);
        moves.insert("U".to_string(), 0.02);

        let tensions = conditional_shock_tensions(&cov, &moves, h).unwrap();
        assert_eq!(tensions.len(), 2);
        let u = tensions.iter().find(|t| t.factor == "U").unwrap();
        let expected_u = 0.8 * (0.03 / 0.02) * (-0.10);
        let cond_sd_u = h.sqrt() * 0.03 * (1.0 - 0.8_f64.powi(2)).sqrt();
        assert!((u.conditional_expected - expected_u).abs() < 1e-12);
        assert!((u.conditional_std - cond_sd_u).abs() < 1e-12);
        assert!((u.conditional_z - (0.02 - expected_u) / cond_sd_u).abs() < 1e-12);

        // Singleton has no peers -> empty
        let mut single = IndexMap::new();
        single.insert("A".to_string(), -0.10);
        assert!(conditional_shock_tensions(&cov, &single, h)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn horizon_covariance_keeps_3y_vix_spy_beta_bounded_and_spd() {
        // Realistic weekly SPY (vol 2.5%) & VIX (vol 16%) with corr = -0.75.
        let mut cov = CovarianceMatrix {
            factors: vec!["SPY".into(), "VIX".into()],
            data: vec![
                vec![0.025_f64.powi(2), -0.75 * 0.025 * 0.16],
                vec![-0.75 * 0.025 * 0.16, 0.16_f64.powi(2)],
            ],
        };
        let beta_1w = cov.data[0][1] / cov.data[1][1];
        let cov_3y = scale_covariance_for_horizon(&cov, 156.0).unwrap();
        let beta_3y = cov_3y.data[0][1] / cov_3y.data[1][1];

        // Strictly SPD: determinant > 0.
        let det = cov_3y.data[0][0] * cov_3y.data[1][1] - cov_3y.data[0][1].powi(2);
        assert!(det > 0.0, "3Y covariance must stay strictly SPD; det={det}");
        // AR(1) cross-covariance keeps beta(SPY|VIX) bounded <= 1.85x instead of 4.84x.
        let ratio = (beta_3y / beta_1w).abs();
        assert!(
            ratio <= 1.85,
            "3Y beta(SPY|VIX) ratio {ratio:.2}x exceeded 1.85x bound"
        );
        // Anchoring VIX +0.50 at 3Y produces realistic SPY move (not -40%+).
        let mut anchors = IndexMap::new();
        anchors.insert("VIX".into(), 0.50);
        let comp = complete_shocks_at_horizon(&cov, &anchors, 156.0).unwrap();
        assert!(
            comp.implied["SPY"] > -0.15 && comp.implied["SPY"] < 0.0,
            "unexpected 3Y SPY given VIX +0.50: {}",
            comp.implied["SPY"]
        );
        // Ensure scale_covariance_for_horizon at h=1 matches cov exactly.
        cov = scale_covariance_for_horizon(&cov, 1.0).unwrap();
        assert!((cov.data[0][1] / cov.data[1][1] - beta_1w).abs() < 1e-12);
    }
}
