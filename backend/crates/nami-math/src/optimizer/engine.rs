use super::*;

/// Helper converting Stress Pack scenario specs into [`OptimizerScenarioInput`] entries.
pub fn scenario_inputs_from_stress_pack(
    specs: &[StressScenarioSpec],
    selected_keys: &[String],
) -> Vec<OptimizerScenarioInput> {
    let filter_set: HashSet<String> = selected_keys
        .iter()
        .map(|k| k.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty())
        .collect();
    specs
        .iter()
        .map(|s| {
            let include_in_objective =
                filter_set.is_empty() || filter_set.contains(&s.key.to_ascii_lowercase());
            OptimizerScenarioInput {
                key: s.key.clone(),
                name: s.name.clone(),
                shocks_abs: s.shocks.clone(),
                is_custom: false,
                include_in_objective,
                include_in_comparison: true,
            }
        })
        .collect()
}

/// Run the institutional factor-risk & stress-aware portfolio optimizer end to end.
/// A linear weight constraint over a subset of universe tickers (e.g., tag, sector,
/// asset class, currency, or account group). Overlapping tags work cleanly because each
/// bound adds its own linear row `sum_{i in tickers} w_i <= max` / `>= min` without
/// double-counting portfolio NAV.
#[derive(Debug, Clone)]
pub struct GroupWeightBound {
    pub label: String,
    pub tickers: Vec<String>,
    pub min_weight: Option<f64>,
    pub max_weight: Option<f64>,
}

/// Ceiling-round a decimal turnover weight to 2 percentage decimal places (e.g. `0.119925` -> `12.00`%).
/// Prevents UI/MCP suggestions like `11.99%` from still failing the `1e-8` hard turnover gate.
pub fn ceil_pct_2dp(dec: f64) -> f64 {
    if !dec.is_finite() || dec <= 0.0 {
        return 0.0;
    }
    ((dec * 10_000.0 - 1e-9).ceil() / 100.0).max(0.0)
}

/// Per-account, per-instrument lot metadata carried into executable trade allocation so
/// multi-account holdings (e.g. 208 + 107 + 110 shares across 3 accounts) and distinct
/// instruments sharing a risk proxy (e.g. `ETH-USD` and `ETHX-USD`) are never pooled into
/// an invalid single-account order.
#[derive(Debug, Clone)]
pub struct AccountLotQuote {
    pub account: String,
    pub owner: Option<String>,
    pub tax_wrapper: Option<String>,
    pub instrument_id: Option<String>,
    pub actual_ticker: String,
    pub instrument_name: String,
    pub currency: String,
    pub mark_price_local: Option<f64>,
    pub fx_rate_to_reporting: Option<f64>,
    pub unit_multiplier: f64,
    pub current_shares: Option<f64>,
    pub current_mtm_reporting: f64,
    pub locked: bool,
    pub is_proxy_mapped: bool,
    pub proxy_weight: f64,
}

/// Live mark-to-market price & holding context for one ticker used to convert optimizer
/// target weights into exact executable share counts (`Buy +14 sh`, `Sell -100 sh`).
#[derive(Debug, Clone)]
pub struct ExecutablePositionQuote {
    pub ticker: String,
    pub instrument_name: String,
    pub currency: String,
    pub mark_price_local: Option<f64>,
    pub fx_rate_to_reporting: Option<f64>,
    pub unit_multiplier: f64,
    pub current_shares: Option<f64>,
    pub current_mtm_reporting: Option<f64>,
    pub account_scope: Option<String>,
    pub owner_scope: Option<String>,
    pub binding_constraints: Vec<String>,
    /// Underlying per-account / per-instrument executable lots feeding this risk sleeve.
    pub account_lots: Vec<AccountLotQuote>,
}

/// Per-account starting cash entry for independent account-level funding verification.
#[derive(Debug, Clone)]
pub struct AccountCashSeed {
    pub account: String,
    pub owner: Option<String>,
    pub currency: String,
    pub available_cash_reporting: f64,
}

/// Inputs for computing an executable share-quantity trade plan + post-rounding risk verification.
#[derive(Debug, Clone)]
pub struct ExecutablePlanInput {
    pub reporting_currency: String,
    pub current_nav_reporting: f64,
    /// Optional FX rate converting `1 USD -> reporting_currency` so `*_usd` wire fields stay strictly in USD.
    pub usd_to_reporting_rate: Option<f64>,
    pub rounding_mode: ShareRoundingMode,
    pub min_trade_amount_reporting: f64,
    pub quotes: IndexMap<String, ExecutablePositionQuote>,
    pub household_notes: Vec<String>,
    pub account_cash_seeds: Vec<AccountCashSeed>,
    pub available_cash_only: bool,
    pub owner_isolation: bool,
    pub proxy_mappings: Vec<ProxyTradeMapping>,
    /// True when the input book is weights-only (no actual recorded share/unit quantities).
    pub is_hypothetical_weights: bool,
    /// True when an explicit NAV was supplied (or actual holdings exist); when `false` on a
    /// weights-only book, only hypothetical notionals are emitted without inventing share counts.
    pub has_declared_nav: bool,
}

/// Default exchange lot size for executable share rounding.
pub fn default_lot_size_for_ticker(ticker: &str, mode: ShareRoundingMode) -> f64 {
    let up = ticker.trim().to_ascii_uppercase();
    if up == CASH_TICKER || up.starts_with("CASH:") || up.starts_with("CASH-") {
        return 1.0;
    }
    if up.ends_with("-USD") || up == "BTC" || up == "ETH" || up == "ETHX" {
        return match mode {
            ShareRoundingMode::Fractional => 1e-8,
            ShareRoundingMode::Integer | ShareRoundingMode::ExchangeLot => 0.0001,
        };
    }
    match mode {
        ShareRoundingMode::Fractional => 1e-8,
        ShareRoundingMode::Integer => 1.0,
        ShareRoundingMode::ExchangeLot => {
            if up.ends_with(".T") || up.ends_with(".SI") || up.ends_with(".HK") {
                100.0
            } else {
                1.0
            }
        }
    }
}

pub(super) fn round_to_lot(qty: f64, lot: f64) -> f64 {
    if !qty.is_finite() || lot <= 0.0 {
        return qty;
    }
    (qty / lot).round() * lot
}

/// Public entry point — keeps backward compatibility for callers without group/executable options.
pub fn optimize_portfolio_math(
    input: &OptimizePortfolioInput<'_>,
) -> Result<PortfolioOptimizeResponse> {
    optimize_portfolio_math_extended(input, &[], None)
}

/// Extended optimization entry point supporting arbitrary linear group constraints
/// (tags, sectors, asset classes, currencies) and exact executable share-quantity plans
/// with independent post-solve, frontier, and post-rounding verification.
pub fn optimize_portfolio_math_extended(
    input: &OptimizePortfolioInput<'_>,
    extra_group_bounds: &[GroupWeightBound],
    executable_input: Option<&ExecutablePlanInput>,
) -> Result<PortfolioOptimizeResponse> {
    const MAX_VIEWS: usize = 32;
    const MAX_FACTOR_BOUNDS: usize = 28;
    const MAX_TICKER_BOUNDS: usize = 100;
    const MAX_WEIGHT_BOUND_ABS: f64 = 5.0;
    const MAX_FACTOR_BOUND_ABS: f64 = 50.0;
    // Deterministic iteration budget across frontier points (replaces wall-clock timeout so
    // frontier outputs are invariant across CPU speed and container load).
    const MAX_FRONTIER_CUMULATIVE_ITERS: usize = 12_000;

    let n = input.universe_tickers.len();
    if n == 0 {
        return Err(NamiError::Validation(
            "Portfolio optimizer requires at least one holding.".to_string(),
        ));
    }
    if input.views.len() > MAX_VIEWS {
        return Err(NamiError::Validation(format!(
            "At most {MAX_VIEWS} expected-return views are supported (got {}).",
            input.views.len()
        )));
    }
    if input.factor_bounds.len() > MAX_FACTOR_BOUNDS {
        return Err(NamiError::Validation(format!(
            "At most {MAX_FACTOR_BOUNDS} factor bounds are supported (got {}).",
            input.factor_bounds.len()
        )));
    }
    if input.ticker_bounds.len() > MAX_TICKER_BOUNDS {
        return Err(NamiError::Validation(format!(
            "At most {MAX_TICKER_BOUNDS} ticker bounds are supported (got {}).",
            input.ticker_bounds.len()
        )));
    }

    // Strict input validation — reject malformed parameters instead of silently dropping/clamping.
    if let Some(ra) = input.risk_aversion {
        if !ra.is_finite() || ra <= 0.0 || ra > 100.0 {
            return Err(NamiError::Validation(format!(
                "risk_aversion must be finite and in (0, 100] (got {ra})."
            )));
        }
    }
    if !input.transaction_cost_bps.is_finite()
        || input.transaction_cost_bps < 0.0
        || input.transaction_cost_bps > 500.0
    {
        return Err(NamiError::Validation(format!(
            "transaction_cost_bps must be finite and in [0, 500] (got {}).",
            input.transaction_cost_bps
        )));
    }
    if !input.min_position_weight.is_finite()
        || input.min_position_weight < 0.0
        || input.min_position_weight > 1.0
    {
        return Err(NamiError::Validation(format!(
            "min_position_weight must be finite and in [0, 1] (got {}).",
            input.min_position_weight
        )));
    }
    if let Some(mw) = input.max_weight {
        if !mw.is_finite() || mw <= 0.0 || mw > MAX_WEIGHT_BOUND_ABS {
            return Err(NamiError::Validation(format!(
                "max_weight must be finite and in (0, {MAX_WEIGHT_BOUND_ABS}] (got {mw})."
            )));
        }
    }
    if let Some(mn) = input.min_weight {
        if !mn.is_finite() || mn.abs() > MAX_WEIGHT_BOUND_ABS {
            return Err(NamiError::Validation(format!(
                "min_weight must be finite and within ±{MAX_WEIGHT_BOUND_ABS} (got {mn})."
            )));
        }
        if input.book_mode == OptimizationBookMode::LongOnly && mn < 0.0 {
            return Err(NamiError::Validation(format!(
                "min_weight ({:.2}%) cannot be negative in Long-only mode.",
                mn * 100.0
            )));
        }
    }
    if let Some(to) = input.max_turnover {
        if !to.is_finite() || to < 0.0 || to > 5.0 {
            return Err(NamiError::Validation(format!(
                "max_turnover must be finite and in [0, 5] (got {to})."
            )));
        }
    }
    if let Some(mg) = input.max_gross_exposure {
        if !mg.is_finite() || mg <= 0.0 || mg > 5.0 {
            return Err(NamiError::Validation(format!(
                "max_gross_exposure must be finite and in (0, 5] (got {mg})."
            )));
        }
        if input.book_mode == OptimizationBookMode::FundedLongShort && mg < 1.0 - 1e-9 {
            return Err(NamiError::Validation(format!(
                "max_gross_exposure ({:.1}%) must be at least 100% in Funded Long/Short mode.",
                mg * 100.0
            )));
        }
    }
    if let Some(ml) = input.max_stress_loss {
        if !ml.is_finite() || ml <= 0.0 || ml >= 1.0 {
            return Err(NamiError::Validation(format!(
                "max_stress_loss must be a positive decimal in (0, 1) (e.g. 0.15 for -15% floor; got {ml})."
            )));
        }
    }

    // Build starting weight vector w0 aligned with universe_tickers.
    let mut w0 = DVector::<f64>::zeros(n);
    for (i, t) in input.universe_tickers.iter().enumerate() {
        let val = input.current_holdings.get(t).copied().unwrap_or(0.0);
        if !val.is_finite() {
            return Err(NamiError::Validation(format!(
                "Starting weight for ticker '{t}' is not finite."
            )));
        }
        w0[i] = val;
    }

    let risk_aversion = input.risk_aversion.unwrap_or(DEFAULT_RISK_AVERSION);
    let tc_bps = input.transaction_cost_bps;
    let tc_rate = tc_bps / 10_000.0;

    let mut warnings: Vec<String> = Vec::new();
    let mut pre_diagnostics: Vec<OptimizerConstraintDiagnostic> = Vec::new();
    let mut conflicting_constraints: Vec<String> = Vec::new();

    let model = build_risk_model(input, &w0, risk_aversion, &mut warnings)?;

    let locked_set: HashSet<String> = input
        .locked_tickers
        .iter()
        .map(|t| t.trim().to_ascii_uppercase())
        .filter(|t| !t.is_empty())
        .collect();
    let excluded_set: HashSet<String> = input
        .excluded_tickers
        .iter()
        .map(|t| t.trim().to_ascii_uppercase())
        .filter(|t| !t.is_empty())
        .collect();

    // Resolved default bounds — always disclosed separately from caller's requested bounds.
    let active_non_excluded = input
        .universe_tickers
        .iter()
        .filter(|t| !excluded_set.contains(&t.to_ascii_uppercase()))
        .count()
        .max(1);
    let default_max_w = match input.book_mode {
        OptimizationBookMode::LongOnly => (1.5 / (active_non_excluded as f64)).clamp(0.25, 1.0),
        OptimizationBookMode::FundedLongShort | OptimizationBookMode::DollarNeutral => {
            (1.5 / (active_non_excluded as f64)).clamp(0.25, 0.50)
        }
    };
    let default_min_w = match input.book_mode {
        OptimizationBookMode::LongOnly => 0.0,
        OptimizationBookMode::FundedLongShort | OptimizationBookMode::DollarNeutral => -0.20,
    };

    let global_max_w = input.max_weight.unwrap_or(default_max_w);
    let global_min_w = input.min_weight.unwrap_or(default_min_w);
    if global_min_w > global_max_w {
        return Err(NamiError::Validation(format!(
            "min_weight ({:.2}%) exceeds effective max_weight ({:.2}%).",
            global_min_w * 100.0,
            global_max_w * 100.0
        )));
    }

    let mut orig_lower = DVector::<f64>::from_element(n, global_min_w);
    let mut orig_upper = DVector::<f64>::from_element(n, global_max_w);

    // Apply per-ticker bounds, exclusions, and locks.
    let ticker_bounds_upper: IndexMap<String, &OptimizerBound> = input
        .ticker_bounds
        .iter()
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v))
        .collect();

    let mut proven_infeasible = false;
    for (i, t) in input.universe_tickers.iter().enumerate() {
        let up = t.to_ascii_uppercase();
        let tb_opt = ticker_bounds_upper.get(&up).copied();
        let check_bound = |val: f64, kind: &str| -> Result<f64> {
            if !val.is_finite() || val.abs() > MAX_WEIGHT_BOUND_ABS {
                return Err(NamiError::Validation(format!(
                    "Ticker '{up}' {kind} bound must be finite and within ±{:.0}%.",
                    MAX_WEIGHT_BOUND_ABS * 100.0
                )));
            }
            if input.book_mode == OptimizationBookMode::LongOnly && val < 0.0 {
                return Err(NamiError::Validation(format!(
                    "Ticker '{up}' {kind} bound ({:.1}%) cannot be negative in Long-only mode.",
                    val * 100.0
                )));
            }
            Ok(val)
        };
        // Validate explicit per-ticker bounds BEFORE checking locks/exclusions so conflicts are never overwritten.
        let parsed_tb: Option<(Option<f64>, Option<f64>, Option<f64>)> = if let Some(b) = tb_opt {
            let mn = match b.min {
                Some(v) => Some(check_bound(v, "min")?),
                None => None,
            };
            let mx = match b.max {
                Some(v) => Some(check_bound(v, "max")?),
                None => None,
            };
            let tg = match b.target {
                Some(v) => Some(check_bound(v, "target")?),
                None => None,
            };
            if let (Some(a), Some(c)) = (mn, mx) {
                if a > c + 1e-12 {
                    return Err(NamiError::Validation(format!(
                        "Ticker '{up}' min bound ({:.2}%) exceeds max bound ({:.2}%).",
                        a * 100.0,
                        c * 100.0
                    )));
                }
            }
            if let Some(tv) = tg {
                if let Some(a) = mn {
                    if tv < a - TOL_BOX {
                        return Err(NamiError::Validation(format!(
                            "Ticker '{up}' target ({:.2}%) conflicts with min bound ({:.2}%).",
                            tv * 100.0,
                            a * 100.0
                        )));
                    }
                }
                if let Some(c) = mx {
                    if tv > c + TOL_BOX {
                        return Err(NamiError::Validation(format!(
                            "Ticker '{up}' target ({:.2}%) conflicts with max bound ({:.2}%).",
                            tv * 100.0,
                            c * 100.0
                        )));
                    }
                }
            }
            Some((mn, mx, tg))
        } else {
            None
        };

        if locked_set.contains(&up) && excluded_set.contains(&up) {
            if w0[i].abs() > TOL_BOX {
                proven_infeasible = true;
                let msg = format!(
                    "Ticker '{up}' is both locked at {:.2}% and excluded (0.0%).",
                    w0[i] * 100.0
                );
                conflicting_constraints.push(format!("locked:{up} vs excluded:{up}"));
                pre_diagnostics.push(OptimizerConstraintDiagnostic {
                    constraint: format!("lock_vs_exclude:{up}"),
                    status: "infeasible".to_string(),
                    target: format!("locked {:.2}% and excluded 0.0%", w0[i] * 100.0),
                    achieved: "conflict".to_string(),
                    message: msg,
                    requested_limit: Some(0.0),
                    effective_limit: Some(0.0),
                    achieved_value: Some(w0[i]),
                    slack: Some(-w0[i].abs()),
                    units: Some("weight_decimal".to_string()),
                    stage: Some("pre_check".to_string()),
                    reason: Some("locked_and_excluded_conflict".to_string()),
                });
            }
            orig_lower[i] = 0.0;
            orig_upper[i] = 0.0;
            continue;
        }
        if excluded_set.contains(&up) {
            if let Some((mn, mx, tg)) = parsed_tb {
                let conflict = tg.is_some_and(|tv| tv.abs() > TOL_BOX)
                    || mn.is_some_and(|a| a > TOL_BOX)
                    || mx.is_some_and(|c| c < -TOL_BOX);
                if conflict {
                    proven_infeasible = true;
                    let req = tg.or(mn).or(mx).unwrap_or(0.0);
                    let msg = format!(
                        "Proven infeasible: ticker '{up}' is excluded (0.0%) but ticker_bounds requires {:.2}%.",
                        req * 100.0
                    );
                    conflicting_constraints.push(format!("excluded:{up} vs ticker_bounds:{up}"));
                    pre_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: format!("exclude_vs_bound:{up}"),
                        status: "infeasible".to_string(),
                        target: format!("excluded 0.0% and ticker_bounds {:.2}%", req * 100.0),
                        achieved: "conflict".to_string(),
                        message: msg,
                        requested_limit: Some(req),
                        effective_limit: Some(0.0),
                        achieved_value: Some(0.0),
                        slack: Some(-req.abs()),
                        units: Some("weight_decimal".to_string()),
                        stage: Some("pre_check".to_string()),
                        reason: Some("excluded_and_ticker_bound_conflict".to_string()),
                    });
                }
            }
            orig_lower[i] = 0.0;
            orig_upper[i] = 0.0;
            continue;
        }
        if locked_set.contains(&up) {
            if let Some((mn, mx, tg)) = parsed_tb {
                let conflict_reason = if let Some(tv) = tg {
                    if (tv - w0[i]).abs() > TOL_BOX {
                        Some((tv, format!("target {:.2}%", tv * 100.0)))
                    } else {
                        None
                    }
                } else if let Some(a) = mn {
                    if w0[i] < a - TOL_BOX {
                        Some((a, format!("min {:.2}%", a * 100.0)))
                    } else {
                        None
                    }
                } else if let Some(c) = mx {
                    if w0[i] > c + TOL_BOX {
                        Some((c, format!("max {:.2}%", c * 100.0)))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((lim, desc)) = conflict_reason {
                    proven_infeasible = true;
                    let msg = format!(
                        "Proven infeasible: ticker '{up}' is locked at {:.2}% which conflicts with ticker_bounds {desc}.",
                        w0[i] * 100.0
                    );
                    conflicting_constraints
                        .push(format!("locked:{up} vs ticker_bounds:{up} ({desc})"));
                    pre_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: format!("lock_vs_bound:{up}"),
                        status: "infeasible".to_string(),
                        target: format!("locked {:.2}% and {desc}", w0[i] * 100.0),
                        achieved: format!("{:.2}%", w0[i] * 100.0),
                        message: msg,
                        requested_limit: Some(lim),
                        effective_limit: Some(w0[i]),
                        achieved_value: Some(w0[i]),
                        slack: Some(-(w0[i] - lim).abs()),
                        units: Some("weight_decimal".to_string()),
                        stage: Some("pre_check".to_string()),
                        reason: Some("locked_and_ticker_bound_conflict".to_string()),
                    });
                }
            }
            orig_lower[i] = w0[i];
            orig_upper[i] = w0[i];
            continue;
        }
        if let Some((mn, mx, tg)) = parsed_tb {
            if let Some(tv) = tg {
                orig_lower[i] = tv;
                orig_upper[i] = tv;
            } else {
                if let Some(a) = mn {
                    orig_lower[i] = a;
                }
                if let Some(c) = mx {
                    orig_upper[i] = c;
                }
                if orig_lower[i] > orig_upper[i] + 1e-12 {
                    return Err(NamiError::Validation(format!(
                        "Ticker '{up}' effective min bound ({:.2}%) exceeds max bound ({:.2}%).",
                        orig_lower[i] * 100.0,
                        orig_upper[i] * 100.0
                    )));
                }
            }
        }
        if model.is_cash[i] && input.book_mode == OptimizationBookMode::LongOnly {
            orig_lower[i] = orig_lower[i].max(0.0);
            orig_upper[i] = orig_upper[i].max(orig_lower[i]);
        }
    }

    let net_sum = match input.book_mode {
        OptimizationBookMode::LongOnly | OptimizationBookMode::FundedLongShort => 1.0,
        OptimizationBookMode::DollarNeutral => 0.0,
    };

    let current_gross: f64 = w0.iter().map(|x| x.abs()).sum();
    let max_gross = match input.book_mode {
        OptimizationBookMode::LongOnly => None,
        OptimizationBookMode::FundedLongShort => Some(input.max_gross_exposure.unwrap_or(1.6)),
        OptimizationBookMode::DollarNeutral => Some(
            input
                .max_gross_exposure
                .unwrap_or_else(|| current_gross.clamp(1.0, 2.0)),
        ),
    };
    let min_gross = match input.book_mode {
        OptimizationBookMode::DollarNeutral => Some(max_gross.unwrap_or(1.0) * 0.95),
        _ => None,
    };
    let max_turnover = input.max_turnover;

    let requested_constraints = OptimizerConstraintSummary {
        max_weight: input.max_weight,
        min_weight: input.min_weight,
        max_gross_exposure: input.max_gross_exposure,
        max_turnover: input.max_turnover,
        min_position_weight: input.min_position_weight,
        transaction_cost_bps: input.transaction_cost_bps,
        max_stress_loss: input.max_stress_loss,
        net_exposure_target: net_sum,
        default_max_weight_applied: false,
        default_min_weight_applied: false,
        turnover_definition: TURNOVER_DEFINITION.to_string(),
    };
    let effective_constraints = OptimizerConstraintSummary {
        max_weight: Some(global_max_w),
        min_weight: Some(global_min_w),
        max_gross_exposure: max_gross,
        max_turnover,
        min_position_weight: input.min_position_weight,
        transaction_cost_bps: tc_bps,
        max_stress_loss: input.max_stress_loss,
        net_exposure_target: net_sum,
        default_max_weight_applied: input.max_weight.is_none(),
        default_min_weight_applied: input.min_weight.is_none(),
        turnover_definition: TURNOVER_DEFINITION.to_string(),
    };

    // Keep ORIGINAL constraints untouched for independent validation; build a separate
    // relaxed `solve_box` ONLY if proven infeasible so we can return a clearly labeled
    // relaxed illustration without ever claiming feasibility or hiding violations.
    let orig_box = BoxConstraints {
        lower: orig_lower.clone(),
        upper: orig_upper.clone(),
        net_sum,
        max_gross,
        min_gross,
        max_turnover,
        w0: w0.clone(),
    };
    let mut solve_lower = orig_lower.clone();
    let mut solve_upper = orig_upper.clone();
    let mut solve_max_turnover = max_turnover;

    // Pre-solve exact mathematical feasibility certificates.
    let sum_l: f64 = orig_lower.iter().sum();
    let sum_u: f64 = orig_upper.iter().sum();
    if sum_u < net_sum - TOL_NET_SUM {
        proven_infeasible = true;
        let min_needed = if active_non_excluded > 0 {
            net_sum / (active_non_excluded as f64)
        } else {
            1.0
        };
        conflicting_constraints.push(format!(
            "max_weight ({:.2}% across {} active names sums to {:.2}% < {:.2}% net target)",
            global_max_w * 100.0,
            active_non_excluded,
            sum_u * 100.0,
            net_sum * 100.0
        ));
        pre_diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "max_weight".to_string(),
            status: "infeasible".to_string(),
            target: format!("<= {:.2}% per holding", global_max_w * 100.0),
            achieved: format!(
                "Sum of upper bounds = {:.2}% (need {:.2}%)",
                sum_u * 100.0,
                net_sum * 100.0
            ),
            message: format!(
                "Proven infeasible: single-position cap ({:.2}%{}) across {} eligible holdings can sum to at most {:.2}%, below the {:.0}% net target. Raise max_weight to at least {:.2}% or add candidate tickers.",
                global_max_w * 100.0,
                if input.max_weight.is_none() { " default" } else { "" },
                active_non_excluded,
                sum_u * 100.0,
                net_sum * 100.0,
                min_needed * 100.0
            ),
            requested_limit: input.max_weight,
            effective_limit: Some(global_max_w),
            achieved_value: Some(sum_u),
            slack: Some(sum_u - net_sum),
            units: Some("weight_decimal".to_string()),
            stage: Some("pre_check".to_string()),
            reason: Some("sum_upper_below_net_target".to_string()),
        });
        for i in 0..n {
            let up = input.universe_tickers[i].to_ascii_uppercase();
            if !locked_set.contains(&up) && !excluded_set.contains(&up) {
                solve_upper[i] = solve_upper[i].max(min_needed + 0.02);
            }
        }
    } else if sum_l > net_sum + TOL_NET_SUM {
        proven_infeasible = true;
        conflicting_constraints.push(format!(
            "min_weight (sum of lower bounds {:.2}% > {:.2}% net target)",
            sum_l * 100.0,
            net_sum * 100.0
        ));
        pre_diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "min_weight".to_string(),
            status: "infeasible".to_string(),
            target: format!("sum(lower) <= {:.2}%", net_sum * 100.0),
            achieved: format!("{:.2}%", sum_l * 100.0),
            message: format!(
                "Proven infeasible: minimum position weights sum to {:.2}%, exceeding the {:.0}% net-exposure target. Lower min_weight or unlock holdings.",
                sum_l * 100.0,
                net_sum * 100.0
            ),
            requested_limit: input.min_weight,
            effective_limit: Some(global_min_w),
            achieved_value: Some(sum_l),
            slack: Some(net_sum - sum_l),
            units: Some("weight_decimal".to_string()),
            stage: Some("pre_check".to_string()),
            reason: Some("sum_lower_above_net_target".to_string()),
        });
        for i in 0..n {
            let up = input.universe_tickers[i].to_ascii_uppercase();
            if !locked_set.contains(&up) && !excluded_set.contains(&up) {
                solve_lower[i] = if input.book_mode == OptimizationBookMode::LongOnly {
                    0.0
                } else {
                    solve_lower[i].min(-0.25)
                };
                solve_upper[i] = solve_upper[i].max(solve_lower[i]);
            }
        }
    }

    // Exact analytical minimum one-way turnover for Box ∩ NetSum (and valid lower bound when
    // additional linear factor/group/stress or gross constraints are present).
    let has_extra_constraints = !input.factor_bounds.is_empty()
        || !extra_group_bounds.is_empty()
        || input.max_stress_loss.is_some()
        || max_gross.is_some();
    let min_required_turnover = min_box_sum_turnover(&w0, &orig_lower, &orig_upper, net_sum);
    let suggested_min_turnover = min_required_turnover.map(|m| ceil_pct_2dp(m) / 100.0);
    if let (Some(req_to), Some(min_to)) = (max_turnover, min_required_turnover) {
        if min_to > req_to + TOL_TURNOVER {
            proven_infeasible = true;
            let gap_pp = (min_to - req_to) * 100.0;
            let suggested_pct = ceil_pct_2dp(min_to);
            let bound_kind = if has_extra_constraints {
                "lower bound on required one-way turnover"
            } else {
                "exact minimum required one-way turnover"
            };
            let mut offenders: Vec<String> = Vec::new();
            for i in 0..n {
                if w0[i] > orig_upper[i] + TOL_BOX {
                    offenders.push(format!(
                        "{} ({:.2}% > {:.2}% cap)",
                        model.tickers[i],
                        w0[i] * 100.0,
                        orig_upper[i] * 100.0
                    ));
                } else if w0[i] < orig_lower[i] - TOL_BOX {
                    offenders.push(format!(
                        "{} ({:.2}% < {:.2}% floor)",
                        model.tickers[i],
                        w0[i] * 100.0,
                        orig_lower[i] * 100.0
                    ));
                }
            }
            let cap_source = if input.max_weight.is_none() {
                format!("default max_weight ({:.2}%)", global_max_w * 100.0)
            } else {
                format!("max_weight ({:.2}%)", global_max_w * 100.0)
            };
            conflicting_constraints.push(format!(
                "max_turnover <= {:.2}% conflicts with {} ({}: {:.4}%, suggested cap >= {:.2}%, gap: {:.2} percentage points{})",
                req_to * 100.0,
                cap_source,
                bound_kind,
                min_to * 100.0,
                suggested_pct,
                gap_pp,
                if offenders.is_empty() {
                    String::new()
                } else {
                    format!("; positions outside bounds: {}", offenders.join(", "))
                }
            ));
            pre_diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: "max_turnover_vs_bounds".to_string(),
                status: "infeasible".to_string(),
                target: format!("max_turnover <= {:.2}%", req_to * 100.0),
                achieved: format!(
                    "{} = {:.4}% (suggested >= {:.2}%, gap +{:.2} pp)",
                    if has_extra_constraints {
                        "minimum turnover lower bound"
                    } else {
                        "exact minimum required turnover"
                    },
                    min_to * 100.0,
                    suggested_pct,
                    gap_pp
                ),
                message: format!(
                    "Proven infeasible: satisfying {} requires at least {:.4}% one-way turnover ({}, {}), which exceeds the requested {:.2}% turnover cap by {:.2} percentage points. Raise max_turnover to at least {:.2}% or widen position bounds.",
                    cap_source,
                    min_to * 100.0,
                    if has_extra_constraints {
                        "box/net lower bound"
                    } else {
                        "exact box/net minimum"
                    },
                    if offenders.is_empty() {
                        "net exposure adjustment".to_string()
                    } else {
                        offenders.join(", ")
                    },
                    req_to * 100.0,
                    gap_pp,
                    suggested_pct
                ),
                requested_limit: Some(req_to),
                effective_limit: Some(min_to),
                achieved_value: Some(min_to),
                slack: Some(req_to - min_to),
                units: Some("weight_decimal".to_string()),
                stage: Some("pre_check".to_string()),
                reason: Some("min_turnover_exceeds_cap".to_string()),
            });
            // For the explicitly labeled relaxed illustration only, solve at `min_to` so the
            // user can see the closest box-valid portfolio while `feasible = false` & `trade_ready = false`.
            solve_max_turnover = Some(min_to);
        }
    }

    // Check max_gross lower bound against Box ∩ NetSum.
    if let Some(mg) = max_gross {
        let zeros = DVector::<f64>::zeros(n);
        if let Some(min_gross_possible) = min_box_sum_l1(&zeros, &orig_lower, &orig_upper, net_sum)
        {
            if min_gross_possible > mg + TOL_GROSS {
                proven_infeasible = true;
                conflicting_constraints.push(format!(
                    "max_gross_exposure <= {:.2}% conflicts with bounds (minimum possible gross = {:.2}%)",
                    mg * 100.0,
                    min_gross_possible * 100.0
                ));
                pre_diagnostics.push(OptimizerConstraintDiagnostic {
                    constraint: "max_gross_exposure".to_string(),
                    status: "infeasible".to_string(),
                    target: format!("<= {:.2}%", mg * 100.0),
                    achieved: format!("minimum possible gross = {:.2}%", min_gross_possible * 100.0),
                    message: format!(
                        "Proven infeasible: bounds require gross exposure >= {:.2}%, exceeding max_gross_exposure {:.2}%.",
                        min_gross_possible * 100.0,
                        mg * 100.0
                    ),
                    requested_limit: input.max_gross_exposure,
                    effective_limit: Some(mg),
                    achieved_value: Some(min_gross_possible),
                    slack: Some(mg - min_gross_possible),
                    units: Some("weight_decimal".to_string()),
                    stage: Some("pre_check".to_string()),
                    reason: Some("min_gross_exceeds_cap".to_string()),
                });
            }
        }
    }

    let solve_box = BoxConstraints {
        lower: solve_lower,
        upper: solve_upper,
        net_sum,
        max_gross,
        min_gross,
        max_turnover: solve_max_turnover,
        w0: w0.clone(),
    };

    // Select stress scenarios used in objective & stress floor.
    let objective_scenario_indices: Vec<usize> = input
        .scenarios
        .iter()
        .enumerate()
        .filter(|(_, s)| s.include_in_objective)
        .map(|(i, _)| i)
        .collect();

    // Build linear inequalities: factor bounds, group/tag/sector/currency/owner bounds, stress floors.
    let mut ineqs: Vec<LinearInequality> = Vec::new();
    let factor_idx: IndexMap<String, usize> = model
        .factors
        .iter()
        .enumerate()
        .map(|(i, f)| (f.to_ascii_uppercase(), i))
        .collect();

    for (raw_f, bound) in input.factor_bounds {
        let fk = raw_f.trim().to_ascii_uppercase();
        let Some(&fi) = factor_idx.get(&fk) else {
            warnings.push(format!("Ignored factor bound on unknown factor '{fk}'."));
            continue;
        };
        let row = DVector::from_fn(n, |j, _| model.b_abs[(fi, j)]);
        if let Some(target) = bound.target {
            if !target.is_finite() || target.abs() > MAX_FACTOR_BOUND_ABS {
                return Err(NamiError::Validation(format!(
                    "Factor '{fk}' target ({target}) must be finite and within ±{MAX_FACTOR_BOUND_ABS}."
                )));
            }
            let tol_band = 0.005;
            ineqs.push(LinearInequality {
                label: format!("Factor {fk} target (upper)"),
                target_desc: format!("{target:+.2}"),
                coeffs: row.clone(),
                rhs: target + tol_band,
                report_scale: 1.0,
                is_percent: false,
                tol: TOL_FACTOR,
                units: "factor_beta",
                requested_limit: target,
            });
            ineqs.push(LinearInequality {
                label: format!("Factor {fk} target (lower)"),
                target_desc: format!("{target:+.2}"),
                coeffs: -row.clone(),
                rhs: -(target - tol_band),
                report_scale: -1.0,
                is_percent: false,
                tol: TOL_FACTOR,
                units: "factor_beta",
                requested_limit: target,
            });
        } else {
            if let Some(mn) = bound.min {
                if !mn.is_finite() || mn.abs() > MAX_FACTOR_BOUND_ABS {
                    return Err(NamiError::Validation(format!(
                        "Factor '{fk}' min bound ({mn}) must be finite and within ±{MAX_FACTOR_BOUND_ABS}."
                    )));
                }
            }
            if let Some(mx) = bound.max {
                if !mx.is_finite() || mx.abs() > MAX_FACTOR_BOUND_ABS {
                    return Err(NamiError::Validation(format!(
                        "Factor '{fk}' max bound ({mx}) must be finite and within ±{MAX_FACTOR_BOUND_ABS}."
                    )));
                }
            }
            if let (Some(mn), Some(mx)) = (bound.min, bound.max) {
                if mn > mx {
                    return Err(NamiError::Validation(format!(
                        "Factor '{fk}' min bound ({mn:+.2}) exceeds max bound ({mx:+.2})."
                    )));
                }
            }
            if let Some(mx) = bound.max {
                ineqs.push(LinearInequality {
                    label: format!("Factor {fk} max"),
                    target_desc: format!("<= {mx:+.2}"),
                    coeffs: row.clone(),
                    rhs: mx,
                    report_scale: 1.0,
                    is_percent: false,
                    tol: TOL_FACTOR,
                    units: "factor_beta",
                    requested_limit: mx,
                });
            }
            if let Some(mn) = bound.min {
                ineqs.push(LinearInequality {
                    label: format!("Factor {fk} min"),
                    target_desc: format!(">= {mn:+.2}"),
                    coeffs: -row,
                    rhs: -mn,
                    report_scale: -1.0,
                    is_percent: false,
                    tol: TOL_FACTOR,
                    units: "factor_beta",
                    requested_limit: mn,
                });
            }
        }
    }

    // Apply arbitrary group linear bounds (tags, sectors, asset classes, currencies, owners).
    let ticker_idx_upper: IndexMap<String, usize> = model
        .tickers
        .iter()
        .enumerate()
        .map(|(i, t)| (t.to_ascii_uppercase(), i))
        .collect();
    for gb in extra_group_bounds {
        let mut row = DVector::<f64>::zeros(n);
        let mut matched = 0_usize;
        for tk in &gb.tickers {
            if let Some(&idx) = ticker_idx_upper.get(&tk.trim().to_ascii_uppercase()) {
                row[idx] = 1.0;
                matched += 1;
            }
        }
        if matched == 0 {
            continue;
        }
        if let (Some(mn), Some(mx)) = (gb.min_weight, gb.max_weight) {
            if mn > mx + 1e-12 {
                return Err(NamiError::Validation(format!(
                    "Group bound '{}' min ({:.2}%) exceeds max ({:.2}%).",
                    gb.label,
                    mn * 100.0,
                    mx * 100.0
                )));
            }
        }
        if let Some(mx) = gb.max_weight.filter(|v| v.is_finite()) {
            ineqs.push(LinearInequality {
                label: format!("{} max", gb.label),
                target_desc: format!("<= {:.2}%", mx * 100.0),
                coeffs: row.clone(),
                rhs: mx,
                report_scale: 1.0,
                is_percent: true,
                tol: TOL_GROUP_WEIGHT,
                units: "weight_decimal",
                requested_limit: mx,
            });
        }
        if let Some(mn) = gb.min_weight.filter(|v| v.is_finite()) {
            ineqs.push(LinearInequality {
                label: format!("{} min", gb.label),
                target_desc: format!(">= {:.2}%", mn * 100.0),
                coeffs: -row,
                rhs: -mn,
                report_scale: -1.0,
                is_percent: true,
                tol: TOL_GROUP_WEIGHT,
                units: "weight_decimal",
                requested_limit: mn,
            });
        }
    }

    if let Some(max_loss) = input.max_stress_loss {
        let floor_indices: Vec<usize> = if objective_scenario_indices.is_empty() {
            (0..input.scenarios.len()).collect()
        } else {
            objective_scenario_indices.clone()
        };
        for idx in floor_indices {
            let sc = &input.scenarios[idx];
            ineqs.push(LinearInequality {
                label: format!("Stress floor ({})", sc.name),
                target_desc: format!(">= -{:.2}%", max_loss * 100.0),
                coeffs: -model.scenario_returns[idx].clone(),
                rhs: max_loss,
                report_scale: -1.0,
                is_percent: true,
                tol: TOL_STRESS,
                units: "return_decimal",
                requested_limit: -max_loss,
            });
        }
    }

    if input.goal == OptimizationGoal::TrackBenchmark && model.bench_linear_c.is_none() {
        warnings.push(
            "No benchmark ticker was specified for Track Benchmark; minimizing active deviation from current holdings."
                .to_string(),
        );
    }
    if input.goal == OptimizationGoal::FactorTarget && ineqs.is_empty() {
        warnings.push(
            "No factor bounds or stress floor provided for Factor Target; portfolio stays near current weights."
                .to_string(),
        );
    }

    // Solve primary optimization problem + feasibility-preserving dust cleanup.
    let raw_outcome = solve_for_goal(
        input.goal,
        input.book_mode,
        &model,
        &solve_box,
        &ineqs,
        tc_rate,
        input.risk_aversion,
        &objective_scenario_indices,
    );
    let outcome = cleanup_dust_positions(
        raw_outcome,
        input.goal,
        input.book_mode,
        &model,
        &orig_box,
        &solve_box,
        &ineqs,
        tc_rate,
        input.risk_aversion,
        &objective_scenario_indices,
        input.min_position_weight,
        &locked_set,
        &excluded_set,
        input.max_weight,
        global_max_w,
        input.min_weight,
        global_min_w,
        &mut warnings,
    );

    let w_opt = &outcome.weights;

    // Shared independent final validation against ORIGINAL requested/effective hard constraints!
    let final_val = validate_weights_independently(
        w_opt,
        &model.tickers,
        &orig_box,
        &ineqs,
        &locked_set,
        &excluded_set,
        "continuous_solve",
        input.max_weight,
        global_max_w,
        input.min_weight,
        global_min_w,
    );

    let feasible = !proven_infeasible && final_val.feasible;
    let converged = outcome.converged && feasible;
    let mut diagnostics = pre_diagnostics;
    diagnostics.extend(final_val.diagnostics);
    for c in final_val.conflicting {
        if !conflicting_constraints.contains(&c) {
            conflicting_constraints.push(c);
        }
    }
    if !feasible {
        warnings.push(
            "Returned weights are a RELAXED ILLUSTRATION ONLY because the requested hard constraints could not all be satisfied; blocked from trade-ready export and save-as-target."
                .to_string(),
        );
    }

    let (current_summary, cur_mrc, cur_pcr) = summarize_portfolio(&model, &w0, input.scenarios);
    let (opt_summary, opt_mrc, opt_pcr) = summarize_portfolio(&model, w_opt, input.scenarios);

    let turnover_one_way = final_val.turnover_one_way;
    let estimated_cost_bps = turnover_one_way * tc_bps;
    // Keep `*_usd` strictly in USD across all 9 reporting currencies while also emitting
    // `*_reporting` in the run's reporting currency (Blocker D1).
    let usd_to_rep_rate: Option<f64> = if let Some(exec) = executable_input {
        if exec.reporting_currency.eq_ignore_ascii_case("USD") {
            Some(1.0)
        } else {
            exec.usd_to_reporting_rate
                .filter(|r| r.is_finite() && *r > 0.0)
        }
    } else {
        Some(1.0)
    };
    let estimated_cost_reporting = input
        .portfolio_nav
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|nav| nav * (estimated_cost_bps / 10_000.0));
    let estimated_cost_usd = match (estimated_cost_reporting, usd_to_rep_rate) {
        (Some(rep), Some(rate)) => Some(rep / rate),
        _ => None,
    };

    // Price each frontier selection against the same starting portfolio.
    let point_detail = |w_pt: &DVector<f64>,
                        summary: OptimizerPortfolioSummary,
                        pt_mrc: &DVector<f64>,
                        pt_pcr: &DVector<f64>| {
        let mut trades: Vec<OptimizerTradeRow> = Vec::with_capacity(n);
        for i in 0..n {
            let cw = w0[i];
            let ow = if w_pt[i].abs() < 1e-12 { 0.0 } else { w_pt[i] };
            let dw = ow - cw;
            let is_cand = input.candidate_tickers.contains(&model.tickers[i]);
            if is_cand && cw.abs() < 1e-6 && ow.abs() < 1e-6 {
                continue;
            }
            let action = if dw.abs() < 1e-4 {
                "hold"
            } else if is_cand && cw.abs() < 1e-6 && ow > 0.0 {
                "add_hedge"
            } else if cw > 1e-6 && ow.abs() < 1e-6 {
                "exit"
            } else if cw < -1e-6 && ow >= -1e-6 {
                "cover"
            } else if ow < -1e-6 && dw < 0.0 {
                "short"
            } else if dw > 0.0 {
                "buy"
            } else {
                "sell"
            };
            let notional_delta_reporting = input
                .portfolio_nav
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|nav| nav * dw);
            let notional_delta_usd = match (notional_delta_reporting, usd_to_rep_rate) {
                (Some(rep), Some(rate)) => Some(rep / rate),
                _ => None,
            };

            trades.push(OptimizerTradeRow {
                ticker: model.tickers[i].clone(),
                current_weight: cw,
                optimized_weight: ow,
                delta_weight: dw,
                current_risk_share: cur_pcr[i],
                optimized_risk_share: pt_pcr[i],
                marginal_risk: pt_mrc[i],
                implied_return_annual: model.expected_returns[i],
                notional_delta_usd,
                notional_delta_reporting,
                action: action.to_string(),
                is_candidate: is_cand,
            });
        }
        trades.sort_by(|a, b| {
            b.delta_weight
                .abs()
                .total_cmp(&a.delta_weight.abs())
                .then_with(|| {
                    b.optimized_weight
                        .abs()
                        .total_cmp(&a.optimized_weight.abs())
                })
        });

        let mut stress_comparison: Vec<OptimizerStressComparisonRow> = Vec::new();
        for (idx, sc) in input.scenarios.iter().enumerate() {
            if !sc.include_in_comparison {
                continue;
            }
            let c_pnl = model.scenario_returns[idx].dot(&w0);
            let o_pnl = model.scenario_returns[idx].dot(w_pt);
            stress_comparison.push(OptimizerStressComparisonRow {
                key: sc.key.clone(),
                name: sc.name.clone(),
                current_pnl: c_pnl,
                optimized_pnl: o_pnl,
                delta_pnl: o_pnl - c_pnl,
                is_custom: sc.is_custom,
            });
        }

        OptimizerFrontierDetail {
            summary,
            trades,
            stress_comparison,
        }
    };
    let OptimizerFrontierDetail {
        summary: opt_summary,
        trades,
        stress_comparison,
    } = point_detail(w_opt, opt_summary, &opt_mrc, &opt_pcr);

    // Build exact executable share-quantity trade plan + repair + post-rounding validation BEFORE
    // finalizing frontier labels so a blocked rounded endpoint is never labeled "Optimal".
    let cash_explicit_max = input.max_weight.is_some()
        || ticker_bounds_upper
            .get(CASH_TICKER)
            .is_some_and(|b| b.max.is_some() || b.target.is_some());
    let (reporting_currency, executable_plan) = if let Some(exec) = executable_input {
        let plan = build_executable_trade_plan_internal(
            &model,
            &w0,
            w_opt,
            &trades,
            input.scenarios,
            tc_bps,
            exec,
            &orig_box,
            &ineqs,
            &locked_set,
            &excluded_set,
            input.book_mode,
            feasible,
            input.max_weight,
            global_max_w,
            input.min_weight,
            global_min_w,
            cash_explicit_max,
        );
        (Some(exec.reporting_currency.clone()), Some(plan))
    } else {
        (None, None)
    };

    let rounded_ok = executable_plan
        .as_ref()
        .and_then(|p| p.rounded_feasible)
        .unwrap_or(true);
    let trade_ready = feasible && rounded_ok;

    // Every frontier point is validated independently; infeasible candidates are explicitly
    // marked `feasible: false, eligible: false` and blocked from selection.
    let mut frontier: Vec<OptimizerFrontierPoint> = Vec::new();
    if input.include_frontier {
        let cur_val = validate_weights_independently(
            &w0,
            &model.tickers,
            &orig_box,
            &ineqs,
            &locked_set,
            &excluded_set,
            "frontier_current",
            input.max_weight,
            global_max_w,
            input.min_weight,
            global_min_w,
        );
        frontier.push(OptimizerFrontierPoint {
            label: if cur_val.feasible {
                "Current".to_string()
            } else {
                "Current (reference)".to_string()
            },
            turnover: 0.0,
            annualized_vol: current_summary.annualized_vol,
            expected_return_annual: current_summary.expected_return_annual,
            worst_stress_pnl: current_summary.worst_stress_pnl,
            tracking_error: current_summary.tracking_error,
            holdings: current_summary.holdings.clone(),
            detail: Some(point_detail(
                &w0,
                current_summary.clone(),
                &cur_mrc,
                &cur_pcr,
            )),
            feasible: cur_val.feasible,
            eligible: cur_val.feasible,
            target_turnover_cap: Some(0.0),
            infeasibility_reason: if cur_val.feasible {
                None
            } else {
                Some(format!(
                    "Current portfolio is shown as a reference only (violates target constraints: {}).",
                    cur_val.conflicting.join("; ")
                ))
            },
        });

        let opt_to = turnover_one_way;
        if opt_to > 0.015 {
            let fracs = [0.15, 0.30, 0.50, 0.70, 0.85];
            let mut cumulative_frontier_iters: usize = 0;
            for &frac in &fracs {
                if cumulative_frontier_iters >= MAX_FRONTIER_CUMULATIVE_ITERS {
                    warnings.push(
                        "Frontier sweep stopped early after reaching deterministic iteration budget."
                            .to_string(),
                    );
                    break;
                }
                let cap = (opt_to * frac).max(0.005);
                let step_orig_box = BoxConstraints {
                    max_turnover: Some(cap),
                    ..orig_box.clone()
                };
                let step_solve_box = BoxConstraints {
                    max_turnover: Some(cap),
                    ..solve_box.clone()
                };
                let step_min_to =
                    min_box_sum_turnover(&w0, &orig_box.lower, &orig_box.upper, orig_box.net_sum);
                if step_min_to.is_some_and(|mt| cap < mt - TOL_TURNOVER) {
                    let mt = step_min_to.unwrap_or(0.0);
                    frontier.push(OptimizerFrontierPoint {
                        label: format!("{:.0}% TO (infeasible)", cap * 100.0),
                        turnover: cap,
                        annualized_vol: current_summary.annualized_vol,
                        expected_return_annual: current_summary.expected_return_annual,
                        worst_stress_pnl: current_summary.worst_stress_pnl,
                        tracking_error: current_summary.tracking_error,
                        holdings: IndexMap::new(),
                        detail: None,
                        feasible: false,
                        eligible: false,
                        target_turnover_cap: Some(cap),
                        infeasibility_reason: Some(format!(
                            "Turnover cap {:.2}% is below minimum required {:.4}% (suggested >= {:.2}%).",
                            cap * 100.0,
                            mt * 100.0,
                            ceil_pct_2dp(mt)
                        )),
                    });
                    continue;
                }
                let step_out = solve_for_goal(
                    input.goal,
                    input.book_mode,
                    &model,
                    &step_solve_box,
                    &ineqs,
                    tc_rate,
                    input.risk_aversion,
                    &objective_scenario_indices,
                );
                cumulative_frontier_iters =
                    cumulative_frontier_iters.saturating_add(step_out.iterations);
                let step_val = validate_weights_independently(
                    &step_out.weights,
                    &model.tickers,
                    &step_orig_box,
                    &ineqs,
                    &locked_set,
                    &excluded_set,
                    "frontier_step",
                    input.max_weight,
                    global_max_w,
                    input.min_weight,
                    global_min_w,
                );
                let within_req_cap = max_turnover
                    .is_none_or(|req_cap| step_val.turnover_one_way <= req_cap + TOL_TURNOVER);
                let pt_feasible = !proven_infeasible && step_val.feasible;
                let pt_eligible = pt_feasible && within_req_cap;
                let (pt_sum, pt_mrc, pt_pcr) =
                    summarize_portfolio(&model, &step_out.weights, input.scenarios);
                let pt_to = step_val.turnover_one_way;
                frontier.push(OptimizerFrontierPoint {
                    label: if pt_eligible {
                        format!("{:.1}% TO", pt_to * 100.0)
                    } else {
                        format!("{:.1}% TO (infeasible)", pt_to * 100.0)
                    },
                    turnover: pt_to,
                    annualized_vol: pt_sum.annualized_vol,
                    expected_return_annual: pt_sum.expected_return_annual,
                    worst_stress_pnl: pt_sum.worst_stress_pnl,
                    tracking_error: pt_sum.tracking_error,
                    holdings: if pt_eligible {
                        pt_sum.holdings.clone()
                    } else {
                        IndexMap::new()
                    },
                    detail: if pt_eligible {
                        Some(point_detail(&step_out.weights, pt_sum, &pt_mrc, &pt_pcr))
                    } else {
                        None
                    },
                    feasible: pt_feasible,
                    eligible: pt_eligible,
                    target_turnover_cap: Some(cap),
                    infeasibility_reason: if pt_eligible {
                        None
                    } else if !step_val.conflicting.is_empty() {
                        Some(step_val.conflicting.join("; "))
                    } else {
                        Some("Exceeds requested hard constraint limits.".to_string())
                    },
                });
            }
        }

        let terminal_label = if feasible && converged && rounded_ok {
            "Optimal".to_string()
        } else if feasible && !rounded_ok {
            "Continuous target (rounding blocked)".to_string()
        } else if feasible {
            "Feasible (not converged)".to_string()
        } else {
            "Relaxed illustration".to_string()
        };
        let terminal_reason = if trade_ready {
            None
        } else if !feasible {
            Some(conflicting_constraints.join("; "))
        } else {
            executable_plan.as_ref().and_then(|p| {
                p.rounding_diagnostics
                    .first()
                    .map(|d| d.message.clone())
                    .or_else(|| {
                        Some("Rounded share plan violated hard execution constraints.".to_string())
                    })
            })
        };
        frontier.push(OptimizerFrontierPoint {
            label: terminal_label,
            turnover: turnover_one_way,
            annualized_vol: opt_summary.annualized_vol,
            expected_return_annual: opt_summary.expected_return_annual,
            worst_stress_pnl: opt_summary.worst_stress_pnl,
            tracking_error: opt_summary.tracking_error,
            holdings: if trade_ready {
                opt_summary.holdings.clone()
            } else {
                IndexMap::new()
            },
            detail: None,
            feasible,
            eligible: trade_ready,
            target_turnover_cap: max_turnover,
            infeasibility_reason: terminal_reason,
        });
    }

    let (solver_status, optimality_status, feasibility_status) = if proven_infeasible {
        (
            "proven_infeasible".to_string(),
            "infeasible".to_string(),
            "proven_infeasible".to_string(),
        )
    } else if !feasible {
        (
            "infeasible_or_unconverged".to_string(),
            "infeasible".to_string(),
            "solver_non_converged".to_string(),
        )
    } else if !rounded_ok {
        (
            if converged {
                "optimal".to_string()
            } else {
                "feasible_not_converged".to_string()
            },
            if converged {
                "optimal".to_string()
            } else {
                "suboptimal_not_converged".to_string()
            },
            "rounded_plan_infeasible".to_string(),
        )
    } else if converged {
        (
            "optimal".to_string(),
            "optimal".to_string(),
            "validated_feasible".to_string(),
        )
    } else {
        (
            "feasible_not_converged".to_string(),
            "suboptimal_not_converged".to_string(),
            "validated_feasible".to_string(),
        )
    };

    Ok(PortfolioOptimizeResponse {
        portfolio_name: input.portfolio_name.to_string(),
        as_of: input.as_of.to_string(),
        goal: input.goal,
        book_mode: input.book_mode,
        benchmark_ticker: input.benchmark_ticker.map(str::to_string),
        portfolio_nav: input.portfolio_nav,
        reporting_currency,
        feasible,
        solver_status,
        solver_iterations: outcome.iterations,
        warnings,
        constraint_diagnostics: diagnostics,
        current: current_summary,
        optimized: opt_summary,
        trades,
        turnover_one_way,
        estimated_cost_bps,
        estimated_cost_usd,
        estimated_cost_reporting,
        stress_comparison,
        frontier,
        executable_plan,
        converged: Some(converged),
        optimality_status: Some(optimality_status),
        feasibility_status: Some(feasibility_status),
        trade_ready: Some(trade_ready),
        is_relaxed_illustration: Some(!feasible),
        min_required_turnover,
        suggested_min_turnover,
        conflicting_constraints,
        requested_constraints: Some(requested_constraints),
        effective_constraints: Some(effective_constraints),
        run_manifest: None,
        scope_kind: None,
        portfolio_id: None,
        group_id: None,
        portfolio_key: None,
        member_portfolio_ids: Vec::new(),
        disclaimer: DISCLAIMER_SHORT.to_string(),
    })
}
