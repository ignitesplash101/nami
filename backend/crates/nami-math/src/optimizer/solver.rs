use super::*;

/// Exact Euclidean projection of `v` onto `{w : lower <= w <= upper, sum(w) == target_sum}`.
pub(super) fn project_box_sum(
    v: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    target_sum: f64,
) -> DVector<f64> {
    let n = v.len();
    let mut safe_l = DVector::<f64>::zeros(n);
    let mut safe_u = DVector::<f64>::zeros(n);
    for i in 0..n {
        let li = if lower[i].is_finite() { lower[i] } else { -5.0 };
        let ui = if upper[i].is_finite() { upper[i] } else { 5.0 };
        if li <= ui {
            safe_l[i] = li;
            safe_u[i] = ui;
        } else {
            safe_l[i] = ui;
            safe_u[i] = li;
        }
    }
    let sum_l: f64 = safe_l.iter().sum();
    let sum_u: f64 = safe_u.iter().sum();
    if !target_sum.is_finite() || target_sum <= sum_l + 1e-12 {
        return safe_l;
    }
    if target_sum >= sum_u - 1e-12 {
        return safe_u;
    }

    // f(lam) = sum_i clamp(v_i - lam, safe_l_i, safe_u_i) is non-increasing in lam.
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for i in 0..n {
        let vi = if v[i].is_finite() { v[i] } else { 0.0 };
        lo = lo.min(vi - safe_u[i]);
        hi = hi.max(vi - safe_l[i]);
    }
    if !lo.is_finite() || !hi.is_finite() {
        return DVector::from_fn(n, |i, _| {
            let vi = if v[i].is_finite() { v[i] } else { 0.0 };
            vi.clamp(safe_l[i], safe_u[i])
        });
    }
    lo -= 1.0;
    hi += 1.0;

    for _ in 0..64 {
        let mid = lo + 0.5 * (hi - lo);
        if !mid.is_finite() {
            break;
        }
        let mut s = 0.0;
        for i in 0..n {
            let vi = if v[i].is_finite() { v[i] } else { 0.0 };
            s += (vi - mid).clamp(safe_l[i], safe_u[i]);
        }
        if s > target_sum {
            lo = mid;
        } else {
            hi = mid;
        }
        if (hi - lo).abs() <= 1e-14 {
            break;
        }
    }
    let lam = lo + 0.5 * (hi - lo);
    let lam = if lam.is_finite() { lam } else { 0.0 };
    DVector::from_fn(n, |i, _| {
        let vi = if v[i].is_finite() { v[i] } else { 0.0 };
        (vi - lam).clamp(safe_l[i], safe_u[i])
    })
}

/// Exact minimum L1 distance `||w - center||_1` over `{w : lower <= w <= upper, sum(w) == net_sum}`.
/// Returns `None` iff the box+sum set itself is empty.
pub(super) fn min_box_sum_l1(
    center: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    net_sum: f64,
) -> Option<f64> {
    let n = center.len();
    if n == 0 || !net_sum.is_finite() {
        return None;
    }
    let mut sum_l = 0.0_f64;
    let mut sum_u = 0.0_f64;
    let mut sum_c = 0.0_f64;
    let mut d_up = 0.0_f64;
    let mut d_down = 0.0_f64;
    for i in 0..n {
        let li = lower[i];
        let ui = upper[i];
        let ci = center[i];
        if !li.is_finite() || !ui.is_finite() || !ci.is_finite() || li > ui + 1e-12 {
            return None;
        }
        sum_l += li;
        sum_u += ui;
        sum_c += ci;
        if ci < li {
            d_up += li - ci;
        } else if ci > ui {
            d_down += ci - ui;
        }
    }
    if net_sum < sum_l - 1e-9 || net_sum > sum_u + 1e-9 {
        return None;
    }
    let delta_net = net_sum - sum_c;
    // Exact achievable L1 lower bound:
    // sum((w - c)+) - sum((c - w)+) = delta_net, with sum((w - c)+) >= d_up and sum((c - w)+) >= d_down.
    Some(
        (2.0 * d_up - delta_net)
            .max(2.0 * d_down + delta_net)
            .max(0.0),
    )
}

/// Exact minimum one-way turnover `0.5 * ||w - w0||_1` required to enter `{lower <= w <= upper, sum(w) == net_sum}`.
pub(super) fn min_box_sum_turnover(
    w0: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    net_sum: f64,
) -> Option<f64> {
    min_box_sum_l1(w0, lower, upper, net_sum).map(|l1| 0.5 * l1)
}

#[inline]
pub(super) fn soft_threshold(z: f64, mu: f64) -> f64 {
    if z > mu {
        z - mu
    } else if z < -mu {
        z + mu
    } else {
        0.0
    }
}

/// Evaluate exact coordinate-wise minimizer `w*(mu, lam*(mu))` of
/// `0.5 * ||w - v||_2^2 + mu * ||w - center||_1` subject to `lower <= w <= upper, sum(w) == net_sum`.
pub(super) fn eval_box_sum_l1_dual(
    v: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    net_sum: f64,
    center: &DVector<f64>,
    mu: f64,
) -> DVector<f64> {
    let n = v.len();
    let sum_l: f64 = lower.iter().sum();
    let sum_u: f64 = upper.iter().sum();
    if net_sum <= sum_l + 1e-13 {
        return lower.clone();
    }
    if net_sum >= sum_u - 1e-13 {
        return upper.clone();
    }

    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for i in 0..n {
        let vi = if v[i].is_finite() { v[i] } else { center[i] };
        let hi_ref = upper[i].max(center[i]);
        let lo_ref = lower[i].min(center[i]);
        lo = lo.min(vi - hi_ref - mu);
        hi = hi.max(vi - lo_ref + mu);
    }
    lo -= 1.0;
    hi += 1.0;

    for _ in 0..72 {
        let mid = lo + 0.5 * (hi - lo);
        if !mid.is_finite() {
            break;
        }
        let mut s = 0.0_f64;
        for i in 0..n {
            let vi = if v[i].is_finite() { v[i] } else { center[i] };
            let z = vi - mid - center[i];
            let wi = (center[i] + soft_threshold(z, mu)).clamp(lower[i], upper[i]);
            s += wi;
        }
        if s > net_sum {
            lo = mid;
        } else {
            hi = mid;
        }
        if (hi - lo).abs() <= 1e-15 * (1.0 + lo.abs().max(hi.abs())) {
            break;
        }
    }
    let lam = lo + 0.5 * (hi - lo);
    DVector::from_fn(n, |i, _| {
        let vi = if v[i].is_finite() { v[i] } else { center[i] };
        let z = vi - lam - center[i];
        (center[i] + soft_threshold(z, mu)).clamp(lower[i], upper[i])
    })
}

/// Exact Euclidean projection of `v` onto `{w : lower <= w <= upper, sum(w) == net_sum, ||w - center||_1 <= radius}`.
/// Uses nested 1D monotone dual bisection on `(mu, lam)` so every coordinate bound, the net sum,
/// and the L1 constraint are simultaneously satisfied to machine precision (`~1e-13`).
pub(super) fn project_box_sum_l1(
    v: &DVector<f64>,
    lower: &DVector<f64>,
    upper: &DVector<f64>,
    net_sum: f64,
    center: &DVector<f64>,
    radius: f64,
) -> DVector<f64> {
    let radius = radius.max(0.0);
    let x0 = project_box_sum(v, lower, upper, net_sum);
    let l1_0: f64 = (&x0 - center).iter().map(|d| d.abs()).sum();
    if l1_0 <= radius + 1e-13 {
        return x0;
    }

    let min_l1 = min_box_sum_l1(center, lower, upper, net_sum).unwrap_or(f64::INFINITY);
    if radius <= 1e-14 && min_l1 <= 1e-12 {
        return DVector::from_fn(center.len(), |i, _| center[i].clamp(lower[i], upper[i]));
    }

    let mut min_diff = f64::INFINITY;
    let mut max_diff = f64::NEG_INFINITY;
    for i in 0..v.len() {
        let vi = if v[i].is_finite() { v[i] } else { center[i] };
        let d = vi - center[i];
        min_diff = min_diff.min(d);
        max_diff = max_diff.max(d);
    }
    let span = (max_diff - min_diff).abs();

    // If the intersection is empty (radius < min_l1), return the minimum-L1 projection in Box ∩ NetSum.
    if !min_l1.is_finite() || radius <= min_l1 + 1e-13 {
        let mu_min_face = (span + 2.0).max(2.0);
        return eval_box_sum_l1_dual(v, lower, upper, net_sum, center, mu_min_face);
    }

    let mut mu_lo = 0.0_f64;
    let mut mu_hi = (span + 1.0).max(1.0);
    let mut x_hi = eval_box_sum_l1_dual(v, lower, upper, net_sum, center, mu_hi);
    for _ in 0..48 {
        let l1_hi: f64 = (&x_hi - center).iter().map(|d| d.abs()).sum();
        if l1_hi <= radius + 1e-13 {
            break;
        }
        mu_hi *= 2.0;
        x_hi = eval_box_sum_l1_dual(v, lower, upper, net_sum, center, mu_hi);
    }

    for _ in 0..64 {
        let mid = 0.5 * (mu_lo + mu_hi);
        let x_mid = eval_box_sum_l1_dual(v, lower, upper, net_sum, center, mid);
        let l1_mid: f64 = (&x_mid - center).iter().map(|d| d.abs()).sum();
        if l1_mid > radius {
            mu_lo = mid;
        } else {
            mu_hi = mid;
            x_hi = x_mid;
        }
        if (mu_hi - mu_lo) <= 1e-14 * (1.0 + mu_hi) {
            break;
        }
    }
    // Return the strictly feasible upper-bracket point (l1 <= radius).
    x_hi
}

pub(super) fn box_constraint_max_violation(w: &DVector<f64>, c: &BoxConstraints) -> f64 {
    let mut max_v = 0.0_f64;
    let mut sum_w = 0.0_f64;
    let mut gross_w = 0.0_f64;
    let mut l1_to = 0.0_f64;
    for i in 0..w.len() {
        let wi = w[i];
        if !wi.is_finite() {
            return f64::INFINITY;
        }
        max_v = max_v.max(c.lower[i] - wi).max(wi - c.upper[i]);
        sum_w += wi;
        gross_w += wi.abs();
        l1_to += (wi - c.w0[i]).abs();
    }
    max_v = max_v.max((sum_w - c.net_sum).abs());
    if let Some(max_to) = c.max_turnover {
        max_v = max_v.max(0.5 * l1_to - max_to);
    }
    if let Some(max_g) = c.max_gross {
        max_v = max_v.max(gross_w - max_g);
    }
    max_v
}

/// Exact projection onto `Box ∩ NetSum ∩ Turnover ∩ MaxGross`.
/// Uses exact dual projection when at most one L1 constraint is active (100% of LongOnly runs
/// and L/S runs without both caps), and Dykstra between the two exact convex sets when both
/// `max_turnover` and `max_gross` are active — NEVER clobbering the L1 balls with a trailing
/// unguarded `project_box_sum`.
pub(super) fn project_box_constraints(v: &DVector<f64>, c: &BoxConstraints) -> DVector<f64> {
    match (c.max_turnover, c.max_gross) {
        (None, None) => project_box_sum(v, &c.lower, &c.upper, c.net_sum),
        (Some(max_to), None) => {
            project_box_sum_l1(v, &c.lower, &c.upper, c.net_sum, &c.w0, 2.0 * max_to)
        }
        (None, Some(max_g)) => {
            let zeros = DVector::<f64>::zeros(v.len());
            project_box_sum_l1(v, &c.lower, &c.upper, c.net_sum, &zeros, max_g)
        }
        (Some(max_to), Some(max_g)) => {
            let n = v.len();
            let zeros = DVector::<f64>::zeros(n);
            let mut x = v.clone();
            let mut p_to = DVector::<f64>::zeros(n);
            let mut p_gr = DVector::<f64>::zeros(n);
            let mut best_x =
                project_box_sum_l1(v, &c.lower, &c.upper, c.net_sum, &c.w0, 2.0 * max_to);
            let mut best_v = box_constraint_max_violation(&best_x, c);
            if best_v <= 1e-11 {
                return best_x;
            }
            for _ in 0..240 {
                let prev = x.clone();
                let y_to = &x + &p_to;
                x = project_box_sum_l1(&y_to, &c.lower, &c.upper, c.net_sum, &c.w0, 2.0 * max_to);
                p_to = y_to - &x;
                let v1 = box_constraint_max_violation(&x, c);
                if v1 < best_v {
                    best_v = v1;
                    best_x = x.clone();
                }

                let y_gr = &x + &p_gr;
                x = project_box_sum_l1(&y_gr, &c.lower, &c.upper, c.net_sum, &zeros, max_g);
                p_gr = y_gr - &x;
                let v2 = box_constraint_max_violation(&x, c);
                if v2 < best_v {
                    best_v = v2;
                    best_x = x.clone();
                }

                if v2 <= 1e-10 && (&x - &prev).norm() <= 1e-10 {
                    return x;
                }
            }
            best_x
        }
    }
}

/// Smooth Huber-L1 turnover penalty approximating `tc_rate * 0.5 * sum(|w - w0|)`.
pub(super) fn eval_tc_penalty(
    w: &DVector<f64>,
    w0: &DVector<f64>,
    tc_rate: f64,
) -> (f64, DVector<f64>) {
    if tc_rate <= 0.0 {
        return (0.0, DVector::zeros(w.len()));
    }
    let scale = 0.5 * tc_rate;
    let mut val = 0.0;
    let mut grad = DVector::zeros(w.len());
    for i in 0..w.len() {
        let d = w[i] - w0[i];
        let a = d.abs();
        if a <= HUBER_EPS {
            val += scale * (0.5 * d * d / HUBER_EPS);
            grad[i] = scale * (d / HUBER_EPS);
        } else {
            val += scale * (a - 0.5 * HUBER_EPS);
            grad[i] = scale * d.signum();
        }
    }
    (val, grad)
}

/// Evaluate base objective `f(w)` and analytical gradient `∇f(w)` for any optimization goal.
#[allow(clippy::too_many_arguments)]
pub(super) fn eval_goal_objective(
    goal: OptimizationGoal,
    model: &RiskModel,
    w: &DVector<f64>,
    w0: &DVector<f64>,
    tc_rate: f64,
    risk_aversion: f64,
    objective_scenario_indices: &[usize],
    min_gross_target: Option<f64>,
) -> (f64, DVector<f64>) {
    let n = w.len();
    let (tc_val, tc_grad) = eval_tc_penalty(w, w0, tc_rate);

    let (mut f_val, mut grad) = match goal {
        OptimizationGoal::MinVolatility => {
            let sw = &model.sigma_ann * w;
            let f = 0.5 * w.dot(&sw);
            (f, sw)
        }
        OptimizationGoal::RiskParity => {
            // Equal Risk Contribution across all non-CASH risk-bearing holdings:
            // f(w) = sum_{i in R} (PCR_i(w) - 1/|R|)^2 + small_reg * 0.5 * w^T Σ w
            let risky_count = model.is_cash.iter().filter(|&&c| !c).count();
            let sw = &model.sigma_ann * w;
            let var = w.dot(&sw);
            if risky_count == 0 || var <= 1e-12 {
                (0.5 * var, sw)
            } else {
                let target = 1.0 / (risky_count as f64);
                let mut p = DVector::<f64>::zeros(n);
                let mut r = DVector::<f64>::zeros(n);
                let mut f = 0.0;
                for i in 0..n {
                    p[i] = w[i] * sw[i] / var;
                    if !model.is_cash[i] {
                        r[i] = p[i] - target;
                        f += r[i] * r[i];
                    }
                }
                // Gradient: (2/v) * [ r_k * sw_k + sum_i (r_i * w_i * Σ_{ik}) - 2 * sw_k * (r . p) ]
                let rw = DVector::from_fn(n, |i, _| r[i] * w[i]);
                let sigma_rw = &model.sigma_ann * rw;
                let r_dot_p = r.dot(&p);
                let mut g = DVector::<f64>::zeros(n);
                let inv_v2 = 2.0 / var;
                for k in 0..n {
                    g[k] = inv_v2 * (r[k] * sw[k] + sigma_rw[k] - 2.0 * sw[k] * r_dot_p);
                }
                // Tiny volatility regularizer breaks cash/scale degeneracy without distorting ERC.
                let reg = 1e-3;
                f += reg * 0.5 * var;
                g += &sw * reg;
                (f, g)
            }
        }
        OptimizationGoal::StressHardened => {
            // Smooth log-sum-exp minimax over selected stress scenarios + vol stabilizer.
            let sw = &model.sigma_ann * w;
            let var = w.dot(&sw).max(0.0);
            let vol = (var + 1e-8).sqrt();
            let mut f = STRESS_VOL_REG * vol;
            let mut g = &sw * (STRESS_VOL_REG / vol);

            if !objective_scenario_indices.is_empty() {
                let m = objective_scenario_indices.len();
                let mut losses = Vec::with_capacity(m);
                let mut max_l = f64::NEG_INFINITY;
                for &idx in objective_scenario_indices {
                    let pnl = model.scenario_returns[idx].dot(w);
                    let loss = -pnl;
                    if loss > max_l {
                        max_l = loss;
                    }
                    losses.push((idx, loss));
                }
                let mut sum_exp = 0.0;
                let mut weights_exp = Vec::with_capacity(m);
                for &(idx, loss) in &losses {
                    let e = (LSE_BETA * (loss - max_l)).exp();
                    sum_exp += e;
                    weights_exp.push((idx, e));
                }
                let lse = max_l + (sum_exp / (m as f64)).ln() / LSE_BETA;
                f += lse;
                for (idx, e) in weights_exp {
                    let prob = e / sum_exp;
                    // ∂loss/∂w = -r_m
                    g -= &model.scenario_returns[idx] * prob;
                }
            }
            (f, g)
        }
        OptimizationGoal::FactorTarget => {
            // Minimum active tracking variance from current holdings + mild L2 deviation penalty.
            let diff = w - w0;
            let s_diff = &model.sigma_ann * &diff;
            let l2_reg = 0.02;
            let f = 0.5 * diff.dot(&s_diff) + 0.5 * l2_reg * diff.dot(&diff);
            let g = s_diff + diff * l2_reg;
            (f, g)
        }
        OptimizationGoal::MaxSharpe => {
            // Mean-variance utility with Black–Litterman posterior returns μ_BL:
            // min 0.5 * λ * w^T Σ w - μ^T w
            let sw = &model.sigma_ann * w;
            let f = 0.5 * risk_aversion * w.dot(&sw) - model.expected_returns.dot(w);
            let g = sw * risk_aversion - &model.expected_returns;
            (f, g)
        }
        OptimizationGoal::TrackBenchmark => {
            if let (Some(ref c_b), Some(c0)) = (&model.bench_linear_c, model.bench_const) {
                let sw = &model.sigma_ann * w;
                let te2 = (w.dot(&sw) - 2.0 * c_b.dot(w) + c0).max(0.0);
                let g = sw - c_b;
                (0.5 * te2, g)
            } else {
                // Fallback when no benchmark is configured: minimize deviation from current book.
                let diff = w - w0;
                let s_diff = &model.sigma_ann * &diff;
                (0.5 * diff.dot(&s_diff), s_diff)
            }
        }
    };

    // For DollarNeutral mode, add a gentle barrier preventing degenerate collapse to w = 0.
    if let Some(g_min) = min_gross_target {
        let mut smooth_gross = 0.0;
        let mut g_gross = DVector::<f64>::zeros(n);
        for i in 0..n {
            let s = (w[i] * w[i] + 1e-6).sqrt();
            smooth_gross += s;
            g_gross[i] = w[i] / s;
        }
        if smooth_gross < g_min {
            let gap = g_min - smooth_gross;
            let pen = 4.0;
            f_val += 0.5 * pen * gap * gap;
            grad -= g_gross * (pen * gap);
        }
    }

    (f_val + tc_val, grad + tc_grad)
}

/// Spectral Projected Gradient (Barzilai–Borwein + non-monotone Armijo) inner solver.
/// Returns `(weights, iterations, converged)`.
pub(super) fn solve_spg<F>(
    w_init: &DVector<f64>,
    box_c: &BoxConstraints,
    max_iters: usize,
    tol: f64,
    eval_fg: F,
) -> (DVector<f64>, usize, bool)
where
    F: Fn(&DVector<f64>) -> (f64, DVector<f64>),
{
    let mut w = project_box_constraints(w_init, box_c);
    let (mut f, mut g) = eval_fg(&w);
    let mut alpha = 1.0_f64;
    let mut history: Vec<f64> = Vec::with_capacity(12);
    history.push(f);

    let mut iters_done = 0;
    let mut converged = false;
    for iter in 0..max_iters {
        iters_done = iter + 1;

        // Projected gradient direction d = P(w - alpha * g) - w
        let step_cand = &w - &g * alpha;
        let w_proj = project_box_constraints(&step_cand, box_c);
        let d = &w_proj - &w;
        let d_norm = d.norm();

        // Reuse `d` directly when `alpha ≈ 1.0`, and otherwise evaluate the unit-step
        // projected gradient norm only when near convergence or periodically to avoid
        // paying a redundant second box+simplex+L1 projection on every SPG step.
        let alpha_is_unit = (alpha - 1.0).abs() <= 1e-12;
        let pg_unit_norm = || -> f64 {
            if alpha_is_unit {
                d_norm
            } else {
                (project_box_constraints(&(&w - &g), box_c) - &w).norm()
            }
        };
        if alpha_is_unit {
            if d_norm < tol {
                converged = true;
                break;
            }
        } else if d_norm < 1e-13 || d_norm / alpha.max(1e-9) < tol * 2.0 || iter % 8 == 0 {
            let pg_n = pg_unit_norm();
            if pg_n < tol {
                converged = true;
                break;
            }
            if d_norm < 1e-13 {
                converged = pg_n < tol * 10.0;
                break;
            }
        }

        let g_dot_d = g.dot(&d);
        if !g_dot_d.is_finite() || g_dot_d >= 0.0 {
            // Reset step size along negative gradient if BB step became non-descent.
            alpha = 1e-2;
            let fallback_proj = project_box_constraints(&(&w - &g * alpha), box_c);
            let d_fb = &fallback_proj - &w;
            if d_fb.norm() < 1e-12 || g.dot(&d_fb) >= 0.0 {
                converged = pg_unit_norm() < tol * 10.0 || d_fb.norm() < 1e-11;
                break;
            }
            let (f_try, g_try) = eval_fg(&fallback_proj);
            if f_try < f {
                w = fallback_proj;
                f = f_try;
                g = g_try;
                history.push(f);
                if history.len() > 10 {
                    history.remove(0);
                }
            } else {
                converged = pg_unit_norm() < tol * 10.0;
                break;
            }
            continue;
        }

        let f_ref = history.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut lambda = 1.0_f64;
        let mut w_next = w.clone();
        let mut f_next = f;
        let mut g_next = g.clone();
        let mut accepted = false;

        for _ in 0..18 {
            w_next = &w + &d * lambda;
            let (ft, gt) = eval_fg(&w_next);
            if ft.is_finite() && ft <= f_ref + 1e-4 * lambda * g_dot_d {
                f_next = ft;
                g_next = gt;
                accepted = true;
                break;
            }
            lambda *= 0.4;
        }

        if !accepted {
            converged = pg_unit_norm() < tol * 10.0;
            break;
        }

        let s = &w_next - &w;
        let y = &g_next - &g;
        let sty = s.dot(&y);
        let sts = s.dot(&s);
        alpha = if sty > 1e-14 && sts > 0.0 {
            (sts / sty).clamp(1e-7, 1e5)
        } else {
            1.0
        };

        w = w_next;
        f = f_next;
        g = g_next;
        history.push(f);
        if history.len() > 10 {
            history.remove(0);
        }
    }

    (w, iters_done, converged)
}
