//! Shared linear-algebra and sampling primitives for `nami-math`.
//!
//! Single source of truth for PSD eigenvalue clamping, relative-basis transformation
//! matrices, and Box-Muller standard normal sampling across `optimizer`, `risk_analytics`,
//! `predictive_stress`, and `personal_wealth`.

use std::f64::consts::TAU;

use nalgebra::linalg::SymmetricEigen;
use nalgebra::DMatrix;
use rand::Rng;

use crate::completion::RelativeBasis;

/// Symmetrize a square matrix and clamp any non-finite or below-floor eigenvalues to `min_eig`.
pub(crate) fn symmetrize_psd(m: &DMatrix<f64>, min_eig: f64) -> DMatrix<f64> {
    let n = m.nrows();
    if n == 0 {
        return m.clone();
    }
    let sym = (m + m.transpose()) * 0.5;
    let eig = SymmetricEigen::new(sym);
    let mut vals = eig.eigenvalues;
    let mut clamped = false;
    for v in vals.iter_mut() {
        if !v.is_finite() || *v < min_eig {
            *v = min_eig;
            clamped = true;
        }
    }
    if !clamped {
        return (m + m.transpose()) * 0.5;
    }
    let d = DMatrix::from_diagonal(&vals);
    let recon = &eig.eigenvectors * d * eig.eigenvectors.transpose();
    (&recon + recon.transpose()) * 0.5
}

/// Build the `K × K` linear transform mapping absolute factor returns to the orthogonalized
/// relative factor basis (`r_rel = T * r_abs`).
pub(crate) fn build_t_matrix(factors: &[String], basis: &RelativeBasis) -> DMatrix<f64> {
    let k = factors.len();
    let mut t_mat = DMatrix::<f64>::identity(k, k);
    if let Some(mkt_pos) = factors.iter().position(|f| f == &basis.market) {
        for (i, f) in factors.iter().enumerate() {
            if let Some(&b) = basis.loadings.get(f) {
                t_mat[(i, mkt_pos)] -= b;
            }
        }
    }
    t_mat
}

/// Draw a single standard normal variate via clamped Box-Muller transform.
#[inline]
pub(crate) fn sample_standard_normal(rng: &mut impl Rng) -> f64 {
    let u1 = rng.gen::<f64>().clamp(1e-15, 1.0 - 1e-15);
    let u2 = rng.gen::<f64>();
    (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos()
}
