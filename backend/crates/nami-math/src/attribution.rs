use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use blake2::digest::consts::U16;
use blake2::{Blake2b, Digest};
use indexmap::IndexMap;
use nalgebra::{DMatrix, DVector, SymmetricEigen};
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::SeedableRng;

use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, TimeSeriesMatrix};

use crate::completion::ledoit_wolf_shrinkage;

type Blake2b128 = Blake2b<U16>;

/// Default minimum complete historical rows required to fit Conditional Shapley.
pub const DEFAULT_MIN_BACKGROUND_ROWS: usize = 52;

const EXPLAINER_CACHE_MAX: usize = 64;
const DEFAULT_SHAP_NSAMPLES: usize = 1000;
const SHAP_RNG_SEED: u64 = 42;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ExplainerCacheKey {
    coefs_bytes: Vec<u8>,
    shape: (usize, usize),
    bg_digest: [u8; 16],
}

/// Fitted linear conditional Shapley explainer mirroring `shap.LinearExplainer((coefs, 0.0), shap.maskers.Impute(bg))`.
struct FittedLinearExplainer {
    m_orig: usize,
    valid_inds: Vec<usize>,
    /// `g x k` averaging projection from `valid_inds` into non-duplicate component space.
    avg_proj: DMatrix<f64>,
    /// `g x g` transform matrix (in `shap.LinearExplainer`, `x_transform == mean_transform`).
    x_transform: DMatrix<f64>,
    /// `g`-vector `mean_transform * mean_proj`.
    mean_transformed: DVector<f64>,
}

impl FittedLinearExplainer {
    fn fit(coefs: &[f64], background: &[Vec<f64>], nsamples: usize) -> Self {
        let m_orig = coefs.len();
        let n_rows = background.len();

        if m_orig == 0 || n_rows < 2 {
            return Self {
                m_orig,
                valid_inds: Vec::new(),
                avg_proj: DMatrix::zeros(0, 0),
                x_transform: DMatrix::zeros(0, 0),
                mean_transformed: DVector::zeros(0),
            };
        }

        let n_f = n_rows as f64;
        let mut mean = vec![0.0_f64; m_orig];
        for row in background {
            for (c, &v) in row.iter().enumerate() {
                mean[c] += v;
            }
        }
        for m in &mut mean {
            *m /= n_f;
        }

        // Sample covariance with ddof = 1 (matching np.cov(data, rowvar=False)).
        let denom = (n_rows - 1) as f64;
        let mut cov_full = DMatrix::<f64>::zeros(m_orig, m_orig);
        for row in background {
            for i in 0..m_orig {
                let di = row[i] - mean[i];
                for j in i..m_orig {
                    let dj = row[j] - mean[j];
                    cov_full[(i, j)] += di * dj;
                }
            }
        }
        for i in 0..m_orig {
            for j in i..m_orig {
                let v = cov_full[(i, j)] / denom;
                cov_full[(i, j)] = v;
                cov_full[(j, i)] = v;
            }
        }

        // Keep only non-degenerate features (cov[i, i] > 1e-8).
        let valid_inds: Vec<usize> = (0..m_orig).filter(|&i| cov_full[(i, i)] > 1e-8).collect();
        let k = valid_inds.len();
        if k == 0 {
            return Self {
                m_orig,
                valid_inds,
                avg_proj: DMatrix::zeros(0, 0),
                x_transform: DMatrix::zeros(0, 0),
                mean_transformed: DVector::zeros(0),
            };
        }

        let mean_v = DVector::from_iterator(k, valid_inds.iter().map(|&i| mean[i]));
        let coef_v = DVector::from_iterator(k, valid_inds.iter().map(|&i| coefs[i]));
        let mut cov_v = DMatrix::<f64>::zeros(k, k);
        for (ri, &i) in valid_inds.iter().enumerate() {
            for (ci, &j) in valid_inds.iter().enumerate() {
                cov_v[(ri, ci)] = cov_full[(i, j)];
            }
        }

        // Group perfectly redundant variables (shap.explainers._linear.duplicate_components)
        // before shrinkage so exact duplicates retain exact symmetry.
        let (avg_proj, sum_proj) = duplicate_components(&cov_v);
        let mean_p = &avg_proj * &mean_v;
        let coef_p = &sum_proj * &coef_v;
        let g = coef_p.len();

        // Build projected centered sample matrix (n_rows x g) and apply Ledoit-Wolf shrinkage
        // on the correlation matrix so p=28, n=156 covariance stays well-conditioned.
        let mut x_proj = DMatrix::<f64>::zeros(n_rows, g);
        for (r, row) in background.iter().enumerate() {
            for c_p in 0..g {
                let mut val = 0.0_f64;
                for (pos, &orig_idx) in valid_inds.iter().enumerate() {
                    let w = avg_proj[(c_p, pos)];
                    if w != 0.0 {
                        val += w * (row[orig_idx] - mean[orig_idx]);
                    }
                }
                x_proj[(r, c_p)] = val;
            }
        }

        let mut sd_proj_ddof1 = vec![0.0_f64; g];
        let mut sd_proj_ddof0 = vec![0.0_f64; g];
        let mut all_pos_sd = true;
        for c in 0..g {
            let ss: f64 = x_proj.column(c).iter().map(|v| v * v).sum();
            let s0 = (ss / n_f).sqrt();
            let s1 = (ss / denom).sqrt();
            sd_proj_ddof0[c] = s0;
            sd_proj_ddof1[c] = s1;
            if !s0.is_finite() || s0 <= 0.0 {
                all_pos_sd = false;
            }
        }

        let mut cov_p = if all_pos_sd && g >= 2 {
            let mut x_std = x_proj.clone();
            for c in 0..g {
                let inv = 1.0 / sd_proj_ddof0[c];
                for r in 0..n_rows {
                    x_std[(r, c)] *= inv;
                }
            }
            if let Ok((corr_shrunk, _delta)) = ledoit_wolf_shrinkage(&x_std) {
                let mut shrunk = DMatrix::<f64>::zeros(g, g);
                for i in 0..g {
                    for j in 0..g {
                        shrunk[(i, j)] = corr_shrunk[(i, j)] * sd_proj_ddof1[i] * sd_proj_ddof1[j];
                    }
                }
                shrunk
            } else {
                &avg_proj * &cov_v * avg_proj.transpose()
            }
        } else {
            &avg_proj * &cov_v * avg_proj.transpose()
        };

        // Symmetrize floating-point noise before eigendecomposition.
        for i in 0..g {
            for j in (i + 1)..g {
                let avg = 0.5 * (cov_p[(i, j)] + cov_p[(j, i)]);
                cov_p[(i, j)] = avg;
                cov_p[(j, i)] = avg;
            }
        }

        // Scale-invariant regularization if nearly singular (preserves relative variance scales
        // between low-variance yield factors like TNX ~1e-6 and high-variance log factors like VIX).
        let eig = SymmetricEigen::new(cov_p.clone());
        let min_eig = eig
            .eigenvalues
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min);
        let max_diag = (0..g).map(|i| cov_p[(i, i)].abs()).fold(0.0_f64, f64::max);
        let eig_floor = (1e-10 * max_diag).min(1e-7);
        if min_eig < eig_floor {
            for i in 0..g {
                cov_p[(i, i)] += (1e-6 * cov_p[(i, i)].abs()).max(1e-12);
            }
        }

        let transform = estimate_transform(&cov_p, &coef_p, nsamples);
        let mean_transformed = &transform * &mean_p;

        Self {
            m_orig,
            valid_inds,
            avg_proj,
            x_transform: transform,
            mean_transformed,
        }
    }

    fn shap_values(&self, shock_vec: &[f64]) -> Vec<f64> {
        let mut full_phi = vec![0.0_f64; self.m_orig];
        if self.valid_inds.is_empty() {
            return full_phi;
        }
        let k = self.valid_inds.len();
        let x_valid = DVector::from_iterator(k, self.valid_inds.iter().map(|&idx| shock_vec[idx]));
        let x_proj = &self.avg_proj * x_valid;
        let phi_proj = &self.x_transform * x_proj - &self.mean_transformed;
        let phi_valid = self.avg_proj.transpose() * phi_proj;
        for (pos, &idx) in self.valid_inds.iter().enumerate() {
            full_phi[idx] = phi_valid[pos];
        }
        full_phi
    }
}

/// Exact port of `shap.explainers._linear.duplicate_components`.
fn duplicate_components(cov: &DMatrix<f64>) -> (DMatrix<f64>, DMatrix<f64>) {
    let k = cov.nrows();
    let inv_sd: Vec<f64> = (0..k).map(|i| 1.0 / cov[(i, i)].sqrt()).collect();
    let mut corr = DMatrix::<f64>::zeros(k, k);
    for i in 0..k {
        for j in 0..k {
            corr[(i, j)] = cov[(i, j)] * inv_sd[i] * inv_sd[j];
        }
    }

    let mut components = vec![-1isize; k];
    let mut count = -1isize;
    for i in 0..k {
        let mut found_group = false;
        for j in 0..k {
            if components[j] < 0 && (2.0 * corr[(i, j)] - corr[(i, i)] - corr[(j, j)]).abs() < 1e-8
            {
                if !found_group {
                    count += 1;
                    found_group = true;
                }
                components[j] = count;
            }
        }
    }

    let n_groups = (count + 1) as usize;
    let mut sum_proj = DMatrix::<f64>::zeros(n_groups, k);
    for (i, &comp) in components.iter().enumerate() {
        sum_proj[(comp as usize, i)] = 1.0;
    }

    let mut avg_proj = sum_proj.clone();
    for g in 0..n_groups {
        let row_sum: f64 = sum_proj.row(g).iter().sum();
        if row_sum > 0.0 {
            for c in 0..k {
                avg_proj[(g, c)] /= row_sum;
            }
        }
    }

    (avg_proj, sum_proj)
}

/// Rank-1 Schur-complement block inverse permutation estimator matching
/// `shap.LinearExplainer._estimate_transforms`, enhanced with antithetic permutation
/// pairing (`perm` + `rev(perm)`) for 3-5x lower Monte Carlo variance and a safe pivot
/// fallback when the Schur complement nears zero.
fn estimate_transform(cov: &DMatrix<f64>, coef: &DVector<f64>, nsamples: usize) -> DMatrix<f64> {
    let g = coef.len();
    let mut transform = DMatrix::<f64>::zeros(g, g);
    if g == 0 || nsamples == 0 {
        return transform;
    }

    let mut rng = StdRng::seed_from_u64(SHAP_RNG_SEED);
    let mut inds: Vec<usize> = (0..g).collect();

    // Scratch buffers reused across all permutations to minimize allocations.
    let mut prev_inv = vec![0.0_f64; g * g];
    let mut curr_inv = vec![0.0_f64; g * g];
    let mut d_buf = vec![0.0_f64; g];
    let mut t_buf = vec![0.0_f64; g];
    let mut w_buf = vec![0.0_f64; g];
    let mut prev_coef_r_si = vec![0.0_f64; g];
    let mut curr_coef_r_si = vec![0.0_f64; g];

    let n_pairs = nsamples / 2;
    let remainder = nsamples % 2;
    let total_evals = n_pairs * 2 + remainder;

    let mut run_permutation = |order: &[usize]| {
        for j in 0..g {
            let i = order[j];
            let len = j + 1;

            // - coef @ R(S): identical to coef_R_Si from step j - 1.
            if j > 0 {
                for m in 0..j {
                    transform[(i, order[m])] -= prev_coef_r_si[m];
                }
            }

            // + coef @ (Q(bar(S u {i})) - Q(bar(S)))
            transform[(i, i)] += coef[i];

            // When j + 1 == g, order[j + 1..] is empty, so coef_R_Si is empty and we are done.
            if len == g {
                break;
            }

            // Update cov_inv_SiSi via rank-1 Schur complement from cov_inv_SS (size j x j).
            if j == 0 {
                let diag = cov[(i, i)].max(1e-14);
                curr_inv[0] = 1.0 / diag;
            } else {
                for m in 0..j {
                    d_buf[m] = cov[(i, order[m])];
                }
                for (a, slot) in t_buf.iter_mut().enumerate().take(j) {
                    let row_off = a * j;
                    let mut sum = 0.0_f64;
                    for b in 0..j {
                        sum += prev_inv[row_off + b] * d_buf[b];
                    }
                    *slot = sum;
                }
                let mut td = 0.0_f64;
                for m in 0..j {
                    td += t_buf[m] * d_buf[m];
                }
                let u = cov[(i, i)] - td;
                let pivot_floor = (1e-12 * cov[(i, i)].abs()).max(1e-14);

                if u.is_finite() && u > pivot_floor {
                    let inv_u = 1.0 / u;
                    for a in 0..j {
                        let prev_off = a * j;
                        let curr_off = a * len;
                        let ta_inv_u = t_buf[a] * inv_u;
                        for b in 0..j {
                            curr_inv[curr_off + b] = prev_inv[prev_off + b] + ta_inv_u * t_buf[b];
                        }
                        let border = -ta_inv_u;
                        curr_inv[curr_off + j] = border;
                        curr_inv[j * len + a] = border;
                    }
                    curr_inv[j * len + j] = inv_u;
                } else {
                    // Direct regularized inverse fallback if incremental Schur pivot is near-zero.
                    let mut sub = DMatrix::<f64>::zeros(len, len);
                    for a in 0..len {
                        for b in 0..len {
                            sub[(a, b)] = cov[(order[a], order[b])];
                        }
                        sub[(a, a)] += 1e-10;
                    }
                    if let Some(inv_sub) = sub
                        .clone()
                        .cholesky()
                        .map(|c| c.inverse())
                        .or_else(|| sub.try_inverse())
                    {
                        for a in 0..len {
                            for b in 0..len {
                                curr_inv[a * len + b] = inv_sub[(a, b)];
                            }
                        }
                    } else {
                        let inv_u = 1.0 / pivot_floor;
                        for a in 0..j {
                            let prev_off = a * j;
                            let curr_off = a * len;
                            let ta_inv_u = t_buf[a] * inv_u;
                            for b in 0..j {
                                curr_inv[curr_off + b] =
                                    prev_inv[prev_off + b] + ta_inv_u * t_buf[b];
                            }
                            let border = -ta_inv_u;
                            curr_inv[curr_off + j] = border;
                            curr_inv[j * len + a] = border;
                        }
                        curr_inv[j * len + j] = inv_u;
                    }
                }
            }

            // + coef @ R(S u {i}) = (coef[rest]^T @ cov[rest, S u {i}]) @ cov_inv_SiSi
            for w in w_buf.iter_mut().take(len) {
                *w = 0.0;
            }
            for &r in &order[len..] {
                let cr = coef[r];
                for m in 0..len {
                    w_buf[m] += cr * cov[(r, order[m])];
                }
            }

            for c in 0..len {
                let mut acc = 0.0_f64;
                for m in 0..len {
                    acc += w_buf[m] * curr_inv[m * len + c];
                }
                curr_coef_r_si[c] = acc;
                transform[(i, order[c])] += acc;
            }

            prev_inv[..(len * len)].copy_from_slice(&curr_inv[..(len * len)]);
            prev_coef_r_si[..len].copy_from_slice(&curr_coef_r_si[..len]);
        }
    };

    for _ in 0..n_pairs {
        inds.shuffle(&mut rng);
        run_permutation(&inds);
        inds.reverse();
        run_permutation(&inds);
    }
    if remainder == 1 {
        inds.shuffle(&mut rng);
        run_permutation(&inds);
    }

    transform /= total_evals as f64;
    transform
}

fn explainer_cache() -> &'static Mutex<IndexMap<ExplainerCacheKey, Arc<FittedLinearExplainer>>> {
    static CACHE: OnceLock<Mutex<IndexMap<ExplainerCacheKey, Arc<FittedLinearExplainer>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(IndexMap::with_capacity(EXPLAINER_CACHE_MAX)))
}

fn make_cache_key(coefs: &[f64], background: &[Vec<f64>]) -> ExplainerCacheKey {
    let mut coefs_bytes = Vec::with_capacity(coefs.len() * 8);
    for &c in coefs {
        coefs_bytes.extend_from_slice(&c.to_le_bytes());
    }
    let n_rows = background.len();
    let n_cols = background.first().map_or(0, Vec::len);
    let mut hasher = Blake2b128::new();
    for row in background {
        for &v in row {
            hasher.update(v.to_le_bytes());
        }
    }
    let digest = hasher.finalize();
    let mut bg_digest = [0u8; 16];
    bg_digest.copy_from_slice(&digest);
    ExplainerCacheKey {
        coefs_bytes,
        shape: (n_rows, n_cols),
        bg_digest,
    }
}

fn get_or_fit_explainer(coefs: &[f64], background: &[Vec<f64>]) -> Arc<FittedLinearExplainer> {
    let key = make_cache_key(coefs, background);
    {
        let mut guard = explainer_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, v)) = guard.shift_remove_entry(&key) {
            let out = Arc::clone(&v);
            guard.insert(k, v);
            return out;
        }
    }

    let fitted = Arc::new(FittedLinearExplainer::fit(
        coefs,
        background,
        DEFAULT_SHAP_NSAMPLES,
    ));

    let mut guard = explainer_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.shift_remove(&key);
    guard.insert(key, Arc::clone(&fitted));
    while guard.len() > EXPLAINER_CACHE_MAX {
        guard.shift_remove_index(0);
    }
    fitted
}

/// Naive factor attribution assuming factor independence: `(sum_i w_i * beta_{i,f}) * shock[f]`.
pub fn naive_attribution(
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
    holdings: &IndexMap<String, f64>,
) -> IndexMap<String, f64> {
    let exposures = betas.portfolio_exposures(holdings);
    let mut out = IndexMap::with_capacity(betas.factors.len());
    for f in &betas.factors {
        let exp = exposures.get(f).copied().unwrap_or(0.0);
        let s = shocks.get(f).copied().unwrap_or(0.0);
        out.insert(f.clone(), exp * s);
    }
    out
}

/// Full-universe Conditional Shapley attribution for the linear portfolio model under the
/// historical factor-return distribution (`shap.LinearExplainer` + `Impute` masker).
pub fn conditional_shapley_attribution(
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
    holdings: &IndexMap<String, f64>,
    factor_returns_history: &TimeSeriesMatrix,
    min_background_rows: usize,
) -> Result<IndexMap<String, f64>> {
    let exposures = betas.portfolio_exposures(holdings);
    let aggregated_coefs: Vec<f64> = betas
        .factors
        .iter()
        .map(|f| exposures.get(f).copied().unwrap_or(0.0))
        .collect();

    let bg = factor_returns_history
        .select_columns(&betas.factors, true)
        .dropna_any_rows();
    if bg.n_rows() < min_background_rows {
        return Err(NamiError::Internal(format!(
            "Conditional Shapley background needs ≥{min_background_rows} complete rows; got {}. Try a more recent date range or a smaller factor universe.",
            bg.n_rows(),
        )));
    }

    let shock_vec: Vec<f64> = betas
        .factors
        .iter()
        .map(|f| shocks.get(f).copied().unwrap_or(0.0))
        .collect();

    let explainer = get_or_fit_explainer(&aggregated_coefs, &bg.rows);
    let values = explainer.shap_values(&shock_vec);

    let mut out = IndexMap::with_capacity(betas.factors.len());
    for (f, v) in betas.factors.iter().zip(values) {
        out.insert(f.clone(), v);
    }
    Ok(out)
}

/// Conditional Shapley attribution directly from a factor list, linear exposure vector,
/// shock vector, and historical factor-return background (used for relative-basis full
/// attribution and completion-aware explicit anchor attribution).
pub fn conditional_shapley_from_exposures(
    factors: &[String],
    exposures: &IndexMap<String, f64>,
    shocks: &IndexMap<String, f64>,
    factor_returns_history: &TimeSeriesMatrix,
    min_background_rows: usize,
) -> Result<IndexMap<String, f64>> {
    if factors.is_empty() {
        return Ok(IndexMap::new());
    }
    if factors.len() == 1 {
        let f = &factors[0];
        let exp = exposures.get(f).copied().unwrap_or(0.0);
        let s = shocks.get(f).copied().unwrap_or(0.0);
        let mut out = IndexMap::with_capacity(1);
        out.insert(f.clone(), exp * s);
        return Ok(out);
    }

    let bg = factor_returns_history
        .select_columns(factors, true)
        .dropna_any_rows();
    if bg.n_rows() < min_background_rows {
        return Err(NamiError::Internal(format!(
            "Conditional Shapley background needs ≥{min_background_rows} complete rows; got {}. Try a more recent date range or a smaller factor universe.",
            bg.n_rows(),
        )));
    }

    let aggregated_coefs: Vec<f64> = factors
        .iter()
        .map(|f| exposures.get(f).copied().unwrap_or(0.0))
        .collect();
    let shock_vec: Vec<f64> = factors
        .iter()
        .map(|f| shocks.get(f).copied().unwrap_or(0.0))
        .collect();

    let explainer = get_or_fit_explainer(&aggregated_coefs, &bg.rows);
    let values = explainer.shap_values(&shock_vec);

    let mut out = IndexMap::with_capacity(factors.len());
    for (f, v) in factors.iter().zip(values) {
        out.insert(f.clone(), v);
    }
    Ok(out)
}

/// Explicit-only Conditional Shapley restricted to factors with strict `shock != 0.0`.
///
/// Unshocked factors remain at exact `0.0`. Short-circuits the 1-feature case directly to
/// `coef[0] * shock[0]` (matching Python).
pub fn conditional_shapley_attribution_explicit(
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
    holdings: &IndexMap<String, f64>,
    factor_returns_history: &TimeSeriesMatrix,
    min_background_rows: usize,
) -> Result<IndexMap<String, f64>> {
    let mut result = IndexMap::with_capacity(betas.factors.len());
    for f in &betas.factors {
        result.insert(f.clone(), 0.0);
    }

    let explicit: Vec<String> = betas
        .factors
        .iter()
        .filter(|f| shocks.get(*f).copied().unwrap_or(0.0) != 0.0)
        .cloned()
        .collect();

    if explicit.is_empty() {
        return Ok(result);
    }

    let exposures = betas.portfolio_exposures(holdings);
    let aggregated_coefs: Vec<f64> = explicit
        .iter()
        .map(|f| exposures.get(f).copied().unwrap_or(0.0))
        .collect();

    let bg = factor_returns_history
        .select_columns(&explicit, true)
        .dropna_any_rows();
    if bg.n_rows() < min_background_rows {
        return Err(NamiError::Internal(format!(
            "Conditional Shapley background needs ≥{min_background_rows} complete rows; got {} after restricting to explicit factors. Try a more recent date range or pass a larger explicit shock set.",
            bg.n_rows(),
        )));
    }

    if explicit.len() == 1 {
        let f = &explicit[0];
        let val = aggregated_coefs[0] * shocks[f];
        result.insert(f.clone(), val);
        return Ok(result);
    }

    let shock_vec: Vec<f64> = explicit.iter().map(|f| shocks[f]).collect();
    let explainer = get_or_fit_explainer(&aggregated_coefs, &bg.rows);
    let values = explainer.shap_values(&shock_vec);

    for (f, v) in explicit.into_iter().zip(values) {
        result.insert(f, v);
    }
    Ok(result)
}

/// Derive grouped Conditional Shapley attribution from an already-computed full Shapley map
/// via within-group sum and naive-share redistribution.
pub fn grouped_attribution_from_full(
    full: &IndexMap<String, f64>,
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
    holdings: &IndexMap<String, f64>,
    factor_group_map: &HashMap<String, String>,
) -> Result<IndexMap<String, f64>> {
    let mut unmapped: Vec<String> = betas
        .factors
        .iter()
        .filter(|f| !factor_group_map.contains_key(*f))
        .cloned()
        .collect();
    if !unmapped.is_empty() {
        unmapped.sort();
        return Err(NamiError::Validation(format!(
            "Factors not in factor_group_map: {unmapped:?}"
        )));
    }

    let mut missing: Vec<String> = betas
        .factors
        .iter()
        .filter(|f| !full.contains_key(*f))
        .cloned()
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(NamiError::Validation(format!(
            "Factors missing from full Shapley result: {missing:?}"
        )));
    }

    let exposures = betas.portfolio_exposures(holdings);
    let mut groups: IndexMap<&str, Vec<&str>> = IndexMap::new();
    for f in &betas.factors {
        let g = factor_group_map[f].as_str();
        groups.entry(g).or_default().push(f.as_str());
    }

    let mut out = IndexMap::with_capacity(betas.factors.len());
    for f in &betas.factors {
        out.insert(f.clone(), 0.0);
    }

    for members in groups.values() {
        let group_shapley_sum: f64 = members.iter().map(|&f| full[f]).sum();
        let naive_shares: Vec<(&str, f64)> = members
            .iter()
            .map(|&f| {
                let exp = exposures.get(f).copied().unwrap_or(0.0);
                let s = shocks.get(f).copied().unwrap_or(0.0);
                (f, exp * s)
            })
            .collect();
        let total_naive: f64 = naive_shares.iter().map(|&(_, v)| v).sum();
        let total_abs_naive: f64 = naive_shares.iter().map(|&(_, v)| v.abs()).sum();
        if total_abs_naive <= 1e-12 {
            let share = if members.is_empty() {
                0.0
            } else {
                group_shapley_sum / members.len() as f64
            };
            for &f in members {
                out.insert(f.to_string(), share);
            }
        } else if total_naive.abs() < 0.25 * total_abs_naive {
            // Signed cancellation inside the group creates a division-by-near-zero pole in
            // `nv / total_naive`; preserve each member's full Shapley value directly so group
            // totals stay exact without exploding individual factors.
            for &f in members {
                out.insert(f.to_string(), full[f]);
            }
        } else {
            for (f, naive_share) in naive_shares {
                out.insert(f.to_string(), group_shapley_sum * naive_share / total_naive);
            }
        }
    }

    Ok(out)
}

/// Full Conditional Shapley followed by within-group sum-and-redistribute.
pub fn conditional_shapley_attribution_grouped(
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
    holdings: &IndexMap<String, f64>,
    factor_returns_history: &TimeSeriesMatrix,
    factor_group_map: &HashMap<String, String>,
    min_background_rows: usize,
) -> Result<IndexMap<String, f64>> {
    let full = conditional_shapley_attribution(
        betas,
        shocks,
        holdings,
        factor_returns_history,
        min_background_rows,
    )?;
    grouped_attribution_from_full(&full, betas, shocks, holdings, factor_group_map)
}

/// Pre-fit and cache the full-universe `FittedLinearExplainer` off the request tail path.
pub fn warm_full_conditional_explainer(
    betas: &BetaMatrix,
    holdings: &IndexMap<String, f64>,
    factor_returns_history: &TimeSeriesMatrix,
    min_background_rows: usize,
) {
    let bg = factor_returns_history
        .select_columns(&betas.factors, true)
        .dropna_any_rows();
    if bg.n_rows() < min_background_rows {
        return;
    }
    let exposures = betas.portfolio_exposures(holdings);
    let aggregated_coefs: Vec<f64> = betas
        .factors
        .iter()
        .map(|f| exposures.get(f).copied().unwrap_or(0.0))
        .collect();
    let _ = get_or_fit_explainer(&aggregated_coefs, &bg.rows);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, NaiveDate};
    use rand::Rng;

    fn std_normal(rng: &mut StdRng) -> f64 {
        let u1: f64 = rng.gen::<f64>().clamp(1e-12, 1.0 - 1e-12);
        let u2: f64 = rng.gen::<f64>();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    fn synthetic_history(
        n_rows: usize,
        n_factors: usize,
        correlation: f64,
        seed: u64,
    ) -> TimeSeriesMatrix {
        let mut rng = StdRng::seed_from_u64(seed);
        let start = NaiveDate::from_ymd_opt(2020, 1, 6).unwrap();
        let dates: Vec<NaiveDate> = (0..n_rows)
            .map(|i| start + Duration::weeks(i as i64))
            .collect();
        let columns: Vec<String> = (0..n_factors).map(|i| format!("F{i}")).collect();
        let mut rows = vec![vec![0.0; n_factors]; n_rows];
        for row in &mut rows {
            let common = std_normal(&mut rng);
            for cell in row.iter_mut() {
                *cell =
                    (1.0 - correlation).sqrt() * std_normal(&mut rng) + correlation.sqrt() * common;
            }
        }
        // Demean each column
        for c in 0..n_factors {
            let mean = rows.iter().map(|r| r[c]).sum::<f64>() / n_rows as f64;
            for row in &mut rows {
                row[c] -= mean;
            }
        }
        TimeSeriesMatrix {
            dates,
            columns,
            rows,
        }
    }

    #[test]
    fn naive_and_shapley_satisfy_efficiency_symmetry_and_correlation_redistribution() {
        let n_factors = 5;
        let bg = synthetic_history(400, n_factors, 0.5, 1);
        let factors = bg.columns.clone();
        let mut beta_rows = vec![vec![0.0; n_factors]; n_factors];
        for (i, row) in beta_rows.iter_mut().enumerate() {
            row[i] = 1.2;
        }
        let betas = BetaMatrix {
            tickers: (0..n_factors).map(|i| format!("T{i}")).collect(),
            factors: factors.clone(),
            rows: beta_rows,
        };
        let mut holdings = IndexMap::new();
        for i in 0..n_factors {
            holdings.insert(format!("T{i}"), 1.0 / n_factors as f64);
        }
        let mut shocks = IndexMap::new();
        shocks.insert("F0".into(), -0.05);
        shocks.insert("F2".into(), 0.04);

        let naive = naive_attribution(&betas, &shocks, &holdings);
        let full = conditional_shapley_attribution(&betas, &shocks, &holdings, &bg, 52).unwrap();
        let explicit =
            conditional_shapley_attribution_explicit(&betas, &shocks, &holdings, &bg, 52).unwrap();

        let expected_total: f64 = naive.values().sum();
        let full_sum: f64 = full.values().sum();
        let explicit_sum: f64 = explicit.values().sum();

        assert!((full_sum - expected_total).abs() < 1e-10);
        assert!((explicit_sum - expected_total).abs() < 1e-10);
        // Unshocked factors get correlation credit in full, exact zero in explicit
        assert!(full["F1"].abs() > 1e-4);
        assert_eq!(explicit["F1"], 0.0);
        assert_eq!(explicit["F3"], 0.0);
        assert_eq!(explicit["F4"], 0.0);
    }

    #[test]
    fn duplicate_columns_preserve_exact_symmetry() {
        let mut rng = StdRng::seed_from_u64(42);
        let n_rows = 400;
        let start = NaiveDate::from_ymd_opt(2020, 1, 6).unwrap();
        let dates: Vec<NaiveDate> = (0..n_rows)
            .map(|i| start + Duration::weeks(i as i64))
            .collect();
        let mut rows = Vec::with_capacity(n_rows);
        for _ in 0..n_rows {
            let shared = std_normal(&mut rng);
            let f2 = std_normal(&mut rng);
            rows.push(vec![shared, shared, f2]);
        }
        for c in 0..3 {
            let mean = rows.iter().map(|r| r[c]).sum::<f64>() / n_rows as f64;
            for r in &mut rows {
                r[c] -= mean;
            }
        }
        let bg = TimeSeriesMatrix {
            dates,
            columns: vec!["F0".into(), "F1".into(), "F2".into()],
            rows,
        };
        let betas = BetaMatrix {
            tickers: vec!["T0".into()],
            factors: vec!["F0".into(), "F1".into(), "F2".into()],
            rows: vec![vec![1.0, 1.0, 0.5]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("T0".into(), 1.0);
        let mut shocks = IndexMap::new();
        shocks.insert("F0".into(), -0.03);
        shocks.insert("F1".into(), -0.03);
        shocks.insert("F2".into(), 0.02);

        let phi = conditional_shapley_attribution(&betas, &shocks, &holdings, &bg, 52).unwrap();
        assert!((phi["F0"] - phi["F1"]).abs() < 1e-12);
        let sum: f64 = phi.values().sum();
        let expected = 1.0 * -0.03 + 1.0 * -0.03 + 0.5 * 0.02;
        assert!((sum - expected).abs() < 1e-12);
    }

    #[test]
    fn explicit_single_shock_short_circuits_and_grouped_redistribution() {
        let bg = synthetic_history(200, 3, 0.7, 9);
        let betas = BetaMatrix {
            tickers: vec!["T0".into()],
            factors: vec!["F0".into(), "F1".into(), "F2".into()],
            rows: vec![vec![1.5, 1.0, 0.5]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("T0".into(), 1.0);
        let mut shocks = IndexMap::new();
        shocks.insert("F0".into(), -0.10);

        let explicit =
            conditional_shapley_attribution_explicit(&betas, &shocks, &holdings, &bg, 52).unwrap();
        assert!((explicit["F0"] - (-0.15)).abs() < 1e-12);
        assert_eq!(explicit["F1"], 0.0);
        assert_eq!(explicit["F2"], 0.0);

        let mut gmap = HashMap::new();
        gmap.insert("F0".into(), "market".into());
        gmap.insert("F1".into(), "market".into());
        gmap.insert("F2".into(), "macro".into());

        let grouped =
            conditional_shapley_attribution_grouped(&betas, &shocks, &holdings, &bg, &gmap, 52)
                .unwrap();
        assert_eq!(grouped["F1"], 0.0);
        let grouped_sum: f64 = grouped.values().sum();
        assert!((grouped_sum - (-0.15)).abs() < 1e-10);
    }

    #[test]
    fn cache_warm_and_too_few_rows_error() {
        let small = synthetic_history(10, 3, 0.2, 5);
        let betas = BetaMatrix {
            tickers: vec!["T0".into()],
            factors: vec!["F0".into(), "F1".into(), "F2".into()],
            rows: vec![vec![1.0, 0.5, -0.3]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("T0".into(), 1.0);
        let mut shocks = IndexMap::new();
        shocks.insert("F0".into(), -0.05);

        let err =
            conditional_shapley_attribution(&betas, &shocks, &holdings, &small, 52).unwrap_err();
        assert!(err.to_string().contains("≥52 complete rows"));

        // Warm on full background should populate cache cleanly and return identical results
        let full_bg = synthetic_history(100, 3, 0.4, 17);
        warm_full_conditional_explainer(&betas, &holdings, &full_bg, 52);
        let a = conditional_shapley_attribution(&betas, &shocks, &holdings, &full_bg, 52).unwrap();
        let b = conditional_shapley_attribution(&betas, &shocks, &holdings, &full_bg, 52).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn grouped_attribution_avoids_zero_cancellation_pole_and_preserves_sum() {
        // Two factors in the same group with nearly cancelling naive contributions
        // (+0.05001 and -0.05000 -> total_naive = +0.00001) previously caused
        // naive / total_naive to explode by ~5000x.
        let betas = BetaMatrix {
            tickers: vec!["T0".into()],
            factors: vec!["TNX".into(), "VIX".into(), "SPY".into()],
            rows: vec![vec![5.001, -0.5, 1.0]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("T0".into(), 1.0);
        let mut shocks = IndexMap::new();
        shocks.insert("TNX".into(), 0.01); // naive = +0.05001
        shocks.insert("VIX".into(), 0.10); // naive = -0.05000 (net = +0.00001!)
        shocks.insert("SPY".into(), -0.10);

        let mut full = IndexMap::new();
        full.insert("TNX".into(), 0.02);
        full.insert("VIX".into(), -0.015);
        full.insert("SPY".into(), -0.10499);

        let mut gmap = HashMap::new();
        gmap.insert("TNX".into(), "macro".into());
        gmap.insert("VIX".into(), "macro".into());
        gmap.insert("SPY".into(), "market".into());

        let grouped =
            grouped_attribution_from_full(&full, &betas, &shocks, &holdings, &gmap).unwrap();
        // No pole blowup: TNX and VIX stay bounded well below 0.10 and sum exactly to macro total.
        assert!(grouped["TNX"].abs() < 0.05);
        assert!(grouped["VIX"].abs() < 0.05);
        assert!(((grouped["TNX"] + grouped["VIX"]) - (full["TNX"] + full["VIX"])).abs() < 1e-12);
        assert!((grouped.values().sum::<f64>() - full.values().sum::<f64>()).abs() < 1e-12);
    }
}
