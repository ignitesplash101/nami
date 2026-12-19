use super::*;

/// Shared independent constraint validator for ANY candidate weight vector `w` against
/// the original box, net/gross exposure, locks/exclusions, turnover cap, and linear inequalities.
#[allow(clippy::too_many_arguments)]
pub(super) fn validate_weights_independently(
    w: &DVector<f64>,
    tickers: &[String],
    orig_box: &BoxConstraints,
    ineqs: &[LinearInequality],
    locked_set: &HashSet<String>,
    excluded_set: &HashSet<String>,
    stage: &'static str,
    requested_max_weight: Option<f64>,
    effective_max_weight: f64,
    requested_min_weight: Option<f64>,
    effective_min_weight: f64,
) -> IndependentValidation {
    let n = w.len();
    let mut feasible = true;
    let mut max_violation = 0.0_f64;
    let mut diagnostics: Vec<OptimizerConstraintDiagnostic> = Vec::new();
    let mut conflicting: Vec<String> = Vec::new();

    // 1. Finite check
    for i in 0..n {
        if !w[i].is_finite() {
            feasible = false;
            max_violation = f64::INFINITY;
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("finite:{}", tickers[i]),
                status: "violated".to_string(),
                target: "finite weight".to_string(),
                achieved: "NaN/Inf".to_string(),
                message: format!("Non-finite weight produced for {}.", tickers[i]),
                requested_limit: None,
                effective_limit: None,
                achieved_value: None,
                slack: None,
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: Some("non_finite_weight".to_string()),
            });
            conflicting.push(format!("Non-finite weight for {}", tickers[i]));
        }
    }
    if !feasible {
        return IndependentValidation {
            feasible: false,
            max_violation,
            turnover_one_way: f64::NAN,
            diagnostics,
            conflicting,
        };
    }

    // 2. Net exposure sum check
    let net: f64 = w.iter().sum();
    let net_err = (net - orig_box.net_sum).abs();
    if net_err > TOL_NET_SUM {
        feasible = false;
        max_violation = max_violation.max(net_err);
        diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "net_exposure".to_string(),
            status: "violated".to_string(),
            target: format!("= {:.2}%", orig_box.net_sum * 100.0),
            achieved: format!("{:.4}%", net * 100.0),
            message: format!(
                "Net exposure {:.4}% violates required {:.2}% (error {:.4}%).",
                net * 100.0,
                orig_box.net_sum * 100.0,
                net_err * 100.0
            ),
            requested_limit: Some(orig_box.net_sum),
            effective_limit: Some(orig_box.net_sum),
            achieved_value: Some(net),
            slack: Some(-net_err),
            units: Some("weight_decimal".to_string()),
            stage: Some(stage.to_string()),
            reason: Some("net_sum_violation".to_string()),
        });
        conflicting.push(format!(
            "net_exposure ({:.2}% vs target {:.2}%)",
            net * 100.0,
            orig_box.net_sum * 100.0
        ));
    }

    // 3. Gross exposure check
    let gross: f64 = w.iter().map(|x| x.abs()).sum();
    if let Some(max_g) = orig_box.max_gross {
        let viol = gross - max_g;
        if viol > TOL_GROSS {
            feasible = false;
            max_violation = max_violation.max(viol);
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: "max_gross_exposure".to_string(),
                status: "violated".to_string(),
                target: format!("<= {:.2}%", max_g * 100.0),
                achieved: format!("{:.4}%", gross * 100.0),
                message: format!(
                    "Gross exposure {:.2}% exceeds max_gross_exposure cap {:.2}%.",
                    gross * 100.0,
                    max_g * 100.0
                ),
                requested_limit: Some(max_g),
                effective_limit: Some(max_g),
                achieved_value: Some(gross),
                slack: Some(max_g - gross),
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: Some("max_gross_violation".to_string()),
            });
            conflicting.push(format!(
                "max_gross_exposure ({:.2}% > {:.2}%)",
                gross * 100.0,
                max_g * 100.0
            ));
        }
    }

    // 4. Per-position box, lock, and exclusion checks
    let mut worst_upper_viol = 0.0_f64;
    let mut worst_upper_ticker: Option<(String, f64, f64)> = None;
    let mut worst_lower_viol = 0.0_f64;
    let mut worst_lower_ticker: Option<(String, f64, f64)> = None;
    for i in 0..n {
        let tk = &tickers[i];
        let up = tk.to_ascii_uppercase();
        if excluded_set.contains(&up) && w[i].abs() > TOL_BOX {
            feasible = false;
            max_violation = max_violation.max(w[i].abs());
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("excluded:{tk}"),
                status: "violated".to_string(),
                target: "= 0.0%".to_string(),
                achieved: format!("{:.4}%", w[i] * 100.0),
                message: format!(
                    "Excluded ticker {tk} has non-zero weight {:.4}%.",
                    w[i] * 100.0
                ),
                requested_limit: Some(0.0),
                effective_limit: Some(0.0),
                achieved_value: Some(w[i]),
                slack: Some(-w[i].abs()),
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: Some("excluded_position_violation".to_string()),
            });
            conflicting.push(format!("excluded:{tk}"));
            continue;
        }
        if locked_set.contains(&up) {
            let err = (w[i] - orig_box.w0[i]).abs();
            if err > TOL_BOX {
                feasible = false;
                max_violation = max_violation.max(err);
                diagnostics.push(OptimizerConstraintDiagnostic {
                    constraint: format!("locked:{tk}"),
                    status: "violated".to_string(),
                    target: format!("= {:.2}%", orig_box.w0[i] * 100.0),
                    achieved: format!("{:.4}%", w[i] * 100.0),
                    message: format!(
                        "Locked ticker {tk} moved from {:.2}% to {:.4}%.",
                        orig_box.w0[i] * 100.0,
                        w[i] * 100.0
                    ),
                    requested_limit: Some(orig_box.w0[i]),
                    effective_limit: Some(orig_box.w0[i]),
                    achieved_value: Some(w[i]),
                    slack: Some(-err),
                    units: Some("weight_decimal".to_string()),
                    stage: Some(stage.to_string()),
                    reason: Some("locked_position_violation".to_string()),
                });
                conflicting.push(format!("locked:{tk}"));
            }
            continue;
        }
        let u_viol = w[i] - orig_box.upper[i];
        if u_viol > TOL_BOX {
            feasible = false;
            max_violation = max_violation.max(u_viol);
            if u_viol > worst_upper_viol {
                worst_upper_viol = u_viol;
                worst_upper_ticker = Some((tk.clone(), w[i], orig_box.upper[i]));
            }
        }
        let l_viol = orig_box.lower[i] - w[i];
        if l_viol > TOL_BOX {
            feasible = false;
            max_violation = max_violation.max(l_viol);
            if l_viol > worst_lower_viol {
                worst_lower_viol = l_viol;
                worst_lower_ticker = Some((tk.clone(), w[i], orig_box.lower[i]));
            }
        }
    }
    if let Some((tk, wi, ui)) = worst_upper_ticker {
        diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "max_weight".to_string(),
            status: "violated".to_string(),
            target: format!("<= {:.2}%", ui * 100.0),
            achieved: format!("{tk} at {:.4}%", wi * 100.0),
            message: format!(
                "Position {tk} ({:.4}%) exceeds upper weight limit {:.2}%.",
                wi * 100.0,
                ui * 100.0
            ),
            requested_limit: requested_max_weight,
            effective_limit: Some(ui.min(effective_max_weight)),
            achieved_value: Some(wi),
            slack: Some(ui - wi),
            units: Some("weight_decimal".to_string()),
            stage: Some(stage.to_string()),
            reason: Some("max_weight_violation".to_string()),
        });
        conflicting.push(format!(
            "max_weight ({tk} {:.2}% > {:.2}%)",
            wi * 100.0,
            ui * 100.0
        ));
    }
    if let Some((tk, wi, li)) = worst_lower_ticker {
        diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "min_weight".to_string(),
            status: "violated".to_string(),
            target: format!(">= {:.2}%", li * 100.0),
            achieved: format!("{tk} at {:.4}%", wi * 100.0),
            message: format!(
                "Position {tk} ({:.4}%) falls below lower weight limit {:.2}%.",
                wi * 100.0,
                li * 100.0
            ),
            requested_limit: requested_min_weight,
            effective_limit: Some(li.max(effective_min_weight)),
            achieved_value: Some(wi),
            slack: Some(wi - li),
            units: Some("weight_decimal".to_string()),
            stage: Some(stage.to_string()),
            reason: Some("min_weight_violation".to_string()),
        });
        conflicting.push(format!(
            "min_weight ({tk} {:.2}% < {:.2}%)",
            wi * 100.0,
            li * 100.0
        ));
    }

    // 5. Continuous one-way turnover check: 0.5 * sum(|w - w0|) <= max_turnover + TOL_TURNOVER (1e-8)
    let turnover_one_way: f64 = 0.5 * (w - &orig_box.w0).iter().map(|d| d.abs()).sum::<f64>();
    if let Some(max_to) = orig_box.max_turnover {
        let to_viol = turnover_one_way - max_to;
        if to_viol > TOL_TURNOVER {
            feasible = false;
            max_violation = max_violation.max(to_viol);
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: "max_turnover".to_string(),
                status: "violated".to_string(),
                target: format!("<= {:.2}%", max_to * 100.0),
                achieved: format!("{:.4}%", turnover_one_way * 100.0),
                message: format!(
                    "One-way turnover {:.4}% exceeds requested cap {:.2}% by {:.4}%.",
                    turnover_one_way * 100.0,
                    max_to * 100.0,
                    to_viol * 100.0
                ),
                requested_limit: Some(max_to),
                effective_limit: Some(max_to),
                achieved_value: Some(turnover_one_way),
                slack: Some(max_to - turnover_one_way),
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: Some("turnover_cap_exceeded".to_string()),
            });
            conflicting.push(format!(
                "max_turnover ({:.4}% > cap {:.2}%)",
                turnover_one_way * 100.0,
                max_to * 100.0
            ));
        } else if to_viol > -1e-4 {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: "max_turnover".to_string(),
                status: "binding".to_string(),
                target: format!("<= {:.2}%", max_to * 100.0),
                achieved: format!("{:.4}%", turnover_one_way * 100.0),
                message: format!(
                    "One-way turnover cap is active at {:.4}% (limit {:.2}%).",
                    turnover_one_way * 100.0,
                    max_to * 100.0
                ),
                requested_limit: Some(max_to),
                effective_limit: Some(max_to),
                achieved_value: Some(turnover_one_way),
                slack: Some(max_to - turnover_one_way),
                units: Some("weight_decimal".to_string()),
                stage: Some(stage.to_string()),
                reason: None,
            });
        }
    }

    // 6. Linear inequalities: factor bounds, group/tag/sector/currency/owner bounds, stress floors.
    for iq in ineqs {
        let viol = iq.coeffs.dot(w) - iq.rhs;
        let achieved_val = iq.report_scale * iq.coeffs.dot(w);
        let achieved_str = if iq.is_percent {
            format!("{:+.2}%", achieved_val * 100.0)
        } else {
            format!("{achieved_val:+.3}")
        };
        if viol > iq.tol {
            feasible = false;
            max_violation = max_violation.max(viol);
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "violated".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!(
                    "{} violated under current weight/turnover limits (target {}, achieved {}).",
                    iq.label, iq.target_desc, achieved_str
                ),
                requested_limit: Some(iq.requested_limit),
                effective_limit: Some(iq.requested_limit),
                achieved_value: Some(achieved_val),
                slack: Some(-viol),
                units: Some(iq.units.to_string()),
                stage: Some(stage.to_string()),
                reason: Some("linear_constraint_violated".to_string()),
            });
            conflicting.push(format!(
                "{} (target {}, achieved {})",
                iq.label, iq.target_desc, achieved_str
            ));
        } else if viol > -0.005 {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "binding".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!("{} is active at {}.", iq.label, achieved_str),
                requested_limit: Some(iq.requested_limit),
                effective_limit: Some(iq.requested_limit),
                achieved_value: Some(achieved_val),
                slack: Some(-viol),
                units: Some(iq.units.to_string()),
                stage: Some(stage.to_string()),
                reason: None,
            });
        } else {
            diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: iq.label.clone(),
                status: "satisfied".to_string(),
                target: iq.target_desc.clone(),
                achieved: achieved_str.clone(),
                message: format!("{} satisfied ({}).", iq.label, achieved_str),
                requested_limit: Some(iq.requested_limit),
                effective_limit: Some(iq.requested_limit),
                achieved_value: Some(achieved_val),
                slack: Some(-viol),
                units: Some(iq.units.to_string()),
                stage: Some(stage.to_string()),
                reason: None,
            });
        }
    }

    IndependentValidation {
        feasible,
        max_violation,
        turnover_one_way,
        diagnostics,
        conflicting,
    }
}

/// Solve the constrained optimization problem with Augmented Lagrangian for linear inequalities.
#[allow(clippy::too_many_arguments)]
pub(super) fn solve_constrained_problem(
    goal: OptimizationGoal,
    model: &RiskModel,
    w_init: &DVector<f64>,
    box_c: &BoxConstraints,
    ineqs: &[LinearInequality],
    tc_rate: f64,
    risk_aversion: f64,
    objective_scenario_indices: &[usize],
) -> SolveOutcome {
    if ineqs.is_empty() {
        let (w, iters, converged) = solve_spg(w_init, box_c, 400, 1e-8, |w_try| {
            eval_goal_objective(
                goal,
                model,
                w_try,
                &box_c.w0,
                tc_rate,
                risk_aversion,
                objective_scenario_indices,
                box_c.min_gross,
            )
        });
        let box_viol = box_constraint_max_violation(&w, box_c);
        let ok = box_viol <= TOL_TURNOVER;
        return SolveOutcome {
            weights: w,
            feasible: ok,
            converged: converged && ok,
            iterations: iters,
            max_ineq_violation: box_viol.max(0.0),
        };
    }

    let m = ineqs.len();
    let mut nu = vec![0.0_f64; m];
    let mut rho = 25.0_f64;
    let mut w = project_box_constraints(w_init, box_c);
    let mut total_iters = 0usize;
    let mut last_converged = false;

    for outer in 0..24 {
        let inner_tol = if outer < 4 { 1e-6 } else { 1e-8 };
        let (w_new, iters, conv) = solve_spg(&w, box_c, 220, inner_tol, |w_try| {
            let (mut f, mut g) = eval_goal_objective(
                goal,
                model,
                w_try,
                &box_c.w0,
                tc_rate,
                risk_aversion,
                objective_scenario_indices,
                box_c.min_gross,
            );
            for (j, ineq) in ineqs.iter().enumerate() {
                let viol = ineq.coeffs.dot(w_try) - ineq.rhs;
                let shifted = nu[j] + rho * viol;
                if shifted > 0.0 {
                    f += (shifted * shifted - nu[j] * nu[j]) / (2.0 * rho);
                    g += &ineq.coeffs * shifted;
                } else {
                    f -= (nu[j] * nu[j]) / (2.0 * rho);
                }
            }
            (f, g)
        });
        w = w_new;
        total_iters += iters;
        last_converged = conv;

        let mut max_viol = 0.0_f64;
        let mut all_within_tol = true;
        for (j, ineq) in ineqs.iter().enumerate() {
            let viol = ineq.coeffs.dot(&w) - ineq.rhs;
            nu[j] = (nu[j] + rho * viol).max(0.0);
            if viol > max_viol {
                max_viol = viol;
            }
            if viol > ineq.tol {
                all_within_tol = false;
            }
        }
        let box_viol = box_constraint_max_violation(&w, box_c);
        if all_within_tol && box_viol <= TOL_TURNOVER && (conv || outer >= 4) {
            return SolveOutcome {
                weights: w,
                feasible: true,
                converged: conv,
                iterations: total_iters,
                max_ineq_violation: max_viol.max(box_viol).max(0.0),
            };
        }
        rho = (rho * 2.4).min(1_000_000.0);
    }

    let mut all_ineqs_ok = ineqs.iter().all(|iq| iq.coeffs.dot(&w) - iq.rhs <= iq.tol);
    let mut box_viol = box_constraint_max_violation(&w, box_c);

    // Phase-I feasibility fallback: if objective-weighted AL did not reach the feasible set,
    // minimize pure squared inequality violation over `box_c` to locate a feasible point and
    // warm-start a polish pass if one exists.
    if !all_ineqs_ok || box_viol > TOL_TURNOVER {
        let (w_feas, f_iters, _) = solve_spg(w_init, box_c, 260, 1e-8, |w_try| {
            let mut fv = 0.0_f64;
            let mut gv = DVector::<f64>::zeros(w_try.len());
            for iq in ineqs {
                let v = (iq.coeffs.dot(w_try) - iq.rhs).max(0.0);
                if v > 0.0 {
                    fv += 0.5 * v * v;
                    gv += &iq.coeffs * v;
                }
            }
            (fv, gv)
        });
        total_iters += f_iters;
        let p1_ineqs_ok = ineqs
            .iter()
            .all(|iq| iq.coeffs.dot(&w_feas) - iq.rhs <= iq.tol);
        let p1_box_viol = box_constraint_max_violation(&w_feas, box_c);
        if p1_ineqs_ok && p1_box_viol <= TOL_TURNOVER {
            // Warm-start a short AL polish from the Phase-I feasible point, keeping the
            // Phase-I feasible witness if polish drifts outside tolerance.
            let mut nu_p = vec![0.0_f64; m];
            let mut rho_p = 100.0_f64;
            let mut w_pol = w_feas.clone();
            let mut pol_conv = false;
            for _ in 0..8 {
                let (w_new, iters, conv) = solve_spg(&w_pol, box_c, 160, 1e-8, |w_try| {
                    let (mut f, mut g) = eval_goal_objective(
                        goal,
                        model,
                        w_try,
                        &box_c.w0,
                        tc_rate,
                        risk_aversion,
                        objective_scenario_indices,
                        box_c.min_gross,
                    );
                    for (j, ineq) in ineqs.iter().enumerate() {
                        let viol = ineq.coeffs.dot(w_try) - ineq.rhs;
                        let shifted = nu_p[j] + rho_p * viol;
                        if shifted > 0.0 {
                            f += (shifted * shifted - nu_p[j] * nu_p[j]) / (2.0 * rho_p);
                            g += &ineq.coeffs * shifted;
                        } else {
                            f -= (nu_p[j] * nu_p[j]) / (2.0 * rho_p);
                        }
                    }
                    (f, g)
                });
                total_iters += iters;
                w_pol = w_new;
                pol_conv = conv;
                for (j, ineq) in ineqs.iter().enumerate() {
                    let viol = ineq.coeffs.dot(&w_pol) - ineq.rhs;
                    nu_p[j] = (nu_p[j] + rho_p * viol).max(0.0);
                }
                let ok_p = ineqs
                    .iter()
                    .all(|iq| iq.coeffs.dot(&w_pol) - iq.rhs <= iq.tol)
                    && box_constraint_max_violation(&w_pol, box_c) <= TOL_TURNOVER;
                if ok_p && conv {
                    break;
                }
                rho_p = (rho_p * 3.0).min(1_000_000.0);
            }
            let pol_ok = ineqs
                .iter()
                .all(|iq| iq.coeffs.dot(&w_pol) - iq.rhs <= iq.tol)
                && box_constraint_max_violation(&w_pol, box_c) <= TOL_TURNOVER;
            if pol_ok {
                w = w_pol;
                last_converged = pol_conv;
            } else {
                w = w_feas;
                last_converged = false;
            }
            all_ineqs_ok = true;
            box_viol = box_constraint_max_violation(&w, box_c);
        } else {
            let p1_max = ineqs
                .iter()
                .map(|iq| (iq.coeffs.dot(&w_feas) - iq.rhs).max(0.0))
                .fold(0.0_f64, f64::max)
                .max(p1_box_viol);
            let cur_max = ineqs
                .iter()
                .map(|iq| (iq.coeffs.dot(&w) - iq.rhs).max(0.0))
                .fold(0.0_f64, f64::max)
                .max(box_viol);
            if p1_max < cur_max {
                w = w_feas;
                all_ineqs_ok = p1_ineqs_ok;
                box_viol = p1_box_viol;
                last_converged = false;
            }
        }
    }

    let max_ineq = ineqs
        .iter()
        .map(|iq| (iq.coeffs.dot(&w) - iq.rhs).max(0.0))
        .fold(0.0_f64, f64::max);

    SolveOutcome {
        weights: w,
        feasible: all_ineqs_ok && box_viol <= TOL_TURNOVER,
        converged: last_converged && all_ineqs_ok && box_viol <= TOL_TURNOVER,
        iterations: total_iters,
        max_ineq_violation: max_ineq.max(box_viol).max(0.0),
    }
}

/// Build an informative initial guess tailored to the goal and mode.
pub(super) fn build_initial_guess(
    goal: OptimizationGoal,
    book_mode: OptimizationBookMode,
    model: &RiskModel,
    box_c: &BoxConstraints,
) -> DVector<f64> {
    let n = model.tickers.len();
    match goal {
        OptimizationGoal::RiskParity => {
            // Inverse-volatility starting point converges cleanly to global ERC optimum.
            let mut v = DVector::<f64>::zeros(n);
            let mut sum = 0.0;
            for i in 0..n {
                if !model.is_cash[i] && box_c.upper[i] > 0.0 {
                    let sd = model.sigma_ann[(i, i)].sqrt().max(0.02);
                    v[i] = 1.0 / sd;
                    sum += v[i];
                }
            }
            if sum > 0.0 && book_mode == OptimizationBookMode::LongOnly {
                v /= sum;
                project_box_constraints(&v, box_c)
            } else {
                project_box_constraints(&box_c.w0, box_c)
            }
        }
        OptimizationGoal::TrackBenchmark => {
            if let Some(ib) = model.bench_in_universe_idx {
                let mut v = DVector::<f64>::zeros(n);
                v[ib] = 1.0;
                project_box_constraints(&v, box_c)
            } else {
                project_box_constraints(&box_c.w0, box_c)
            }
        }
        _ => {
            if book_mode == OptimizationBookMode::DollarNeutral
                && box_c.w0.iter().map(|x| x.abs()).sum::<f64>() < 1e-4
            {
                let mut v = DVector::<f64>::zeros(n);
                let g = box_c.min_gross.unwrap_or(1.0);
                for i in 0..n {
                    v[i] = if i % 2 == 0 {
                        g / (n as f64)
                    } else {
                        -g / (n as f64)
                    };
                }
                project_box_constraints(&v, box_c)
            } else {
                project_box_constraints(&box_c.w0, box_c)
            }
        }
    }
}

/// Choose risk aversion and solve (for `MaxSharpe` without fixed `risk_aversion`, sweeps a
/// compact grid of risk aversions and picks the highest feasible Sharpe ratio).
#[allow(clippy::too_many_arguments)]
pub(super) fn solve_for_goal(
    goal: OptimizationGoal,
    book_mode: OptimizationBookMode,
    model: &RiskModel,
    box_c: &BoxConstraints,
    ineqs: &[LinearInequality],
    tc_rate: f64,
    explicit_risk_aversion: Option<f64>,
    objective_scenario_indices: &[usize],
) -> SolveOutcome {
    let w_init = build_initial_guess(goal, book_mode, model, box_c);
    if goal != OptimizationGoal::MaxSharpe || explicit_risk_aversion.is_some() {
        let lam = explicit_risk_aversion.unwrap_or(DEFAULT_RISK_AVERSION);
        return solve_constrained_problem(
            goal,
            model,
            &w_init,
            box_c,
            ineqs,
            tc_rate,
            lam,
            objective_scenario_indices,
        );
    }

    let lambdas = [0.6, 1.2, 2.5, 5.0, 10.0];
    let mut best: Option<(f64, SolveOutcome)> = None;
    let mut total_iters = 0usize;
    let mut warm = w_init;

    for &lam in &lambdas {
        let out = solve_constrained_problem(
            goal,
            model,
            &warm,
            box_c,
            ineqs,
            tc_rate,
            lam,
            objective_scenario_indices,
        );
        total_iters += out.iterations;
        warm = out.weights.clone();

        let vol = (out.weights.dot(&(&model.sigma_ann * &out.weights)))
            .max(0.0)
            .sqrt();
        let ret = model.expected_returns.dot(&out.weights);
        let to = 0.5
            * (&out.weights - &box_c.w0)
                .iter()
                .map(|x| x.abs())
                .sum::<f64>();
        let net_ret = ret - tc_rate * to;
        let sharpe = if vol > 1e-6 {
            net_ret / vol
        } else {
            f64::NEG_INFINITY
        };
        // Prefer feasible solutions over infeasible; among equal feasibility, pick highest Sharpe.
        let score = if out.feasible {
            sharpe
        } else {
            sharpe - 100.0 * out.max_ineq_violation - 10.0
        };
        if best.as_ref().is_none_or(|(b_score, _)| score > *b_score) {
            best = Some((score, out));
        }
    }

    let mut chosen = best.expect("non-empty lambda sweep").1;
    chosen.iterations = total_iters;
    chosen
}

/// Remove tiny dust positions (`0 < |w_i| < min_position_weight`, never touching locked tickers)
/// and re-solve cleanly on the active subset; keeps the pre-cleanup solution if cleanup hurts
/// feasibility against the ORIGINAL constraints.
#[allow(clippy::too_many_arguments)]
pub(super) fn cleanup_dust_positions(
    outcome: SolveOutcome,
    goal: OptimizationGoal,
    book_mode: OptimizationBookMode,
    model: &RiskModel,
    orig_box: &BoxConstraints,
    solve_box: &BoxConstraints,
    ineqs: &[LinearInequality],
    tc_rate: f64,
    explicit_risk_aversion: Option<f64>,
    objective_scenario_indices: &[usize],
    min_position_weight: f64,
    locked_set: &HashSet<String>,
    excluded_set: &HashSet<String>,
    requested_max_w: Option<f64>,
    effective_max_w: f64,
    requested_min_w: Option<f64>,
    effective_min_w: f64,
    warnings: &mut Vec<String>,
) -> SolveOutcome {
    if min_position_weight <= 1e-6 {
        return outcome;
    }
    let pre_val = validate_weights_independently(
        &outcome.weights,
        &model.tickers,
        orig_box,
        ineqs,
        locked_set,
        excluded_set,
        "continuous_solve",
        requested_max_w,
        effective_max_w,
        requested_min_w,
        effective_min_w,
    );
    let n = model.tickers.len();
    let mut pruned_any = false;
    let mut new_lower = solve_box.lower.clone();
    let mut new_upper = solve_box.upper.clone();

    for i in 0..n {
        let w_i = outcome.weights[i];
        let up = model.tickers[i].to_ascii_uppercase();
        if w_i.abs() > 1e-6
            && w_i.abs() < min_position_weight
            && !locked_set.contains(&up)
            && !excluded_set.contains(&up)
            && new_lower[i] <= 0.0
            && new_upper[i] >= 0.0
        {
            new_lower[i] = 0.0;
            new_upper[i] = 0.0;
            pruned_any = true;
        }
    }
    if !pruned_any {
        return outcome;
    }

    // Check box-sum AND turnover lower bound BEFORE re-solving on the pruned support.
    let Some(pruned_min_to) =
        min_box_sum_turnover(&orig_box.w0, &new_lower, &new_upper, solve_box.net_sum)
    else {
        return outcome;
    };
    if let Some(max_to) = orig_box.max_turnover {
        if pre_val.feasible && pruned_min_to > max_to + TOL_TURNOVER {
            warnings.push(format!(
                "Skipped dust cleanup (min_position_weight={:.2}%): pruning tiny holdings would require at least {:.2}% turnover, exceeding the {:.2}% cap.",
                min_position_weight * 100.0,
                pruned_min_to * 100.0,
                max_to * 100.0
            ));
            return outcome;
        }
    }

    let cleaned_box = BoxConstraints {
        lower: new_lower,
        upper: new_upper,
        ..solve_box.clone()
    };
    let mut re = solve_for_goal(
        goal,
        book_mode,
        model,
        &cleaned_box,
        ineqs,
        tc_rate,
        explicit_risk_aversion,
        objective_scenario_indices,
    );
    re.iterations += outcome.iterations;

    let post_val = validate_weights_independently(
        &re.weights,
        &model.tickers,
        orig_box,
        ineqs,
        locked_set,
        excluded_set,
        "dust_cleanup",
        requested_max_w,
        effective_max_w,
        requested_min_w,
        effective_min_w,
    );

    if (pre_val.feasible && !post_val.feasible)
        || (!pre_val.feasible && post_val.max_violation > pre_val.max_violation + 1e-6)
    {
        if pre_val.feasible {
            warnings.push(
                "Skipped dust cleanup because pruning tiny positions would violate hard portfolio constraints."
                    .to_string(),
            );
        }
        outcome
    } else {
        re.feasible = post_val.feasible;
        re
    }
}

/// Compute comprehensive risk, attribution, and stress summary for a weight vector.
pub(super) fn summarize_portfolio(
    model: &RiskModel,
    w: &DVector<f64>,
    scenarios: &[OptimizerScenarioInput],
) -> (OptimizerPortfolioSummary, DVector<f64>, DVector<f64>) {
    let n = model.tickers.len();
    let sw = &model.sigma_ann * w;
    let total_var = w.dot(&sw).max(0.0);
    let total_vol = total_var.sqrt();

    let fac_var = w.dot(&(&model.sigma_fac_ann * w)).max(0.0);
    let fac_vol = fac_var.sqrt();
    let spec_var: f64 = (0..n)
        .map(|i| w[i] * w[i] * model.specific_var_ann[i])
        .sum::<f64>()
        .max(0.0);
    let spec_vol = spec_var.sqrt();
    let factor_risk_share = if total_var > 1e-12 {
        (fac_var / total_var).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Exact Euler marginal & percent risk contributions (sum(pcr) == 1.0 for nonzero vol).
    let mut mrc = DVector::<f64>::zeros(n);
    let mut pcr = DVector::<f64>::zeros(n);
    let mut risk_contribution_by_ticker = IndexMap::new();
    if total_vol > 1e-10 {
        for i in 0..n {
            mrc[i] = sw[i] / total_vol;
            pcr[i] = (w[i] * sw[i]) / total_var;
            if w[i].abs() > 1e-6 || pcr[i].abs() > 1e-6 {
                risk_contribution_by_ticker.insert(model.tickers[i].clone(), pcr[i]);
            }
        }
    }

    // Factor exposures in absolute units (matches Book Profile identically).
    let e_abs = &model.b_abs * w;
    let mut factor_exposures = IndexMap::with_capacity(model.factors.len());
    for (f_i, f_name) in model.factors.iter().enumerate() {
        factor_exposures.insert(f_name.clone(), e_abs[f_i]);
    }

    // Exact Euler factor risk share by factor group + specific (sums to 1.0).
    let e_rel = &model.b_rel * w;
    let sf_e = &model.sigma_f_rel_ann * &e_rel;
    let mut factor_risk_by_group: IndexMap<String, f64> = IndexMap::new();
    for g in ["market", "sector", "style", "macro", "specific"] {
        factor_risk_by_group.insert(g.to_string(), 0.0);
    }
    if total_var > 1e-12 {
        for (f_i, f_name) in model.factors.iter().enumerate() {
            let group = factor_by_name(f_name).map(|m| m.group).unwrap_or("macro");
            let share = (e_rel[f_i] * sf_e[f_i]) / total_var;
            *factor_risk_by_group.entry(group.to_string()).or_insert(0.0) += share;
        }
        *factor_risk_by_group
            .entry("specific".to_string())
            .or_insert(0.0) += spec_var / total_var;
    }

    let expected_return_annual = model.expected_returns.dot(w);
    let sharpe_ratio = if total_vol > 1e-9 {
        expected_return_annual / total_vol
    } else {
        0.0
    };

    let tracking_error = match (&model.bench_linear_c, model.bench_const) {
        (Some(c_b), Some(c0)) => {
            let te2 = (total_var - 2.0 * c_b.dot(w) + c0).max(0.0);
            Some(te2.sqrt())
        }
        _ => None,
    };

    let gross_exposure: f64 = w.iter().map(|x| x.abs()).sum();
    let net_exposure: f64 = w.iter().sum();

    // Diversification Ratio = (sum |w_i| σ_i) / σ_p
    let weighted_vol_sum: f64 = (0..n)
        .map(|i| w[i].abs() * model.sigma_ann[(i, i)].max(0.0).sqrt())
        .sum();
    let diversification_ratio = if total_vol > 1e-9 {
        weighted_vol_sum / total_vol
    } else {
        1.0
    };

    // Effective number of positions by weight & by Euler risk contribution.
    let hhi_w: f64 = if gross_exposure > 1e-9 {
        w.iter()
            .map(|x| {
                let p = x.abs() / gross_exposure;
                p * p
            })
            .sum()
    } else {
        0.0
    };
    let effective_n_weights = if hhi_w > 1e-12 { 1.0 / hhi_w } else { 0.0 };

    let hhi_r: f64 = pcr.iter().map(|&p| p * p).sum();
    let effective_n_risk = if hhi_r > 1e-12 { 1.0 / hhi_r } else { 0.0 };

    // Evaluate all scenarios for worst loss & tail CVaR (worst 25% / min 2 scenarios).
    let mut stress_pnls: Vec<(String, f64)> = Vec::new();
    for (idx, sc) in scenarios.iter().enumerate() {
        let pnl = model.scenario_returns[idx].dot(w);
        stress_pnls.push((sc.name.clone(), pnl));
    }
    stress_pnls.sort_by(|a, b| a.1.total_cmp(&b.1));
    let (worst_stress_name, worst_stress_pnl) = stress_pnls
        .first()
        .cloned()
        .unwrap_or_else(|| ("None".to_string(), 0.0));
    let cvar_stress_pnl = if stress_pnls.is_empty() {
        0.0
    } else {
        let tail_k = ((stress_pnls.len() as f64) * 0.25).ceil().max(1.0) as usize;
        let tail_k = tail_k.min(stress_pnls.len());
        stress_pnls
            .iter()
            .take(tail_k)
            .map(|(_, p)| *p)
            .sum::<f64>()
            / (tail_k as f64)
    };

    let mut holdings = IndexMap::new();
    for (i, t) in model.tickers.iter().enumerate() {
        if w[i].abs() > 1e-12 {
            holdings.insert(t.clone(), w[i]);
        }
    }

    (
        OptimizerPortfolioSummary {
            holdings,
            annualized_vol: total_vol,
            factor_vol: fac_vol,
            specific_vol: spec_vol,
            factor_risk_share,
            expected_return_annual,
            sharpe_ratio,
            tracking_error,
            diversification_ratio,
            effective_n_weights,
            effective_n_risk,
            gross_exposure,
            net_exposure,
            worst_stress_pnl,
            worst_stress_name,
            cvar_stress_pnl,
            factor_exposures,
            factor_risk_by_group,
            risk_contribution_by_ticker,
        },
        mrc,
        pcr,
    )
}
