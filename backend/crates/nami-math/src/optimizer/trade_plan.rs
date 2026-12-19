use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn build_executable_trade_plan_internal(
    model: &RiskModel,
    w0: &DVector<f64>,
    w_opt: &DVector<f64>,
    trades: &[OptimizerTradeRow],
    scenarios: &[OptimizerScenarioInput],
    tc_bps: f64,
    exec: &ExecutablePlanInput,
    orig_box: &BoxConstraints,
    ineqs: &[LinearInequality],
    locked_set: &HashSet<String>,
    excluded_set: &HashSet<String>,
    book_mode: OptimizationBookMode,
    continuous_feasible: bool,
    requested_max_w: Option<f64>,
    effective_max_w: f64,
    requested_min_w: Option<f64>,
    effective_min_w: f64,
    cash_explicit_max: bool,
) -> ExecutableTradePlan {
    let nav = exec.current_nav_reporting.max(1.0);
    let trade_by_ticker: IndexMap<String, &OptimizerTradeRow> = trades
        .iter()
        .map(|t| (t.ticker.to_ascii_uppercase(), t))
        .collect();

    struct DraftRow {
        idx: usize,
        ticker: String,
        up: String,
        cw: f64,
        ow: f64,
        price_local: Option<f64>,
        fx: f64,
        price_per_unit_rep: Option<f64>,
        lot: f64,
        cur_mtm: f64,
        current_shares: Option<f64>,
        target_shares_exact: Option<f64>,
        target_shares_rounded: Option<f64>,
        delta_shares: Option<f64>,
        target_mtm_rounded: f64,
        trade_amt: f64,
        locked: bool,
        excluded: bool,
        account_scope: Option<String>,
        owner_scope: Option<String>,
        currency: String,
        instrument_name: String,
        binding: Vec<String>,
    }

    let mut drafts: Vec<DraftRow> = Vec::with_capacity(model.tickers.len());
    let mut cash_idx: Option<usize> = None;

    for (i, tk) in model.tickers.iter().enumerate() {
        let up = tk.to_ascii_uppercase();
        let cw = w0[i];
        let ow = if w_opt[i].abs() < 1e-6 { 0.0 } else { w_opt[i] };
        let quote = exec.quotes.get(&up);
        let is_cash = model.is_cash[i] || up.starts_with("CASH");
        if is_cash {
            cash_idx = Some(i);
            continue;
        }
        if cw.abs() < 1e-6 && ow.abs() < 1e-6 {
            continue;
        }

        let is_locked = locked_set.contains(&up);
        let is_excluded = excluded_set.contains(&up);
        let currency = quote
            .map(|q| q.currency.clone())
            .unwrap_or_else(|| exec.reporting_currency.clone());
        let price_local = quote
            .and_then(|q| q.mark_price_local)
            .filter(|p| p.is_finite() && *p > 0.0);
        let fx_opt = quote
            .and_then(|q| q.fx_rate_to_reporting)
            .filter(|r| r.is_finite() && *r > 0.0);
        let needs_fx = !currency.eq_ignore_ascii_case(&exec.reporting_currency);
        let missing_fx = needs_fx && fx_opt.is_none();
        let fx = fx_opt.unwrap_or(1.0);
        let unit_mult = quote
            .map(|q| q.unit_multiplier)
            .filter(|m| m.is_finite() && *m > 0.0)
            .unwrap_or(1.0);
        let lot = default_lot_size_for_ticker(tk, exec.rounding_mode);

        let cur_mtm = quote
            .and_then(|q| q.current_mtm_reporting)
            .unwrap_or(nav * cw);
        let target_mtm_exact = nav * ow;

        // Exact unit-multiplier convention: Japanese funds quoted per 10,000 units carry
        // unit_multiplier = 0.0001, so price_per_unit = price_local * unit_mult * fx.
        let price_per_unit_rep = if missing_fx {
            None
        } else {
            price_local.map(|p| (p * unit_mult) * fx)
        };
        let emit_hypothetical_notional_only =
            exec.is_hypothetical_weights && !exec.has_declared_nav;
        let current_shares = if emit_hypothetical_notional_only {
            None
        } else {
            quote.and_then(|q| q.current_shares).or_else(|| {
                price_per_unit_rep
                    .filter(|v| *v > 1e-12)
                    .map(|p| cur_mtm / p)
            })
        };
        let target_shares_exact = if emit_hypothetical_notional_only {
            None
        } else {
            price_per_unit_rep
                .filter(|v| *v > 1e-12)
                .map(|p| target_mtm_exact / p)
        };

        let (target_shares_rounded, delta_shares, target_mtm_rounded, trade_amt) = if is_locked {
            (current_shares, current_shares.map(|_| 0.0), cur_mtm, 0.0)
        } else if is_excluded {
            match (current_shares, price_per_unit_rep) {
                (Some(cs), Some(p_rep)) => (Some(0.0), Some(-cs), 0.0, -cs * p_rep),
                _ => (None, None, 0.0, -cur_mtm),
            }
        } else if exec.is_hypothetical_weights && (ow - cw).abs() < 1e-8 {
            // Unchanged weight on a hypothetical weights-only book must never generate phantom
            // lot-rounding turnover against synthesized fractional starting shares.
            (current_shares, current_shares.map(|_| 0.0), cur_mtm, 0.0)
        } else {
            match (current_shares, target_shares_exact, price_per_unit_rep) {
                (Some(cs), Some(ts), Some(p_rep)) => {
                    let mut tr = if exec.is_hypothetical_weights {
                        let raw_delta = round_to_lot(ts - cs, lot);
                        let cand = cs + raw_delta;
                        if ow <= 1e-9 || (book_mode == OptimizationBookMode::LongOnly && cand < 0.0)
                        {
                            0.0
                        } else {
                            cand
                        }
                    } else {
                        let mut r = round_to_lot(ts, lot);
                        if book_mode == OptimizationBookMode::LongOnly && r < 0.0 {
                            r = 0.0;
                        }
                        r
                    };
                    if book_mode == OptimizationBookMode::LongOnly && tr < 0.0 {
                        tr = 0.0;
                    }
                    let mut ds = tr - cs;
                    let mut amt = ds * p_rep;
                    if amt.abs() < exec.min_trade_amount_reporting {
                        tr = cs;
                        ds = 0.0;
                        amt = 0.0;
                    }
                    (Some(tr), Some(ds), tr * p_rep, amt)
                }
                _ => {
                    let amt = target_mtm_exact - cur_mtm;
                    (None, None, target_mtm_exact, amt)
                }
            }
        };

        drafts.push(DraftRow {
            idx: i,
            ticker: tk.clone(),
            up,
            cw,
            ow,
            price_local,
            fx,
            price_per_unit_rep,
            lot,
            cur_mtm,
            current_shares,
            target_shares_exact,
            target_shares_rounded,
            delta_shares,
            target_mtm_rounded,
            trade_amt,
            locked: is_locked,
            excluded: is_excluded,
            account_scope: quote.and_then(|q| q.account_scope.clone()),
            owner_scope: quote.and_then(|q| q.owner_scope.clone()),
            currency,
            instrument_name: quote
                .map(|q| q.instrument_name.clone())
                .unwrap_or_else(|| tk.clone()),
            binding: quote
                .map(|q| q.binding_constraints.clone())
                .unwrap_or_default(),
        });
    }

    // Lot-preserving repair pass: if rounding pushed LongOnly cash negative, a position above
    // its upper weight cap, or one-way turnover above `max_turnover`, trim 1 lot at a time from
    // non-locked buys / overshoots and re-check.
    // Note: when `CASH` is not in the universe, positive/negative residual cash starts at 0.0
    // and changes to `res_cash / nav`, so true one-way turnover across the union of instruments
    // including cash MUST include `|res_cash / nav|`.
    let recompute_state = |drafts: &[DraftRow]| -> (DVector<f64>, f64, f64, f64, f64, f64) {
        let mut w_r = DVector::<f64>::zeros(model.tickers.len());
        let mut alloc = 0.0_f64;
        let mut cost = 0.0_f64;
        let mut buys = 0.0_f64;
        let mut sells = 0.0_f64;
        for d in drafts {
            alloc += d.target_mtm_rounded;
            w_r[d.idx] = d.target_mtm_rounded / nav;
            let c = d.trade_amt.abs() * (tc_bps / 10_000.0);
            if d.trade_amt > 1e-6 {
                buys += d.trade_amt;
                cost += c;
            } else if d.trade_amt < -1e-6 {
                sells += -d.trade_amt;
                cost += c;
            }
        }
        let res_cash = nav - alloc - cost;
        let cash_delta_w = if let Some(ci) = cash_idx {
            w_r[ci] = res_cash / nav;
            0.0
        } else {
            (res_cash / nav).abs()
        };
        let to = 0.5 * ((&w_r - w0).iter().map(|x| x.abs()).sum::<f64>() + cash_delta_w);
        (w_r, res_cash, to, buys, sells, cost)
    };

    if continuous_feasible {
        for _ in 0..256 {
            let (w_r, res_cash, to, _, _, _) = recompute_state(&drafts);
            let mut repaired = false;

            // 1. Trim any non-locked position whose rounded weight exceeds its upper cap.
            for d in drafts.iter_mut() {
                if d.locked || d.excluded {
                    continue;
                }
                if w_r[d.idx] > orig_box.upper[d.idx] + TOL_BOX {
                    if let (Some(tr), Some(cs), Some(p_rep)) = (
                        d.target_shares_rounded,
                        d.current_shares,
                        d.price_per_unit_rep,
                    ) {
                        let next_tr = (tr - d.lot).max(0.0);
                        if (next_tr - tr).abs() > 1e-12 {
                            d.target_shares_rounded = Some(next_tr);
                            d.delta_shares = Some(next_tr - cs);
                            d.target_mtm_rounded = next_tr * p_rep;
                            d.trade_amt = (next_tr - cs) * p_rep;
                            repaired = true;
                            break;
                        }
                    }
                }
            }
            if repaired {
                continue;
            }

            // 2. If LongOnly residual cash went negative (over-allocated after rounding + costs),
            //    trim 1 lot from the buy with largest rounding overshoot above target_shares_exact.
            if book_mode == OptimizationBookMode::LongOnly && res_cash < -1e-2 {
                let mut best_pos: Option<(usize, f64)> = None;
                for (di, d) in drafts.iter().enumerate() {
                    if d.locked || d.excluded || d.trade_amt <= 1e-6 {
                        continue;
                    }
                    if let (Some(tr), Some(ts), Some(cs), Some(p_rep)) = (
                        d.target_shares_rounded,
                        d.target_shares_exact,
                        d.current_shares,
                        d.price_per_unit_rep,
                    ) {
                        if tr - d.lot >= cs - 1e-9 && tr - d.lot >= 0.0 {
                            let overshoot = (tr - ts) * p_rep;
                            if best_pos.is_none_or(|(_, b)| overshoot > b) {
                                best_pos = Some((di, overshoot));
                            }
                        }
                    }
                }
                if let Some((di, _)) = best_pos {
                    let d = &mut drafts[di];
                    if let (Some(tr), Some(cs), Some(p_rep)) = (
                        d.target_shares_rounded,
                        d.current_shares,
                        d.price_per_unit_rep,
                    ) {
                        let next_tr = (tr - d.lot).max(0.0);
                        d.target_shares_rounded = Some(next_tr);
                        d.delta_shares = Some(next_tr - cs);
                        d.target_mtm_rounded = next_tr * p_rep;
                        d.trade_amt = (next_tr - cs) * p_rep;
                        repaired = true;
                    }
                }
            }
            if repaired {
                continue;
            }

            // 3. If rounded turnover exceeds max_turnover, step 1 lot closer to current_shares ONLY
            //    when doing so stays within box bounds AND strictly reduces total turnover (incl. cash).
            if let Some(max_to) = orig_box.max_turnover {
                if to > max_to + TOL_TURNOVER {
                    let mut best_step: Option<(usize, f64, f64)> = None;
                    for (di, d) in drafts.iter().enumerate() {
                        if d.locked || d.excluded || d.trade_amt.abs() <= 1e-6 {
                            continue;
                        }
                        if let (Some(tr), Some(cs), Some(p_rep)) = (
                            d.target_shares_rounded,
                            d.current_shares,
                            d.price_per_unit_rep,
                        ) {
                            let cand_tr = if tr > cs + 1e-9 {
                                (tr - d.lot).max(cs)
                            } else if tr < cs - 1e-9 {
                                (tr + d.lot).min(cs)
                            } else {
                                continue;
                            };
                            let next_w = (cand_tr * p_rep) / nav;
                            if next_w <= orig_box.upper[d.idx] + TOL_BOX
                                && next_w >= orig_box.lower[d.idx] - TOL_BOX
                            {
                                // Recompute candidate turnover including residual cash change.
                                let delta_mtm = (cand_tr - tr) * p_rep;
                                let old_fee = d.trade_amt.abs() * (tc_bps / 10_000.0);
                                let new_fee = ((cand_tr - cs) * p_rep).abs() * (tc_bps / 10_000.0);
                                let cand_res_cash = res_cash - delta_mtm - (new_fee - old_fee);
                                let mut cand_w = w_r.clone();
                                cand_w[d.idx] = next_w;
                                let cand_cash_w = if let Some(ci) = cash_idx {
                                    cand_w[ci] = cand_res_cash / nav;
                                    0.0
                                } else {
                                    (cand_res_cash / nav).abs()
                                };
                                let cand_to = 0.5
                                    * ((&cand_w - w0).iter().map(|x| x.abs()).sum::<f64>()
                                        + cand_cash_w);
                                let improvement = to - cand_to;
                                if improvement > 1e-9
                                    && best_step.is_none_or(|(_, b, _)| improvement > b)
                                {
                                    best_step = Some((di, improvement, cand_tr));
                                }
                            }
                        }
                    }
                    if let Some((di, _, next_tr)) = best_step {
                        let d = &mut drafts[di];
                        if let (Some(cs), Some(p_rep)) = (d.current_shares, d.price_per_unit_rep) {
                            d.target_shares_rounded = Some(next_tr);
                            d.delta_shares = Some(next_tr - cs);
                            d.target_mtm_rounded = next_tr * p_rep;
                            d.trade_amt = (next_tr - cs) * p_rep;
                            repaired = true;
                        }
                    }
                }
            }
            if !repaired {
                break;
            }
        }

        // Per-account single-lot fee/rounding repair: when an account's continuous target was
        // self-funded but lot rounding or trading fees push its ending cash slightly negative
        // (by at most one lot of an existing buy inside that account), trim that buy by 1 lot.
        // Genuine cross-account deficits (shortfall > 1 lot) are NEVER papered over and remain
        // flagged as `account_funding` shortfalls.
        if exec.account_cash_seeds.len() > 1 || exec.available_cash_only || exec.owner_isolation {
            let mut seed_cash: IndexMap<String, f64> = IndexMap::new();
            for s in &exec.account_cash_seeds {
                *seed_cash.entry(s.account.trim().to_string()).or_insert(0.0) +=
                    s.available_cash_reporting;
            }
            for _ in 0..8 {
                let mut acct_net: IndexMap<String, f64> = seed_cash.clone();
                for d in &drafts {
                    if let Some(ref acct) = d.account_scope {
                        let e = acct_net.entry(acct.clone()).or_insert(0.0);
                        let fee = d.trade_amt.abs() * (tc_bps / 10_000.0);
                        if d.trade_amt > 1e-6 {
                            *e -= d.trade_amt + fee;
                        } else if d.trade_amt < -1e-6 {
                            let avail_sell = if exec.available_cash_only {
                                0.0
                            } else {
                                -d.trade_amt
                            };
                            *e += avail_sell - fee;
                        }
                    }
                }
                let mut fixed_any = false;
                for (acct, ending) in acct_net {
                    if ending >= -1e-2 {
                        continue;
                    }
                    let shortfall = -ending;
                    // Find a buy row in this account where trimming 1 lot covers the rounding/fee gap.
                    let candidate_idx = drafts
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| {
                            d.account_scope.as_deref() == Some(acct.as_str())
                                && !d.locked
                                && !d.excluded
                                && d.trade_amt > 1e-6
                                && d.target_shares_rounded.is_some()
                                && d.price_per_unit_rep.is_some()
                                && d.current_shares.is_some()
                        })
                        .find_map(|(idx, d)| {
                            let tr = d.target_shares_rounded?;
                            let cs = d.current_shares?;
                            let p_rep = d.price_per_unit_rep?;
                            let step_cost = d.lot * p_rep * (1.0 + tc_bps / 10_000.0);
                            if tr - d.lot >= cs - 1e-9
                                && tr - d.lot >= 0.0
                                && step_cost + 1e-2 >= shortfall
                            {
                                Some(idx)
                            } else {
                                None
                            }
                        });
                    if let Some(idx) = candidate_idx {
                        let d = &mut drafts[idx];
                        if let (Some(tr), Some(cs), Some(p_rep)) = (
                            d.target_shares_rounded,
                            d.current_shares,
                            d.price_per_unit_rep,
                        ) {
                            let next_tr = (tr - d.lot).max(0.0);
                            d.target_shares_rounded = Some(next_tr);
                            d.delta_shares = Some(next_tr - cs);
                            d.target_mtm_rounded = next_tr * p_rep;
                            d.trade_amt = (next_tr - cs) * p_rep;
                            fixed_any = true;
                        }
                    }
                }
                if !fixed_any {
                    break;
                }
            }
        }
    }

    let (
        mut w_rounded,
        mut residual_cash,
        mut rounded_turnover,
        mut total_buy,
        mut total_sell,
        mut total_cost,
    ) = recompute_state(&drafts);

    let mut rounding_diagnostics: Vec<OptimizerConstraintDiagnostic> = Vec::new();
    let mut rounded_ok = continuous_feasible;

    let mut rows: Vec<ExecutableTradePlanRow> = Vec::with_capacity(drafts.len() + 4);
    let mut trade_count = 0_usize;
    let mut any_lot_expanded = false;
    let cash_seed_by_acct: IndexMap<String, f64> = exec
        .account_cash_seeds
        .iter()
        .map(|s| (s.account.trim().to_string(), s.available_cash_reporting))
        .collect();

    for d in &drafts {
        let quote_lots: &[AccountLotQuote] = exec
            .quotes
            .get(&d.up)
            .map(|q| q.account_lots.as_slice())
            .unwrap_or(&[]);
        let needs_lot_expansion = quote_lots.len() > 1
            || quote_lots
                .iter()
                .any(|l| l.is_proxy_mapped || !l.actual_ticker.eq_ignore_ascii_case(&d.ticker));

        if !needs_lot_expansion {
            let single_lot = quote_lots.first();
            let est_cost = d.trade_amt.abs() * (tc_bps / 10_000.0);
            if d.trade_amt.abs() > 1e-6 {
                trade_count += 1;
            }
            let rw = d.target_mtm_rounded / nav;
            let action = if d.trade_amt.abs() < 1e-6 {
                "hold"
            } else if d.cur_mtm.abs() < 1e-6 && d.target_mtm_rounded > 0.0 {
                "add_hedge"
            } else if d.cur_mtm > 1e-6 && d.target_mtm_rounded.abs() < 1e-6 {
                "exit"
            } else if d.trade_amt > 0.0 {
                "buy"
            } else {
                "sell"
            };

            let reason = if !d.binding.is_empty() && action == "hold" {
                format!("Held unchanged ({})", d.binding.join(", "))
            } else if let Some(tr) = trade_by_ticker.get(&d.up) {
                let dr_pp = (tr.optimized_risk_share - tr.current_risk_share) * 100.0;
                if action == "add_hedge" {
                    format!(
                        "Introduces diversifying sleeve (target weight {:.1}%, marginal risk {:.1}%)",
                        rw * 100.0,
                        tr.marginal_risk * 100.0
                    )
                } else if dr_pp < -0.5 {
                    format!(
                        "Trims risk concentration ({:.1}% -> {:.1}% of portfolio risk)",
                        tr.current_risk_share * 100.0,
                        tr.optimized_risk_share * 100.0
                    )
                } else if dr_pp > 0.5 {
                    format!(
                        "Increases capital efficiency ({:.1}% -> {:.1}% of risk, implied return {:+.1}%)",
                        tr.current_risk_share * 100.0,
                        tr.optimized_risk_share * 100.0,
                        tr.implied_return_annual * 100.0
                    )
                } else if action == "hold" {
                    "Within rounding / minimum-trade threshold; no order required.".to_string()
                } else {
                    format!(
                        "Rebalances weight from {:.1}% to {:.1}% to satisfy objective & constraints.",
                        d.cw * 100.0,
                        rw * 100.0
                    )
                }
            } else {
                "Rebalanced to target allocation.".to_string()
            };

            rows.push(ExecutableTradePlanRow {
                ticker: d.ticker.clone(),
                instrument_name: d.instrument_name.clone(),
                currency: d.currency.clone(),
                mark_price_local: d.price_local,
                fx_rate_to_reporting: Some(d.fx),
                lot_size: d.lot,
                current_shares: d.current_shares,
                target_shares_exact: d.target_shares_exact,
                target_shares_rounded: d.target_shares_rounded,
                delta_shares: d.delta_shares,
                current_mtm_reporting: Some(d.cur_mtm),
                target_mtm_reporting: Some(d.target_mtm_rounded),
                trade_amount_reporting: Some(d.trade_amt),
                estimated_cost_reporting: Some(est_cost),
                current_weight: d.cw,
                target_weight_exact: d.ow,
                rounded_weight: rw,
                action: action.to_string(),
                account_scope: single_lot
                    .map(|l| l.account.clone())
                    .or_else(|| d.account_scope.clone()),
                owner_scope: single_lot
                    .and_then(|l| l.owner.clone())
                    .or_else(|| d.owner_scope.clone()),
                tax_wrapper: single_lot.and_then(|l| l.tax_wrapper.clone()),
                actual_ticker: Some(
                    single_lot
                        .map(|l| l.actual_ticker.clone())
                        .unwrap_or_else(|| d.ticker.clone()),
                ),
                instrument_id: single_lot.and_then(|l| l.instrument_id.clone()),
                is_proxy_mapped: single_lot.map(|l| l.is_proxy_mapped),
                risk_proxy_ticker: if single_lot.is_some_and(|l| l.is_proxy_mapped) {
                    Some(d.ticker.clone())
                } else {
                    None
                },
                available_shares_in_account: single_lot
                    .and_then(|l| l.current_shares)
                    .or(d.current_shares),
                binding_constraints: d.binding.clone(),
                reason,
            });
            continue;
        }

        // Multi-account or multi-instrument (e.g. ETH-USD + ETHX-USD) lot-by-lot allocation.
        // Never pool share counts across accounts or conflate distinct proxy-mapped instruments.
        any_lot_expanded = true;
        let mut ordered_lots: Vec<AccountLotQuote> = quote_lots.to_vec();
        let sleeve_delta_amt = d.trade_amt;
        if sleeve_delta_amt < -1e-6 {
            // Sells: allocate across unlocked direct holdings first, largest position first.
            ordered_lots.sort_by(|a, b| {
                a.locked
                    .cmp(&b.locked)
                    .then_with(|| a.is_proxy_mapped.cmp(&b.is_proxy_mapped))
                    .then_with(|| b.current_mtm_reporting.total_cmp(&a.current_mtm_reporting))
                    .then_with(|| a.account.cmp(&b.account))
                    .then_with(|| a.actual_ticker.cmp(&b.actual_ticker))
            });
        } else {
            // Buys/holds: prefer unlocked direct holdings in accounts with cash availability.
            ordered_lots.sort_by(|a, b| {
                a.locked
                    .cmp(&b.locked)
                    .then_with(|| a.is_proxy_mapped.cmp(&b.is_proxy_mapped))
                    .then_with(|| {
                        let ca = cash_seed_by_acct.get(&a.account).copied().unwrap_or(0.0);
                        let cb = cash_seed_by_acct.get(&b.account).copied().unwrap_or(0.0);
                        cb.total_cmp(&ca)
                    })
                    .then_with(|| b.current_mtm_reporting.total_cmp(&a.current_mtm_reporting))
                    .then_with(|| a.account.cmp(&b.account))
                    .then_with(|| a.actual_ticker.cmp(&b.actual_ticker))
            });
        }

        let mut remaining_amt = sleeve_delta_amt;
        let mut sleeve_rounded_mtm = 0.0_f64;
        for lot in &ordered_lots {
            let lot_size = default_lot_size_for_ticker(&lot.actual_ticker, exec.rounding_mode);
            let lot_fx = lot
                .fx_rate_to_reporting
                .filter(|r| r.is_finite() && *r > 0.0);
            let lot_needs_fx = !lot.currency.eq_ignore_ascii_case(&exec.reporting_currency);
            let lot_p_unit = if lot_needs_fx && lot_fx.is_none() {
                None
            } else {
                lot.mark_price_local
                    .filter(|p| p.is_finite() && *p > 0.0)
                    .map(|p| p * lot.unit_multiplier * lot_fx.unwrap_or(1.0))
            };
            let lot_cur_mtm = lot.current_mtm_reporting;
            let lot_cur_sh = lot.current_shares;
            let mut lot_binding = d.binding.clone();
            if lot.locked {
                if let Some(ref w) = lot.tax_wrapper {
                    let msg = format!("Wrapper preserved ({w} — {})", lot.actual_ticker);
                    if !lot_binding.contains(&msg) {
                        lot_binding.push(msg);
                    }
                } else if !lot_binding.iter().any(|b| b.contains("Locked")) {
                    lot_binding.push(format!("Locked lot ({})", lot.account));
                }
            }

            let (lot_target_exact_sh, lot_target_sh, lot_delta_sh, lot_target_mtm, lot_trade_amt) =
                if lot.locked || d.locked || remaining_amt.abs() <= 1e-6 {
                    (
                        lot_cur_sh,
                        lot_cur_sh,
                        lot_cur_sh.map(|_| 0.0),
                        lot_cur_mtm,
                        0.0,
                    )
                } else if remaining_amt < -1e-6 {
                    let want_sell_amt = -remaining_amt;
                    match (lot_cur_sh, lot_p_unit) {
                        (Some(cs), Some(p_rep)) if p_rep > 1e-12 => {
                            let max_sell_sh = if book_mode == OptimizationBookMode::LongOnly {
                                cs.max(0.0)
                            } else {
                                f64::INFINITY
                            };
                            let desired_sell_sh = (want_sell_amt / p_rep).min(max_sell_sh);
                            let mut sell_sh = round_to_lot(desired_sell_sh, lot_size);
                            if book_mode == OptimizationBookMode::LongOnly
                                && sell_sh > max_sell_sh + 1e-9
                            {
                                // Never oversell an account lot due to upward lot rounding.
                                sell_sh = if (max_sell_sh / lot_size
                                    - (max_sell_sh / lot_size).round())
                                .abs()
                                    < 1e-6
                                {
                                    max_sell_sh
                                } else {
                                    ((max_sell_sh / lot_size).floor() * lot_size).max(0.0)
                                };
                            }
                            let sell_amt = sell_sh * p_rep;
                            if sell_amt < exec.min_trade_amount_reporting {
                                (
                                    Some((cs - desired_sell_sh).max(0.0)),
                                    Some(cs),
                                    Some(0.0),
                                    lot_cur_mtm,
                                    0.0,
                                )
                            } else {
                                let tgt_sh = (cs - sell_sh).max(0.0);
                                remaining_amt += sell_amt;
                                if remaining_amt > 0.0 {
                                    remaining_amt = 0.0;
                                }
                                (
                                    Some((cs - desired_sell_sh).max(0.0)),
                                    Some(tgt_sh),
                                    Some(-sell_sh),
                                    tgt_sh * p_rep,
                                    -sell_amt,
                                )
                            }
                        }
                        _ => {
                            let sell_amt = if book_mode == OptimizationBookMode::LongOnly {
                                want_sell_amt.min(lot_cur_mtm.max(0.0))
                            } else {
                                want_sell_amt
                            };
                            if sell_amt < exec.min_trade_amount_reporting {
                                (None, None, None, lot_cur_mtm, 0.0)
                            } else {
                                remaining_amt += sell_amt;
                                if remaining_amt > 0.0 {
                                    remaining_amt = 0.0;
                                }
                                (
                                    None,
                                    None,
                                    None,
                                    (lot_cur_mtm - sell_amt).max(0.0),
                                    -sell_amt,
                                )
                            }
                        }
                    }
                } else {
                    // Buy allocation: route into this unlocked lot (first eligible lot absorbs unless capped).
                    let want_buy_amt = remaining_amt;
                    match (lot_cur_sh, lot_p_unit) {
                        (Some(cs), Some(p_rep)) if p_rep > 1e-12 => {
                            let desired_buy_sh = want_buy_amt / p_rep;
                            let buy_sh = round_to_lot(desired_buy_sh, lot_size).max(0.0);
                            let buy_amt = buy_sh * p_rep;
                            if buy_amt < exec.min_trade_amount_reporting {
                                (
                                    Some(cs + desired_buy_sh),
                                    Some(cs),
                                    Some(0.0),
                                    lot_cur_mtm,
                                    0.0,
                                )
                            } else {
                                remaining_amt = (remaining_amt - buy_amt).max(0.0);
                                let tgt_sh = cs + buy_sh;
                                (
                                    Some(cs + desired_buy_sh),
                                    Some(tgt_sh),
                                    Some(buy_sh),
                                    tgt_sh * p_rep,
                                    buy_amt,
                                )
                            }
                        }
                        _ => {
                            if want_buy_amt < exec.min_trade_amount_reporting {
                                (None, None, None, lot_cur_mtm, 0.0)
                            } else {
                                remaining_amt = 0.0;
                                (None, None, None, lot_cur_mtm + want_buy_amt, want_buy_amt)
                            }
                        }
                    }
                };

            sleeve_rounded_mtm += lot_target_mtm;
            let est_cost = lot_trade_amt.abs() * (tc_bps / 10_000.0);
            if lot_trade_amt.abs() > 1e-6 {
                trade_count += 1;
            }
            let lot_cw = lot_cur_mtm / nav;
            let lot_rw = lot_target_mtm / nav;
            let lot_action = if lot_trade_amt.abs() < 1e-6 {
                "hold"
            } else if lot_cur_mtm.abs() < 1e-6 && lot_target_mtm > 0.0 {
                "add_hedge"
            } else if lot_cur_mtm > 1e-6 && lot_target_mtm.abs() < 1e-6 {
                "exit"
            } else if lot_trade_amt > 0.0 {
                "buy"
            } else {
                "sell"
            };
            let lot_reason = if lot.locked && lot_action == "hold" {
                format!(
                    "Held unchanged in {} ({})",
                    lot.account,
                    lot.tax_wrapper.as_deref().unwrap_or("locked lot")
                )
            } else if lot.is_proxy_mapped {
                format!(
                    "Allocated to distinct instrument {} (risk proxy {}) in {}.",
                    lot.actual_ticker, d.ticker, lot.account
                )
            } else if lot_action == "hold" {
                format!(
                    "Held unchanged in {} within account lot bounds.",
                    lot.account
                )
            } else {
                format!(
                    "Account-allocated {} in {} (respects available lot inventory).",
                    lot_action, lot.account
                )
            };

            rows.push(ExecutableTradePlanRow {
                ticker: lot.actual_ticker.clone(),
                instrument_name: lot.instrument_name.clone(),
                currency: lot.currency.clone(),
                mark_price_local: lot.mark_price_local,
                fx_rate_to_reporting: Some(lot_fx.unwrap_or(1.0)),
                lot_size,
                current_shares: lot_cur_sh,
                target_shares_exact: lot_target_exact_sh,
                target_shares_rounded: lot_target_sh,
                delta_shares: lot_delta_sh,
                current_mtm_reporting: Some(lot_cur_mtm),
                target_mtm_reporting: Some(lot_target_mtm),
                trade_amount_reporting: Some(lot_trade_amt),
                estimated_cost_reporting: Some(est_cost),
                current_weight: lot_cw,
                target_weight_exact: lot_rw,
                rounded_weight: lot_rw,
                action: lot_action.to_string(),
                account_scope: Some(lot.account.clone()),
                owner_scope: lot.owner.clone(),
                tax_wrapper: lot.tax_wrapper.clone(),
                actual_ticker: Some(lot.actual_ticker.clone()),
                instrument_id: lot.instrument_id.clone(),
                is_proxy_mapped: Some(lot.is_proxy_mapped),
                risk_proxy_ticker: if lot.is_proxy_mapped {
                    Some(d.ticker.clone())
                } else {
                    None
                },
                available_shares_in_account: lot_cur_sh,
                binding_constraints: lot_binding,
                reason: lot_reason,
            });
        }

        // If unlocked lots across all accounts could not absorb the requested sell (e.g. locked
        // wrapper inventory prevented executing the continuous target), fail closed!
        if book_mode == OptimizationBookMode::LongOnly
            && sleeve_delta_amt < -1e-6
            && (-remaining_amt) > exec.min_trade_amount_reporting.max(1.0)
        {
            rounded_ok = false;
            let shortfall_amt = -remaining_amt;
            rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("account_inventory:{}", d.ticker),
                status: "violated".to_string(),
                target: "sell <= unlocked account inventory".to_string(),
                achieved: format!("unallocated sell {:.2} {}", shortfall_amt, exec.reporting_currency),
                message: format!(
                    "Unlocked account inventory for {} cannot execute the full target sale ({:.2} {} unallocated due to per-account share limits or preserved wrappers).",
                    d.ticker, shortfall_amt, exec.reporting_currency
                ),
                requested_limit: Some(0.0),
                effective_limit: Some(0.0),
                achieved_value: Some(-shortfall_amt),
                slack: Some(-shortfall_amt),
                units: Some("currency".to_string()),
                stage: Some("account_allocation".to_string()),
                reason: Some("sell_exceeds_unlocked_account_inventory".to_string()),
            });
        }
        w_rounded[d.idx] = sleeve_rounded_mtm / nav;
    }

    if any_lot_expanded {
        // Reconcile sleeve totals, residual cash, and turnover strictly from the emitted lot rows.
        let mut alloc = 0.0_f64;
        let mut buys = 0.0_f64;
        let mut sells = 0.0_f64;
        let mut cost = 0.0_f64;
        for r in &rows {
            alloc += r.target_mtm_reporting.unwrap_or(0.0);
            let amt = r.trade_amount_reporting.unwrap_or(0.0);
            let c = r.estimated_cost_reporting.unwrap_or(0.0);
            if amt > 1e-6 {
                buys += amt;
                cost += c;
            } else if amt < -1e-6 {
                sells += -amt;
                cost += c;
            }
        }
        total_buy = buys;
        total_sell = sells;
        total_cost = cost;
        residual_cash = nav - alloc - cost;
        let cash_delta_w = if let Some(ci) = cash_idx {
            w_rounded[ci] = residual_cash / nav;
            0.0
        } else {
            (residual_cash / nav).abs()
        };
        rounded_turnover =
            0.5 * ((&w_rounded - w0).iter().map(|x| x.abs()).sum::<f64>() + cash_delta_w);
    }

    // Fail-closed per-account share inventory check on EVERY emitted non-cash row:
    // never allow a LongOnly order to sell more units than that specific account holds.
    if book_mode == OptimizationBookMode::LongOnly {
        for r in &rows {
            let acct_label = r.account_scope.as_deref().unwrap_or("Unassigned");
            if let Some(tgt_sh) = r.target_shares_rounded {
                if tgt_sh < -1e-6 {
                    rounded_ok = false;
                    rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: format!("account_inventory:{acct_label}:{}", r.ticker),
                        status: "violated".to_string(),
                        target: ">= 0 shares in account".to_string(),
                        achieved: format!("{tgt_sh:.4} shares"),
                        message: format!(
                            "Long-only order for {} in '{}' would leave negative balance ({tgt_sh:.4} shares).",
                            r.ticker, acct_label
                        ),
                        requested_limit: Some(0.0),
                        effective_limit: Some(0.0),
                        achieved_value: Some(tgt_sh),
                        slack: Some(tgt_sh),
                        units: Some("shares".to_string()),
                        stage: Some("account_allocation".to_string()),
                        reason: Some("sell_exceeds_account_inventory".to_string()),
                    });
                }
            }
            if let (Some(avail), Some(delta)) = (r.available_shares_in_account, r.delta_shares) {
                if delta < -(avail + 1e-6) {
                    rounded_ok = false;
                    let excess = (-delta) - avail;
                    rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: format!("account_inventory:{acct_label}:{}", r.ticker),
                        status: "violated".to_string(),
                        target: format!("sell <= {avail:.4} shares in '{acct_label}'"),
                        achieved: format!("sell {:.4} shares", -delta),
                        message: format!(
                            "Order assigns sale of {:.4} units of {} to '{}' which only holds {:.4} units (oversold by {:.4}).",
                            -delta, r.ticker, acct_label, avail, excess
                        ),
                        requested_limit: Some(avail),
                        effective_limit: Some(avail),
                        achieved_value: Some(-delta),
                        slack: Some(-excess),
                        units: Some("shares".to_string()),
                        stage: Some("account_allocation".to_string()),
                        reason: Some("sell_exceeds_account_inventory".to_string()),
                    });
                }
            }
        }
    }

    if let Some(ci) = cash_idx {
        let cur_cash = nav * w0[ci];
        let target_cash = residual_cash;
        let delta_cash = target_cash - cur_cash;
        rows.push(ExecutableTradePlanRow {
            ticker: model.tickers[ci].clone(),
            instrument_name: format!("Cash ({})", exec.reporting_currency),
            currency: exec.reporting_currency.clone(),
            mark_price_local: Some(1.0),
            fx_rate_to_reporting: Some(1.0),
            lot_size: 1.0,
            // Cash is strictly a monetary balance — never report cash movements as share counts.
            current_shares: None,
            target_shares_exact: None,
            target_shares_rounded: None,
            delta_shares: None,
            current_mtm_reporting: Some(cur_cash),
            target_mtm_reporting: Some(target_cash),
            trade_amount_reporting: Some(delta_cash),
            estimated_cost_reporting: Some(0.0),
            current_weight: w0[ci],
            target_weight_exact: w_opt[ci],
            rounded_weight: w_rounded[ci],
            action: if delta_cash.abs() < 1.0 {
                "hold".to_string()
            } else if delta_cash > 0.0 {
                "raise_cash".to_string()
            } else {
                "deploy_cash".to_string()
            },
            account_scope: None,
            owner_scope: None,
            tax_wrapper: None,
            actual_ticker: None,
            instrument_id: None,
            is_proxy_mapped: None,
            risk_proxy_ticker: None,
            available_shares_in_account: None,
            binding_constraints: Vec::new(),
            reason: "Absorbs share-rounding residual and estimated trading costs.".to_string(),
        });
    }

    rows.sort_by(|a, b| {
        b.trade_amount_reporting
            .unwrap_or(0.0)
            .abs()
            .total_cmp(&a.trade_amount_reporting.unwrap_or(0.0).abs())
    });

    // Independent post-rounding constraint validation (checking residual cash, bounds,
    // turnover, linear inequalities, AND per-account cash/FX funding without cross-account netting).

    // For rounded validation, budget check accounts for explicit trading costs deducted from NAV.
    let mut rounded_box = orig_box.clone();
    if let Some(ci) = cash_idx {
        rounded_box.net_sum = (nav - total_cost) / nav;
        if !cash_explicit_max && residual_cash > nav * w_opt[ci] {
            // Unspent lot-rounding dust sits in the residual CASH buffer; don't let the default
            // equity single-name cap falsely reject residual cash when no explicit cash cap was set.
            let lot_dust_w = ((residual_cash - nav * w_opt[ci]) / nav).max(0.0);
            rounded_box.upper[ci] = (rounded_box.upper[ci] + lot_dust_w).min(1.0);
        }
    } else {
        // Without a CASH sleeve in the universe, residual cash sits outside w_rounded, so
        // non-cash weights sum to (nav - residual_cash - total_cost) / nav; check cash >= 0 directly.
        rounded_box.net_sum = w_rounded.iter().sum();
    }
    let post_val = validate_weights_independently(
        &w_rounded,
        &model.tickers,
        &rounded_box,
        ineqs,
        locked_set,
        excluded_set,
        "share_rounding",
        requested_max_w,
        effective_max_w,
        requested_min_w,
        effective_min_w,
    );
    if !post_val.feasible {
        rounded_ok = false;
    }
    for d in post_val.diagnostics {
        if d.status == "violated" || d.status == "infeasible" {
            rounding_diagnostics.push(d);
        }
    }

    // Missing mark price or required FX rate on any traded non-cash position MUST block execution.
    // Exception: validly valued manual-total / composite-proxy assets (e.g., a DC pension reported
    // as a lump-sum balance mapped via `proxy_mappings` with `current_shares == None` and positive
    // `current_mtm_reporting`) intentionally trade by monetary amount without fabricating ETF shares;
    // required FX rates are still strictly enforced for them.
    for d in &drafts {
        let needs_trade =
            !d.locked && ((d.ow - d.cw).abs() > 1e-6 || (d.excluded && d.cw.abs() > 1e-6));
        if !needs_trade {
            continue;
        }
        let quote = exec.quotes.get(&d.up);
        let has_fx = d.currency.eq_ignore_ascii_case(&exec.reporting_currency)
            || quote
                .and_then(|q| q.fx_rate_to_reporting)
                .is_some_and(|r| r.is_finite() && r > 0.0);
        let is_valid_monetary_proxy = quote.is_some_and(|q| {
            q.current_shares.is_none()
                && q.current_mtm_reporting
                    .is_some_and(|v| v.is_finite() && v > 0.0)
                && exec
                    .proxy_mappings
                    .iter()
                    .any(|m| m.proxy_ticker.eq_ignore_ascii_case(&d.up))
        });
        let missing_price = d.price_local.is_none() && !is_valid_monetary_proxy;
        if missing_price || !has_fx {
            rounded_ok = false;
            let kind = if missing_price && !has_fx {
                "missing mark price and required FX rate"
            } else if missing_price {
                "missing mark price"
            } else {
                "missing required FX rate"
            };
            rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("missing_mark_or_fx:{}", d.ticker),
                status: "violated".to_string(),
                target: "valid mark price & FX rate".to_string(),
                achieved: kind.to_string(),
                message: format!(
                    "Cannot build executable share order for {} ({} -> {}): {kind}.",
                    d.ticker, d.currency, exec.reporting_currency
                ),
                requested_limit: None,
                effective_limit: None,
                achieved_value: None,
                slack: None,
                units: Some("quote".to_string()),
                stage: Some("share_rounding".to_string()),
                reason: Some("missing_price_or_fx".to_string()),
            });
        }
    }

    // When `CASH` is not in the universe, `w_rounded` omits residual cash so `post_val.turnover_one_way`
    // would undercount one-way turnover; verify `rounded_turnover` (including residual cash) explicitly!
    if cash_idx.is_none() {
        if let Some(max_to) = orig_box.max_turnover {
            let to_viol = rounded_turnover - max_to;
            if to_viol > TOL_TURNOVER {
                rounded_ok = false;
                let already_reported = rounding_diagnostics
                    .iter()
                    .any(|d| d.constraint == "max_turnover");
                if !already_reported {
                    rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                        constraint: "max_turnover".to_string(),
                        status: "violated".to_string(),
                        target: format!("<= {:.2}%", max_to * 100.0),
                        achieved: format!("{:.4}%", rounded_turnover * 100.0),
                        message: format!(
                            "Rounded share plan one-way turnover {:.4}% (including {:.2} {} residual cash) exceeds requested turnover cap {:.2}% by {:.4}%.",
                            rounded_turnover * 100.0,
                            residual_cash,
                            exec.reporting_currency,
                            max_to * 100.0,
                            to_viol * 100.0
                        ),
                        requested_limit: Some(max_to),
                        effective_limit: Some(max_to),
                        achieved_value: Some(rounded_turnover),
                        slack: Some(max_to - rounded_turnover),
                        units: Some("weight_decimal".to_string()),
                        stage: Some("share_rounding".to_string()),
                        reason: Some("rounded_turnover_exceeds_cap".to_string()),
                    });
                }
            }
        }
    }

    if book_mode == OptimizationBookMode::LongOnly && residual_cash < -1e-2 {
        rounded_ok = false;
        rounding_diagnostics.push(OptimizerConstraintDiagnostic {
            constraint: "rounded_residual_cash".to_string(),
            status: "violated".to_string(),
            target: ">= 0.00".to_string(),
            achieved: format!("{residual_cash:.2} {}", exec.reporting_currency),
            message: format!(
                "Rounded share quantities + trading costs exceed portfolio NAV by {:.2} {} (negative residual cash).",
                -residual_cash, exec.reporting_currency
            ),
            requested_limit: Some(0.0),
            effective_limit: Some(0.0),
            achieved_value: Some(residual_cash),
            slack: Some(residual_cash),
            units: Some("currency".to_string()),
            stage: Some("share_rounding".to_string()),
            reason: Some("negative_residual_cash_after_rounding".to_string()),
        });
    }

    // Per-account cash & FX funding verification (NEVER net buys in Account A with sells in Account B).
    struct AccountFundingAccum {
        owner: Option<String>,
        currency: String,
        start_cash: f64,
        sells: f64,
        buys: f64,
        fees: f64,
    }
    let mut account_map: IndexMap<String, AccountFundingAccum> = IndexMap::new();
    for seed in &exec.account_cash_seeds {
        let key = seed.account.trim().to_string();
        let entry = account_map
            .entry(key)
            .or_insert_with(|| AccountFundingAccum {
                owner: seed.owner.clone(),
                currency: seed.currency.clone(),
                start_cash: 0.0,
                sells: 0.0,
                buys: 0.0,
                fees: 0.0,
            });
        entry.start_cash += seed.available_cash_reporting;
    }
    let mut unassigned_candidate_buys: Vec<(f64, f64, String, Option<String>)> = Vec::new();
    // Compute per-account funding strictly from the actual emitted per-account trade rows
    // (NOT pooled sleeve drafts), so multi-account sells credit each exact selling account!
    for r in &rows {
        let up = r.ticker.to_ascii_uppercase();
        if up == CASH_TICKER || up.starts_with("CASH-") || up.starts_with("CASH:") {
            continue;
        }
        let trade_amt = r.trade_amount_reporting.unwrap_or(0.0);
        let fee = r
            .estimated_cost_reporting
            .unwrap_or_else(|| trade_amt.abs() * (tc_bps / 10_000.0));
        if let Some(ref acct) = r.account_scope {
            let entry = account_map
                .entry(acct.clone())
                .or_insert_with(|| AccountFundingAccum {
                    owner: r.owner_scope.clone(),
                    currency: r.currency.clone(),
                    start_cash: 0.0,
                    sells: 0.0,
                    buys: 0.0,
                    fees: 0.0,
                });
            if entry.owner.is_none() && r.owner_scope.is_some() {
                entry.owner = r.owner_scope.clone();
            }
            if trade_amt > 1e-6 {
                entry.buys += trade_amt;
                entry.fees += fee;
            } else if trade_amt < -1e-6 {
                entry.sells += -trade_amt;
                entry.fees += fee;
            }
        } else if trade_amt > 1e-6 {
            unassigned_candidate_buys.push((
                trade_amt,
                fee,
                r.currency.clone(),
                r.owner_scope.clone(),
            ));
        } else if trade_amt < -1e-6 {
            let entry = account_map
                .entry("Unassigned / New Sleeve".to_string())
                .or_insert_with(|| AccountFundingAccum {
                    owner: r.owner_scope.clone(),
                    currency: r.currency.clone(),
                    start_cash: 0.0,
                    sells: 0.0,
                    buys: 0.0,
                    fees: 0.0,
                });
            entry.sells += -trade_amt;
            entry.fees += fee;
        }
    }

    // Route new candidate sleeve buys to existing accounts with positive remaining surplus.
    // Under `owner_isolation`, lock routing to the single owner with the largest funding surplus
    // so new candidate purchases never implicitly transfer capital across owners.
    let isolated_owner: Option<String> = if exec.owner_isolation {
        let mut by_owner: IndexMap<String, f64> = IndexMap::new();
        for acc in account_map.values() {
            let avail_sells = if exec.available_cash_only {
                0.0
            } else {
                acc.sells
            };
            let surp = (acc.start_cash + avail_sells - acc.buys - acc.fees).max(0.0);
            let owner_k = acc
                .owner
                .clone()
                .unwrap_or_else(|| "__default__".to_string());
            *by_owner.entry(owner_k).or_insert(0.0) += surp;
        }
        by_owner
            .into_iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(k, _)| k)
    } else {
        None
    };

    for (mut rem_buy, mut rem_fee, ccy, owner_scope) in unassigned_candidate_buys {
        // Prefer accounts matching the candidate currency and with largest positive surplus.
        let mut cand_accts: Vec<(String, f64, bool)> = account_map
            .iter()
            .filter_map(|(name, acc)| {
                if let Some(ref iso) = isolated_owner {
                    let ak = acc
                        .owner
                        .clone()
                        .unwrap_or_else(|| "__default__".to_string());
                    if &ak != iso {
                        return None;
                    }
                }
                let avail_sells = if exec.available_cash_only {
                    0.0
                } else {
                    acc.sells
                };
                let surp = (acc.start_cash + avail_sells - acc.buys - acc.fees).max(0.0);
                if surp > 1e-2 {
                    Some((name.clone(), surp, acc.currency.eq_ignore_ascii_case(&ccy)))
                } else {
                    None
                }
            })
            .collect();
        cand_accts.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.total_cmp(&a.1)));

        for (acct_name, surp, _) in cand_accts {
            if rem_buy + rem_fee <= 1e-6 {
                break;
            }
            let total_need = rem_buy + rem_fee;
            let take = surp.min(total_need);
            let frac = if total_need > 0.0 {
                (take / total_need).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if let Some(acc) = account_map.get_mut(&acct_name) {
                acc.buys += rem_buy * frac;
                acc.fees += rem_fee * frac;
            }
            rem_buy *= 1.0 - frac;
            rem_fee *= 1.0 - frac;
        }
        if rem_buy + rem_fee > 1e-2 {
            let entry = account_map
                .entry("Unassigned / New Sleeve".to_string())
                .or_insert_with(|| AccountFundingAccum {
                    owner: owner_scope,
                    currency: ccy,
                    start_cash: 0.0,
                    sells: 0.0,
                    buys: 0.0,
                    fees: 0.0,
                });
            entry.buys += rem_buy;
            entry.fees += rem_fee;
        }
    }

    let enforce_per_account =
        exec.account_cash_seeds.len() > 1 || exec.available_cash_only || exec.owner_isolation;
    let mut account_funding_checks: Vec<AccountFundingCheck> = Vec::new();
    for (
        acct,
        AccountFundingAccum {
            owner,
            currency: _ccy,
            start_cash,
            sells,
            buys,
            fees,
        },
    ) in account_map
    {
        let available_sells = if exec.available_cash_only { 0.0 } else { sells };
        let ending_cash = start_cash + available_sells - buys - fees;
        let funding_ok = if book_mode == OptimizationBookMode::LongOnly {
            ending_cash >= -1e-2
        } else {
            true
        };
        let shortfall = if funding_ok { 0.0 } else { -ending_cash };
        let note = if funding_ok {
            if exec.available_cash_only {
                "Funded strictly within existing account cash without relying on sale proceeds."
                    .to_string()
            } else {
                "Account buys + fees funded by starting account cash and same-account sales."
                    .to_string()
            }
        } else {
            format!(
                "Account '{}' has a funding shortfall of {:.2} {} after trading costs (never netted against other accounts).",
                acct, shortfall, exec.reporting_currency
            )
        };
        if enforce_per_account && !funding_ok {
            rounded_ok = false;
            rounding_diagnostics.push(OptimizerConstraintDiagnostic {
                constraint: format!("account_funding:{acct}"),
                status: "violated".to_string(),
                target: ">= 0.00 ending cash".to_string(),
                achieved: format!("{ending_cash:.2} {}", exec.reporting_currency),
                message: note.clone(),
                requested_limit: Some(0.0),
                effective_limit: Some(0.0),
                achieved_value: Some(ending_cash),
                slack: Some(ending_cash),
                units: Some("currency".to_string()),
                stage: Some("account_funding".to_string()),
                reason: Some("per_account_cash_shortfall".to_string()),
            });
        }
        account_funding_checks.push(AccountFundingCheck {
            account: acct,
            owner,
            // All monetary fields on AccountFundingCheck are expressed in `exec.reporting_currency`.
            currency: exec.reporting_currency.clone(),
            starting_cash_reporting: start_cash,
            sell_proceeds_reporting: sells,
            buy_cost_reporting: buys,
            estimated_fees_reporting: fees,
            ending_cash_reporting: ending_cash,
            funding_ok,
            shortfall_reporting: shortfall,
            note,
        });
    }

    let (post_summary, _, _) = summarize_portfolio(model, &w_rounded, scenarios);

    ExecutableTradePlan {
        reporting_currency: exec.reporting_currency.clone(),
        rounding_mode: exec.rounding_mode,
        current_nav_reporting: nav,
        target_nav_after_costs_reporting: (nav - total_cost).max(0.0),
        total_buy_reporting: total_buy,
        total_sell_reporting: total_sell,
        estimated_trading_cost_reporting: total_cost,
        residual_cash_reporting: residual_cash,
        post_rounding_vol: Some(post_summary.annualized_vol),
        post_rounding_worst_stress: Some(post_summary.worst_stress_pnl),
        trade_count,
        rows,
        household_notes: exec.household_notes.clone(),
        rounded_feasible: Some(rounded_ok),
        rounded_turnover_one_way: Some(rounded_turnover),
        rounding_diagnostics,
        account_funding_checks,
        proxy_mappings: exec.proxy_mappings.clone(),
        is_hypothetical_weights: exec.is_hypothetical_weights,
    }
}
