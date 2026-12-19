use super::*;

/// Independently revalidate a persisted `PortfolioOptimizeResponse` before reuse (e.g., drift or
/// `save_target`). Catches legacy saved runs produced before exact projection/validation.
pub fn revalidate_saved_optimization(resp: &mut PortfolioOptimizeResponse) -> bool {
    let mut keys: Vec<String> = Vec::new();
    for k in resp
        .current
        .holdings
        .keys()
        .chain(resp.optimized.holdings.keys())
    {
        if !keys.iter().any(|x| x.eq_ignore_ascii_case(k)) {
            keys.push(k.clone());
        }
    }
    let mut l1 = 0.0_f64;
    let mut net = 0.0_f64;
    let mut max_w = 0.0_f64;
    let mut min_w = f64::INFINITY;
    let mut all_finite = true;
    for k in &keys {
        let w0 = resp
            .current
            .holdings
            .iter()
            .find(|(tk, _)| tk.eq_ignore_ascii_case(k))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        let w1 = resp
            .optimized
            .holdings
            .iter()
            .find(|(tk, _)| tk.eq_ignore_ascii_case(k))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        if !w0.is_finite() || !w1.is_finite() {
            all_finite = false;
            continue;
        }
        l1 += (w1 - w0).abs();
        net += w1;
        max_w = max_w.max(w1);
        min_w = min_w.min(w1);
    }
    let recomputed_to = 0.5 * l1;
    let expected_net = match resp.book_mode {
        OptimizationBookMode::LongOnly | OptimizationBookMode::FundedLongShort => 1.0,
        OptimizationBookMode::DollarNeutral => 0.0,
    };

    let mut continuous_ok = resp.feasible && all_finite;
    let mut rounded_ok = true;
    let mut issues: Vec<String> = Vec::new();

    if !all_finite {
        issues.push("Saved optimization contains non-finite weights.".to_string());
    }
    if (net - expected_net).abs() > 1e-4 {
        continuous_ok = false;
        issues.push(format!(
            "Saved net exposure {:.4}% diverges from {:.2}% target.",
            net * 100.0,
            expected_net * 100.0
        ));
    }
    if resp.book_mode == OptimizationBookMode::LongOnly && min_w < -1e-4 {
        continuous_ok = false;
        issues.push(format!(
            "Saved Long-only target contains negative weight {:.4}%.",
            min_w * 100.0
        ));
    }
    if (recomputed_to - resp.turnover_one_way).abs() > 1e-4 {
        continuous_ok = false;
        issues.push(format!(
            "Recomputed turnover {:.4}% does not reconcile with reported {:.4}%.",
            recomputed_to * 100.0,
            resp.turnover_one_way * 100.0
        ));
    }
    let saved_to_cap = resp
        .requested_constraints
        .as_ref()
        .and_then(|c| c.max_turnover)
        .or_else(|| {
            resp.effective_constraints
                .as_ref()
                .and_then(|c| c.max_turnover)
        });
    if let Some(cap) = saved_to_cap {
        if recomputed_to > cap + TOL_TURNOVER {
            continuous_ok = false;
            issues.push(format!(
                "Recomputed turnover {:.4}% exceeds saved cap {:.2}%.",
                recomputed_to * 100.0,
                cap * 100.0
            ));
        }
    }
    if let Some(ref eff) = resp.effective_constraints {
        if let Some(mw) = eff.max_weight {
            if max_w > mw + 1e-4 {
                continuous_ok = false;
                issues.push(format!(
                    "Saved max holding weight {:.4}% exceeds cap {:.2}%.",
                    max_w * 100.0,
                    mw * 100.0
                ));
            }
        }
    }
    if let Some(ref plan) = resp.executable_plan {
        if plan.rounded_feasible == Some(false) {
            rounded_ok = false;
            issues.push("Saved executable rounded plan failed post-rounding checks.".to_string());
        }
        if resp.book_mode == OptimizationBookMode::LongOnly && plan.residual_cash_reporting < -1e-2
        {
            rounded_ok = false;
            issues.push(format!(
                "Saved executable plan has negative residual cash ({:.2} {}).",
                plan.residual_cash_reporting, plan.reporting_currency
            ));
        }
        if let (Some(cap), Some(rto)) = (saved_to_cap, plan.rounded_turnover_one_way) {
            if rto > cap + TOL_TURNOVER {
                rounded_ok = false;
                issues.push(format!(
                    "Saved rounded turnover {:.4}% exceeds cap {:.2}%.",
                    rto * 100.0,
                    cap * 100.0
                ));
            }
        }
        if resp.book_mode == OptimizationBookMode::LongOnly {
            for r in &plan.rows {
                let acct = r.account_scope.as_deref().unwrap_or("Unassigned");
                if r.target_shares_rounded.is_some_and(|s| s < -1e-6) {
                    rounded_ok = false;
                    issues.push(format!(
                        "Saved executable plan oversells {} in '{}' (negative target shares).",
                        r.ticker, acct
                    ));
                }
                let avail = r.available_shares_in_account.or(r.current_shares);
                if let (Some(av), Some(ds)) = (avail, r.delta_shares) {
                    if ds < -(av + 1e-6) {
                        rounded_ok = false;
                        issues.push(format!(
                            "Saved executable plan assigns sale of {:.4} units of {} to '{}' holding {:.4} units.",
                            -ds, r.ticker, acct, av
                        ));
                    }
                }
            }
            if plan.account_funding_checks.len() > 1 {
                for chk in &plan.account_funding_checks {
                    if !chk.funding_ok {
                        rounded_ok = false;
                        issues.push(format!(
                            "Saved executable plan has per-account funding shortfall in '{}' ({:.2} {}).",
                            chk.account, chk.shortfall_reporting, chk.currency
                        ));
                    }
                }
            }
        }
    }

    let ok = continuous_ok && rounded_ok;
    if !ok {
        if !continuous_ok {
            resp.feasible = false;
            resp.is_relaxed_illustration = Some(true);
            resp.feasibility_status = Some("saved_revalidation_failed".to_string());
        } else {
            resp.feasibility_status = Some("rounded_plan_infeasible".to_string());
        }
        resp.trade_ready = Some(false);
        for msg in issues {
            if !resp.conflicting_constraints.contains(&msg) {
                resp.conflicting_constraints.push(msg.clone());
            }
            resp.constraint_diagnostics
                .push(OptimizerConstraintDiagnostic {
                    constraint: "saved_revalidation".to_string(),
                    status: "violated".to_string(),
                    target: "valid saved target".to_string(),
                    achieved: format!("turnover {:.4}%", recomputed_to * 100.0),
                    message: msg.clone(),
                    requested_limit: saved_to_cap,
                    effective_limit: saved_to_cap,
                    achieved_value: Some(recomputed_to),
                    slack: saved_to_cap.map(|c| c - recomputed_to),
                    units: Some("weight_decimal".to_string()),
                    stage: Some("saved_revalidation".to_string()),
                    reason: Some("saved_run_failed_revalidation".to_string()),
                });
        }
    }
    ok
}

/// Compute live allocation drift & executable rebalancing share quantities against a saved target.
#[allow(clippy::too_many_arguments)]
pub fn compute_allocation_drift(
    optimization_id: &str,
    optimization_name: &str,
    reporting_currency: &str,
    target_weights: &IndexMap<String, f64>,
    current_weights: &IndexMap<String, f64>,
    current_nav_reporting: Option<f64>,
    price_per_unit_reporting: &IndexMap<String, f64>,
    rounding_mode: ShareRoundingMode,
) -> AllocationDriftResponse {
    let mut all_tickers: Vec<String> = Vec::new();
    for k in target_weights.keys().chain(current_weights.keys()) {
        let up = k.to_ascii_uppercase();
        if !all_tickers.contains(&up) {
            all_tickers.push(up);
        }
    }

    let mut rows = Vec::with_capacity(all_tickers.len());
    let mut max_abs_drift = 0.0_f64;
    let mut l1_drift = 0.0_f64;
    for tk in all_tickers {
        let tw = target_weights
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&tk))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        let cw = current_weights
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&tk))
            .map(|(_, &v)| v)
            .unwrap_or(0.0);
        let drift = cw - tw;
        let trade_w = tw - cw;
        max_abs_drift = max_abs_drift.max(drift.abs());
        l1_drift += drift.abs();
        let drift_rep = current_nav_reporting.map(|nav| nav * trade_w);
        let rebal_shares = match (drift_rep, price_per_unit_reporting.get(&tk)) {
            (Some(amt), Some(&p)) if p.is_finite() && p > 1e-12 => {
                let lot = default_lot_size_for_ticker(&tk, rounding_mode);
                Some(round_to_lot(amt / p, lot))
            }
            _ => None,
        };
        let action = if trade_w.abs() < 1e-4 {
            "hold"
        } else if trade_w > 0.0 {
            "buy"
        } else {
            "sell"
        };
        rows.push(AllocationDriftRow {
            ticker: tk,
            target_weight: tw,
            current_weight: cw,
            drift_weight: drift,
            drift_reporting: drift_rep,
            rebalance_shares: rebal_shares,
            action: action.to_string(),
        });
    }
    rows.sort_by(|a, b| b.drift_weight.abs().total_cmp(&a.drift_weight.abs()));

    AllocationDriftResponse {
        optimization_id: optimization_id.to_string(),
        optimization_name: optimization_name.to_string(),
        reporting_currency: reporting_currency.to_string(),
        current_nav_reporting,
        max_abs_drift,
        one_way_rebalance_turnover: 0.5 * l1_drift,
        rows,
    }
}

/// Build a temporary `Portfolio` containing all non-CASH universe tickers (uniform provisional
/// weights) so `fit_book_model_in_relative_basis` can estimate betas & residuals for both
/// current holdings AND candidate hedge sleeves in one batch.
pub fn build_universe_fitting_portfolio(
    name: &str,
    universe_tickers: &[String],
    benchmark: Option<String>,
) -> Result<Portfolio> {
    let market_tickers: Vec<&String> = universe_tickers
        .iter()
        .filter(|t| t.as_str() != CASH_TICKER)
        .collect();
    if market_tickers.is_empty() {
        return Err(NamiError::Validation(
            "Optimizer universe must contain at least one non-CASH ticker.".to_string(),
        ));
    }
    let w = 1.0 / (market_tickers.len() as f64);
    let mut holdings = IndexMap::with_capacity(market_tickers.len());
    for t in market_tickers {
        holdings.insert(t.clone(), w);
    }
    Portfolio::new(name, "Optimizer universe", holdings, benchmark)
}
