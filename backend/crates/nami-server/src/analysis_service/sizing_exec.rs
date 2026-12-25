use super::*;

/// Input for executing a previewed position size across matched markets ($0 engine runs).
#[derive(Debug, Clone, Default)]
pub struct MultiMarketSizeTestInput {
    pub comparison_id: Option<String>,
    pub preview_id: Option<String>,
    pub preview_digest: Option<String>,
    pub expected_settings_version: Option<u64>,
    pub parent_run_ids: Vec<String>,
    pub proposed_weights: IndexMap<String, f64>,
    pub size_label: String,
    pub request_id: Option<String>,
    pub reporting_currency: Option<String>,
    pub lang: String,
}

/// Outcome of executing a candidate position size across all matched markets ($0 engine runs).
/// Keeps the original saved comparison intact and reports honest verification status, partial failures,
/// and predicted-vs-actual reconciliation.
#[derive(Debug, Clone, Serialize)]
pub struct MultiMarketSizeTestOutcome {
    pub original_comparison_id: Option<String>,
    pub preview_id: Option<String>,
    pub preview_digest: Option<String>,
    pub new_comparison: Option<Box<AnalysisComparisonResponse>>,
    pub created_runs: Vec<AnalysisRunRecord>,
    pub predicted_vs_actual: Vec<MultiMarketPredictedVsActualRow>,
    pub verification_status: String,
    pub verification_summary: String,
    pub idempotent_hits: usize,
    pub partial_failures: Vec<String>,
    pub summary_markdown: String,
    pub actual_cost_usd: f64,
}

/// Register an immutable server-resolved sizing preview in `AnalysisReviewCache`, bound to
/// `(owner_id, comparison_id, settings_version, client_tab_id, run_ids, input_pin_hashes)`.
pub(crate) fn register_sizing_preview_from_comparison(
    state: &AppState,
    owner_id: &str,
    cmp: &mut AnalysisComparisonResponse,
    cmp_runs: &[AnalysisRunRecord],
    sizing_req: &PositionSizingRequest,
    settings_version: u64,
    client_tab_id: Option<&str>,
) -> Option<SizingPreviewRecord> {
    let cid = cmp.comparison_id.clone()?;
    let ps = cmp.position_sizing.as_deref_mut()?;
    let active_pt = ps
        .selected_preview
        .as_ref()
        .or(ps.recommended_point.as_ref())?
        .clone();
    let preview_id = active_pt.preview_id.clone()?;
    let preview_digest = active_pt.preview_digest.clone()?;

    let run_map: IndexMap<&str, &AnalysisRunRecord> =
        cmp_runs.iter().map(|r| (r.run_id.as_str(), r)).collect();
    let parent_run_ids: Vec<String> = if let Some(ref offer) = ps.multi_market_test_offer {
        offer
            .child_market_plans
            .iter()
            .map(|p| p.parent_run_id.clone())
            .collect()
    } else if let Some(ref m) = cmp.matrix {
        m.cells
            .iter()
            .filter(|c| c.row_idx == 0 && c.status == "present")
            .filter_map(|c| c.run_id.clone())
            .collect()
    } else {
        Vec::new()
    };

    let mut input_pin_hashes = IndexMap::new();
    let mut locked_factors_by_parent = IndexMap::new();
    let mut effective_dates_by_parent = IndexMap::new();
    for pid in &parent_run_ids {
        if let Some(r) = run_map.get(pid.as_str()).copied() {
            input_pin_hashes.insert(pid.clone(), r.input_pin_hash.clone());
            locked_factors_by_parent.insert(pid.clone(), r.locked_factors.clone());
            effective_dates_by_parent.insert(
                pid.clone(),
                r.effective_pricing_date
                    .clone()
                    .or_else(|| r.requested_as_of_date.clone()),
            );
        }
    }

    let now = Utc::now();
    let expires_at = now + ChronoDuration::hours(2);
    if let Some(ref mut offer) = ps.multi_market_test_offer {
        offer.settings_version = Some(settings_version.max(1));
        offer.expires_at = Some(expires_at);
    }

    let proposed_weights = ps
        .multi_market_test_offer
        .as_ref()
        .map(|o| o.proposed_weights.clone())
        .unwrap_or_default();
    let predicted_effects_by_parent = ps
        .multi_market_test_offer
        .as_ref()
        .map(|o| o.predicted_effects_by_parent.clone())
        .unwrap_or_default();

    // The solver's echo has every amount in `ps.currency`, like the size stored below, and keeps an
    // increment only when the request had one.
    let mut stored_req = ps
        .active_request
        .as_deref()
        .cloned()
        .unwrap_or_else(|| sizing_req.clone());
    stored_req.preview_size = Some(active_pt.size_value);
    stored_req.size_unit = active_pt.size_unit.clone();
    stored_req.direction = Some(ps.direction.clone());
    stored_req.preview_id = Some(preview_id.clone());
    stored_req.client_tab_id = client_tab_id.map(str::to_string);
    if stored_req.size_unit == "cash" && stored_req.size_currency.is_none() {
        stored_req.size_currency = Some(ps.currency.clone());
    }

    let account_plan_digest = ps
        .multi_market_test_offer
        .as_ref()
        .and_then(|o| o.account_plan_digest.clone())
        .or_else(|| {
            Some(compute_account_plan_digest(
                &ps.ticker,
                &ps.proceeds_ticker,
                &ps.direction,
                active_pt.exact_holding_fraction,
                &ps.currency,
                &active_pt.account_legs,
                active_pt.fee_summary.as_ref(),
                !active_pt.account_legs.is_empty() && active_pt.confirmable,
            ))
        });
    let fx_rates_to_preview_ccy = parent_run_ids
        .first()
        .and_then(|pid| run_map.get(pid.as_str()).copied())
        .map(|r| r.fx_rates_to_reporting.clone())
        .unwrap_or_default();

    let rec = SizingPreviewRecord {
        preview_id,
        preview_digest,
        owner_id: owner_id.to_string(),
        analysis_id: cmp.analysis_id.clone(),
        comparison_id: cid,
        settings_version: settings_version.max(1),
        client_tab_id: client_tab_id.map(str::to_string),
        run_ids: cmp.ordered_run_ids.clone(),
        parent_run_ids,
        input_pin_hashes,
        locked_factors_by_parent,
        effective_dates_by_parent,
        ticker: ps.ticker.clone(),
        proceeds_ticker: ps.proceeds_ticker.clone(),
        direction: ps.direction.clone(),
        size_value: active_pt.size_value,
        size_unit: active_pt.size_unit.clone(),
        size_display: active_pt.size_display.clone(),
        exact_holding_fraction: active_pt.exact_holding_fraction,
        proposed_weights,
        account_legs: active_pt.account_legs.clone(),
        fee_summary: active_pt.fee_summary.clone(),
        predicted_effects_by_parent,
        confirmable: active_pt.confirmable && ps.multi_market_test_offer.is_some(),
        blocked_reason: active_pt.blocked_reason.clone(),
        sizing_request: stored_req,
        multi_market_offer: ps.multi_market_test_offer.clone(),
        created_at: now,
        expires_at,
        currency: Some(ps.currency.clone()),
        account_plan_digest,
        fx_rates_to_preview_ccy,
    };
    state.analysis_review_cache.put_sizing_preview(rec.clone());
    Some(rec)
}

/// Derive updated hypothetical `resolved_positions`, rebuilt `valuation_positions`, and
/// post-fee balance sheet for an immutable child run without mutating the parent snapshot.
pub(super) fn slug_account_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "acct".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn cash_pos_matches_account(
    pos: &PositionRecord,
    account_id: &str,
    account_label: &str,
) -> bool {
    if let Some(acct) = pos.account.as_deref() {
        return acct.eq_ignore_ascii_case(account_id) || acct.eq_ignore_ascii_case(account_label);
    }
    if let Some(brok) = pos.brokerage.as_deref() {
        return brok.eq_ignore_ascii_case(account_id) || brok.eq_ignore_ascii_case(account_label);
    }
    false
}

/// Reconcile a hypothetical child's positions, per-account cash settlement, `valuation_positions`,
/// and typed `SizingExecutionProvenance` from `parent` + `bound_preview`.
///
/// Fails closed (`422 Unprocessable Entity`) on any overdraft, missing cash row for an `add`
/// debit, ambiguous duplicate cash rows in the same account, missing pinned FX conversion,
/// unmatched/ambiguous equity leg, or valuation-delta reconciliation mismatch.
/// Explicitly strips/invalidates stale parent analytics so inherited parent risk/factor payloads
/// can never misdescribe the hypothetical child.
pub(super) fn build_hypothetical_child_positions_and_payload(
    parent: &AnalysisRunRecord,
    norm_weights: &IndexMap<String, f64>,
    bound_preview: Option<&SizingPreviewRecord>,
    pnl_val: Value,
    betas_val: Value,
) -> std::result::Result<(Vec<PositionRecord>, Value, SizingExecutionProvenance), ApiError> {
    let mut updated_positions = parent.resolved_positions.clone();
    let mut next_payload = parent.payload.clone();

    // Strip stale inherited analytics that described the PARENT holdings!
    if let Some(obj) = next_payload.as_object_mut() {
        for stale_key in [
            "risk_analytics",
            "factor_loadings",
            "monte_carlo",
            "decomposition",
            "historical_analogs",
            "narrative_decomposition",
            "optimization",
            "predictive_stress",
        ] {
            obj.remove(stale_key);
        }
        obj.insert("portfolio_pnl".to_string(), pnl_val);
        obj.insert("ticker_betas_rel".to_string(), betas_val);
        obj.insert("inherited_analytics_invalidated".to_string(), json!(true));
        obj.insert(
            "inherited_analytics_note".to_string(),
            json!("Inherited parent risk/factor analytics were cleared because hypothetical holdings changed; rerun analytics on this child if needed."),
        );
    }

    let provenance = if let Some(rec) = bound_preview {
        let preview_ccy = rec
            .currency
            .as_deref()
            .or_else(|| rec.fee_summary.as_ref().map(|f| f.currency.as_str()))
            .unwrap_or(parent.reporting_currency.as_str());

        let reconciliation_warnings: Vec<String> = Vec::new();
        let mut account_cash_ledger: Vec<SizingAccountCashLedgerRow> = Vec::new();
        let mut updated_cash_pos_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut synthesized_cash_rows: Vec<(String, String, String, f64, f64)> = Vec::new();
        let mut affected_equity_pos_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        // 1. Apply per-account equity leg deltas strictly by (position_id/account, instrument_id)
        //    and scale `manual_market_value` proportionally so marks never go stale.
        if !rec.account_legs.is_empty() {
            let pos_acct_matches_leg =
                |pos: &PositionRecord, leg: &nami_core::analysis::SizingAccountLeg| -> bool {
                    if pos.position_id.eq_ignore_ascii_case(&leg.account_id) {
                        return true;
                    }
                    cash_pos_matches_account(pos, &leg.account_id, &leg.account_label)
                };
            let pos_inst_compatible =
                |pos: &PositionRecord, leg: &nami_core::analysis::SizingAccountLeg| -> bool {
                    if !pos.ticker.eq_ignore_ascii_case(&rec.ticker) {
                        return false;
                    }
                    match (pos.instrument_id.as_deref(), leg.instrument_id.as_deref()) {
                        (Some(pi), Some(li)) => pi == li,
                        _ => true,
                    }
                };

            // Positions behind each leg: one, or several lots of one account.
            let mut lots_by_leg: Vec<Vec<usize>> = vec![Vec::new(); rec.account_legs.len()];
            for (pi, pos) in updated_positions.iter().enumerate() {
                if !pos.ticker.eq_ignore_ascii_case(&rec.ticker) {
                    continue;
                }
                let same_wrapper = |leg: &nami_core::analysis::SizingAccountLeg| {
                    pos.tax_wrapper.as_deref().map(str::to_ascii_lowercase)
                        == leg.tax_wrapper.as_deref().map(str::to_ascii_lowercase)
                };
                let candidates: Vec<(usize, &nami_core::analysis::SizingAccountLeg)> = rec
                    .account_legs
                    .iter()
                    .enumerate()
                    .filter(|(_, leg)| {
                        pos_inst_compatible(pos, leg) && pos_acct_matches_leg(pos, leg)
                    })
                    .collect();
                let only = |matches: &dyn Fn(&nami_core::analysis::SizingAccountLeg) -> bool| {
                    let mut hits = candidates.iter().filter(|(_, leg)| matches(leg));
                    hits.next().filter(|_| hits.next().is_none())
                };
                let chosen = only(&|_| true).or_else(|| only(&same_wrapper)).or_else(|| {
                    only(&|leg| {
                        (same_wrapper(leg)
                            || pos.tax_wrapper.is_none()
                            || leg.tax_wrapper.is_none())
                            && (pos.quantity - leg.starting_shares).abs() < 1e-6
                    })
                });
                match chosen {
                    Some((li, _)) => lots_by_leg[*li].push(pi),
                    None if candidates.is_empty() => {}
                    None => {
                        return Err(ApiError::unprocessable(format!(
                            "Ambiguous account leg match for position '{}' ({}) in account {:?}; refusing to guess (0 runs created).",
                            pos.position_id, pos.ticker, pos.account
                        )));
                    }
                }
            }

            for (leg, lots) in rec.account_legs.iter().zip(&lots_by_leg) {
                let mut to_trade = leg.ending_shares.max(0.0) - leg.starting_shares;
                if let [only_lot] = lots[..] {
                    to_trade = leg.ending_shares.max(0.0) - updated_positions[only_lot].quantity;
                } else if !lots.is_empty() {
                    let held: f64 = lots.iter().map(|&pi| updated_positions[pi].quantity).sum();
                    if (held - leg.starting_shares).abs() > 1e-6 {
                        return Err(ApiError::unprocessable(format!(
                            "Account '{}' holds {held} shares of '{}' in {} lots, not the {} in the preview (0 runs created).",
                            leg.account_label,
                            rec.ticker,
                            lots.len(),
                            leg.starting_shares
                        )));
                    }
                }
                for &pi in lots {
                    let pos = &mut updated_positions[pi];
                    let old_qty = pos.quantity;
                    let sellable = if lots.len() == 1 {
                        old_qty
                    } else {
                        let locked = parse_note_f64_service(&pos.notes, "locked_shares=");
                        old_qty - locked.unwrap_or(0.0).clamp(0.0, old_qty.max(0.0))
                    };
                    let traded = to_trade.max(-sellable);
                    to_trade -= traded;
                    let new_qty = old_qty + traded;
                    pos.quantity = new_qty;
                    if let Some(mmv) = pos.manual_market_value {
                        if old_qty > 1e-12 {
                            pos.manual_market_value = Some((mmv * (new_qty / old_qty)).max(0.0));
                        } else if let Some(mp) = pos.manual_price {
                            let mult =
                                if pos.unit_multiplier.is_finite() && pos.unit_multiplier > 0.0 {
                                    pos.unit_multiplier
                                } else {
                                    1.0
                                };
                            pos.manual_market_value = Some((new_qty * mult * mp).max(0.0));
                        }
                    }
                    pos.updated_at = Utc::now();
                    if leg.used && (lots.len() == 1 || traded.abs() > 1e-12) {
                        affected_equity_pos_ids.insert(pos.position_id.clone());
                    }
                }
                if !lots.is_empty() && to_trade.abs() > 1e-6 {
                    return Err(ApiError::unprocessable(format!(
                        "The unlocked lots of '{}' in account '{}' cannot supply the previewed trade (0 runs created).",
                        rec.ticker, leg.account_label
                    )));
                }
            }

            let any_tk_pos = updated_positions
                .iter()
                .any(|p| p.ticker.eq_ignore_ascii_case(&rec.ticker));
            let any_leg_matched = lots_by_leg.iter().any(|lots| !lots.is_empty());
            let explicit_override_accounts =
                !rec.sizing_request.account_constraints.is_empty() && !any_leg_matched;
            if any_tk_pos && !explicit_override_accounts {
                for (leg, lots) in rec.account_legs.iter().zip(&lots_by_leg) {
                    if lots.is_empty() {
                        return Err(ApiError::unprocessable(format!(
                            "Unmatched account leg '{}' ({}) could not be bound to a parent position by account+instrument identity (0 runs created).",
                            leg.account_label, rec.ticker
                        )));
                    }
                }
            } else {
                if explicit_override_accounts {
                    updated_positions.retain(|p| !p.ticker.eq_ignore_ascii_case(&rec.ticker));
                }
                for leg in &rec.account_legs {
                    let unit_px_preview = if leg.delta_shares.abs() > 1e-9 {
                        Some(leg.gross_value_reporting / leg.delta_shares.abs())
                    } else {
                        rec.fee_summary.as_ref().and_then(|fs| {
                            let tot_d: f64 =
                                rec.account_legs.iter().map(|l| l.delta_shares.abs()).sum();
                            (tot_d > 1e-9).then_some(fs.gross_transfer_reporting / tot_d)
                        })
                    };
                    let unit_px_parent = match unit_px_preview {
                        Some(px) => match convert_amount_via_run_fx(
                            parent,
                            px,
                            preview_ccy,
                            &parent.reporting_currency,
                        ) {
                            Some(v) => Some(v),
                            None => {
                                return Err(ApiError::unprocessable(format!(
                                    "Missing pinned FX rate to convert '{}' unit mark from {preview_ccy} to {} (0 runs created).",
                                    rec.ticker, parent.reporting_currency
                                )));
                            }
                        },
                        None => None,
                    };
                    let mut note_parts = vec![
                        format!("locked_shares={}", leg.locked_shares),
                        format!("step_shares={}", leg.step_shares),
                    ];
                    if let Some(ac) = rec
                        .sizing_request
                        .account_constraints
                        .iter()
                        .find(|c| c.account_id == leg.account_id)
                    {
                        if let Some(ff) = ac.fee_fixed_reporting {
                            note_parts.push(format!("fee_fixed={ff}"));
                        }
                        if let Some(fb) = ac.fee_bps {
                            note_parts.push(format!("fee_bps={fb}"));
                        }
                    }
                    updated_positions.push(PositionRecord {
                        position_id: format!(
                            "hyp_{}_{}",
                            rec.ticker,
                            slug_account_token(&leg.account_id)
                        ),
                        instrument_id: leg.instrument_id.clone(),
                        instrument_name: format!("{} ({})", rec.ticker, leg.account_label),
                        ticker: rec.ticker.clone(),
                        isin: None,
                        exchange: None,
                        asset_class: AssetClass::UsEquity,
                        input_mode: PositionInputMode::Shares,
                        quantity: leg.ending_shares.max(0.0),
                        unit_multiplier: 1.0,
                        quotation_convention: None,
                        currency: parent.reporting_currency.clone(),
                        avg_acquisition_price: None,
                        original_investment_amount: None,
                        acquisition_date: None,
                        manual_price: unit_px_parent,
                        manual_market_value: None,
                        manual_valuation_date: parent
                            .effective_pricing_date
                            .as_deref()
                            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()),
                        account: Some(leg.account_label.clone()),
                        brokerage: Some(leg.account_id.clone()),
                        owner_label: Some("Hypothetical".to_string()),
                        tax_wrapper: leg.tax_wrapper.clone(),
                        liquidity_tier: None,
                        tags: vec!["hypothetical".to_string()],
                        notes: note_parts.join(" "),
                        data_source: Some("hypothetical_sizing".to_string()),
                        valuation_method: ValuationMethod::default(),
                        risk_proxy: None,
                        tax_lots: Vec::new(),
                        is_liability: false,
                        source_portfolio_id: None,
                        source_portfolio_ids: Vec::new(),
                        source_position_ids: Vec::new(),
                        lineage_key: None,
                        updated_at: Utc::now(),
                    });
                }
            }
        }

        // 2. Reconcile net cash proceeds / debits after fees PER ACCOUNT (never dumping all legs
        //    into the first cash row, never clamping overdrafts to 0, never silently dropping FX).
        let (cash_delta_parent_ccy, explicit_fee_parent_ccy) = if let Some(ref fs) = rec.fee_summary
        {
            let net_conv = convert_amount_via_run_fx(
                parent,
                fs.net_cash_delta_reporting,
                &fs.currency,
                &parent.reporting_currency,
            )
            .ok_or_else(|| {
                ApiError::unprocessable(format!(
                    "Missing pinned FX rate to convert net cash proceeds from {} to {} (0 runs created).",
                    fs.currency, parent.reporting_currency
                ))
            })?;
            let fee_conv = convert_amount_via_run_fx(
                parent,
                fs.total_fee_reporting,
                &fs.currency,
                &parent.reporting_currency,
            )
            .ok_or_else(|| {
                ApiError::unprocessable(format!(
                    "Missing pinned FX rate to convert explicit fees from {} to {} (0 runs created).",
                    fs.currency, parent.reporting_currency
                ))
            })?;
            (net_conv, fee_conv)
        } else if let Some(nav_parent) = parent.nav_reporting {
            let old_cash_w = parent
                .holdings_weights
                .get(&rec.proceeds_ticker)
                .copied()
                .unwrap_or(0.0);
            let new_cash_w = norm_weights
                .get(&rec.proceeds_ticker)
                .copied()
                .unwrap_or(0.0);
            ((new_cash_w - old_cash_w) * nav_parent, 0.0)
        } else {
            (0.0, 0.0)
        };

        if !rec.account_legs.is_empty() {
            let mut leg_order: Vec<usize> = (0..rec.account_legs.len()).collect();
            leg_order.sort_by(|&a, &b| {
                let la = &rec.account_legs[a];
                let lb = &rec.account_legs[b];
                (
                    la.account_id.to_ascii_lowercase(),
                    la.instrument_id
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                    la.account_label.to_ascii_lowercase(),
                )
                    .cmp(&(
                        lb.account_id.to_ascii_lowercase(),
                        lb.instrument_id
                            .as_deref()
                            .unwrap_or("")
                            .to_ascii_lowercase(),
                        lb.account_label.to_ascii_lowercase(),
                    ))
            });

            let mut sum_leg_net_parent = 0.0_f64;
            for li in leg_order {
                let leg = &rec.account_legs[li];
                let leg_net_parent = convert_amount_via_run_fx(
                    parent,
                    leg.net_cash_delta_reporting,
                    preview_ccy,
                    &parent.reporting_currency,
                )
                .ok_or_else(|| {
                    ApiError::unprocessable(format!(
                        "Missing pinned FX rate to convert account '{}' net cash delta from {preview_ccy} to {} (0 runs created).",
                        leg.account_label, parent.reporting_currency
                    ))
                })?;
                let leg_gross_parent = convert_amount_via_run_fx(
                    parent,
                    leg.gross_value_reporting,
                    preview_ccy,
                    &parent.reporting_currency,
                )
                .ok_or_else(|| {
                    ApiError::unprocessable(format!(
                        "Missing pinned FX rate to convert account '{}' gross value from {preview_ccy} to {} (0 runs created).",
                        leg.account_label, parent.reporting_currency
                    ))
                })?;
                let leg_fee_parent = convert_amount_via_run_fx(
                    parent,
                    leg.explicit_fee_reporting,
                    preview_ccy,
                    &parent.reporting_currency,
                )
                .ok_or_else(|| {
                    ApiError::unprocessable(format!(
                        "Missing pinned FX rate to convert account '{}' explicit fee from {preview_ccy} to {} (0 runs created).",
                        leg.account_label, parent.reporting_currency
                    ))
                })?;
                sum_leg_net_parent += leg_net_parent;

                let matching_cash_indices: Vec<usize> = updated_positions
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| {
                        p.ticker.eq_ignore_ascii_case(&rec.proceeds_ticker)
                            && cash_pos_matches_account(p, &leg.account_id, &leg.account_label)
                    })
                    .map(|(idx, _)| idx)
                    .collect();

                if matching_cash_indices.len() > 1 {
                    return Err(ApiError::unprocessable(format!(
                        "Ambiguous duplicate '{}' cash rows ({} rows) in account '{}'; refusing to settle (0 runs created).",
                        rec.proceeds_ticker,
                        matching_cash_indices.len(),
                        leg.account_label
                    )));
                }

                if let Some(&cidx) = matching_cash_indices.first() {
                    let cpos = &mut updated_positions[cidx];
                    let delta_local = convert_amount_via_run_fx(
                        parent,
                        leg_net_parent,
                        &parent.reporting_currency,
                        &cpos.currency,
                    )
                    .ok_or_else(|| {
                        ApiError::unprocessable(format!(
                            "Missing pinned FX rate to convert {} cash delta into account '{}' currency '{}' (0 runs created).",
                            parent.reporting_currency, leg.account_label, cpos.currency
                        ))
                    })?;
                    let fx_pos_to_parent = convert_amount_via_run_fx(
                        parent,
                        1.0,
                        &cpos.currency,
                        &parent.reporting_currency,
                    )
                    .ok_or_else(|| {
                        ApiError::unprocessable(format!(
                            "Missing pinned FX rate from {} to {} for account '{}' cash row (0 runs created).",
                            cpos.currency, parent.reporting_currency, leg.account_label
                        ))
                    })?;
                    let mult = if cpos.unit_multiplier.is_finite() && cpos.unit_multiplier > 0.0 {
                        cpos.unit_multiplier
                    } else {
                        1.0
                    };
                    let opening_local = cpos.manual_market_value.unwrap_or(cpos.quantity * mult);
                    let ending_local = opening_local + delta_local;
                    if ending_local < -1e-6 {
                        return Err(ApiError::unprocessable(format!(
                            "Account '{}' cash balance '{}' would go negative ({ending_local:.2} {}); insufficient per-account funding (0 runs created).",
                            leg.account_label, cpos.ticker, cpos.currency
                        )));
                    }
                    let ending_local_clean = ending_local.max(0.0);
                    cpos.quantity = ending_local_clean / mult;
                    if cpos.manual_market_value.is_some() {
                        cpos.manual_market_value = Some(ending_local_clean);
                    }
                    cpos.updated_at = Utc::now();
                    updated_cash_pos_ids.insert(cpos.position_id.clone());
                    account_cash_ledger.push(SizingAccountCashLedgerRow {
                        account_id: leg.account_id.clone(),
                        account_label: leg.account_label.clone(),
                        cash_ticker: cpos.ticker.clone(),
                        position_id: cpos.position_id.clone(),
                        currency: cpos.currency.clone(),
                        opening_local,
                        delta_local,
                        ending_local: ending_local_clean,
                        opening_reporting: opening_local * fx_pos_to_parent,
                        delta_reporting: leg_net_parent,
                        ending_reporting: ending_local_clean * fx_pos_to_parent,
                        gross_delta_reporting: if leg_net_parent >= 0.0 {
                            leg_gross_parent
                        } else {
                            -leg_gross_parent
                        },
                        explicit_fee_reporting: leg_fee_parent,
                        synthesized: false,
                    });
                } else if leg_net_parent < -1e-6 {
                    return Err(ApiError::unprocessable(format!(
                        "Account '{}' has no '{}' cash row to fund debit of {} (cross-account funding is never assumed; 0 runs created).",
                        leg.account_label,
                        rec.proceeds_ticker,
                        format_money(-leg_net_parent, &parent.reporting_currency)
                    )));
                } else if leg_net_parent > 1e-6 {
                    let syn_id = format!(
                        "hyp_cash_{}_{}",
                        rec.proceeds_ticker,
                        slug_account_token(&leg.account_id)
                    );
                    updated_positions.push(PositionRecord {
                        position_id: syn_id.clone(),
                        instrument_id: Some(format!("cash_{}", rec.proceeds_ticker)),
                        instrument_name: format!(
                            "Hypothetical {} Proceeds ({}, net of fees)",
                            rec.proceeds_ticker, leg.account_label
                        ),
                        ticker: rec.proceeds_ticker.clone(),
                        isin: None,
                        exchange: None,
                        asset_class: AssetClass::Cash,
                        input_mode: PositionInputMode::MonetaryBalance,
                        quantity: leg_net_parent,
                        unit_multiplier: 1.0,
                        quotation_convention: None,
                        currency: parent.reporting_currency.clone(),
                        avg_acquisition_price: Some(1.0),
                        original_investment_amount: None,
                        acquisition_date: None,
                        manual_price: Some(1.0),
                        manual_market_value: Some(leg_net_parent),
                        manual_valuation_date: parent
                            .effective_pricing_date
                            .as_deref()
                            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()),
                        account: Some(leg.account_label.clone()),
                        brokerage: Some(leg.account_id.clone()),
                        owner_label: Some("Hypothetical".to_string()),
                        tax_wrapper: leg.tax_wrapper.clone(),
                        liquidity_tier: None,
                        tags: vec!["hypothetical".to_string(), "cash".to_string()],
                        notes: "net_of_explicit_fees".to_string(),
                        data_source: Some("hypothetical_sizing".to_string()),
                        valuation_method: ValuationMethod::default(),
                        risk_proxy: None,
                        tax_lots: Vec::new(),
                        is_liability: false,
                        source_portfolio_id: None,
                        source_portfolio_ids: Vec::new(),
                        source_position_ids: Vec::new(),
                        lineage_key: None,
                        updated_at: Utc::now(),
                    });
                    updated_cash_pos_ids.insert(syn_id.clone());
                    synthesized_cash_rows.push((
                        syn_id.clone(),
                        leg.account_label.clone(),
                        parent.reporting_currency.clone(),
                        leg_net_parent,
                        leg_net_parent,
                    ));
                    account_cash_ledger.push(SizingAccountCashLedgerRow {
                        account_id: leg.account_id.clone(),
                        account_label: leg.account_label.clone(),
                        cash_ticker: rec.proceeds_ticker.clone(),
                        position_id: syn_id,
                        currency: parent.reporting_currency.clone(),
                        opening_local: 0.0,
                        delta_local: leg_net_parent,
                        ending_local: leg_net_parent,
                        opening_reporting: 0.0,
                        delta_reporting: leg_net_parent,
                        ending_reporting: leg_net_parent,
                        gross_delta_reporting: leg_gross_parent,
                        explicit_fee_reporting: leg_fee_parent,
                        synthesized: true,
                    });
                }
            }

            // Include any untouched proceeds-ticker cash rows from other accounts in the ledger.
            for p in &updated_positions {
                if p.ticker.eq_ignore_ascii_case(&rec.proceeds_ticker)
                    && !updated_cash_pos_ids.contains(&p.position_id)
                {
                    let fx_pos_to_parent = convert_amount_via_run_fx(
                        parent,
                        1.0,
                        &p.currency,
                        &parent.reporting_currency,
                    )
                    .ok_or_else(|| {
                        ApiError::unprocessable(format!(
                            "Missing pinned FX rate from {} to {} for untouched cash position '{}' (0 runs created).",
                            p.currency, parent.reporting_currency, p.position_id
                        ))
                    })?;
                    let mult = if p.unit_multiplier.is_finite() && p.unit_multiplier > 0.0 {
                        p.unit_multiplier
                    } else {
                        1.0
                    };
                    let bal_local = p.manual_market_value.unwrap_or(p.quantity * mult);
                    let lbl = p
                        .account
                        .clone()
                        .or_else(|| p.brokerage.clone())
                        .unwrap_or_else(|| p.position_id.clone());
                    account_cash_ledger.push(SizingAccountCashLedgerRow {
                        account_id: lbl.clone(),
                        account_label: lbl,
                        cash_ticker: p.ticker.clone(),
                        position_id: p.position_id.clone(),
                        currency: p.currency.clone(),
                        opening_local: bal_local,
                        delta_local: 0.0,
                        ending_local: bal_local,
                        opening_reporting: bal_local * fx_pos_to_parent,
                        delta_reporting: 0.0,
                        ending_reporting: bal_local * fx_pos_to_parent,
                        gross_delta_reporting: 0.0,
                        explicit_fee_reporting: 0.0,
                        synthesized: false,
                    });
                }
            }

            if rec.fee_summary.is_some() {
                let tol = (cash_delta_parent_ccy.abs() * 1e-4).max(0.02);
                if (sum_leg_net_parent - cash_delta_parent_ccy).abs() > tol {
                    return Err(ApiError::unprocessable(format!(
                        "Per-account net cash leg sum ({:.2}) disagrees with fee summary net cash delta ({:.2}) (0 runs created).",
                        sum_leg_net_parent, cash_delta_parent_ccy
                    )));
                }
            }
        } else if cash_delta_parent_ccy.abs() > 1e-6 {
            // Weight-only / single-book preview without account legs: still enforce FX & non-negative cash.
            let matching_cash: Vec<usize> = updated_positions
                .iter()
                .enumerate()
                .filter(|(_, p)| p.ticker.eq_ignore_ascii_case(&rec.proceeds_ticker))
                .map(|(i, _)| i)
                .collect();
            if matching_cash.len() > 1 {
                return Err(ApiError::unprocessable(format!(
                    "Multiple '{}' cash rows exist without per-account legs to allocate settlement (0 runs created).",
                    rec.proceeds_ticker
                )));
            } else if let Some(&cidx) = matching_cash.first() {
                let cpos = &mut updated_positions[cidx];
                let delta_local = convert_amount_via_run_fx(
                    parent,
                    cash_delta_parent_ccy,
                    &parent.reporting_currency,
                    &cpos.currency,
                )
                .ok_or_else(|| {
                    ApiError::unprocessable(format!(
                        "Missing pinned FX rate to convert {} cash proceeds into '{}' (0 runs created).",
                        parent.reporting_currency, cpos.currency
                    ))
                })?;
                let mult = if cpos.unit_multiplier.is_finite() && cpos.unit_multiplier > 0.0 {
                    cpos.unit_multiplier
                } else {
                    1.0
                };
                let opening_local = cpos.manual_market_value.unwrap_or(cpos.quantity * mult);
                let ending_local = opening_local + delta_local;
                if ending_local < -1e-6 {
                    return Err(ApiError::unprocessable(format!(
                        "Cash balance '{}' would go negative ({ending_local:.2} {}); insufficient funding (0 runs created).",
                        cpos.ticker, cpos.currency
                    )));
                }
                let ending_local_clean = ending_local.max(0.0);
                cpos.quantity = ending_local_clean / mult;
                if cpos.manual_market_value.is_some() {
                    cpos.manual_market_value = Some(ending_local_clean);
                }
                cpos.updated_at = Utc::now();
                updated_cash_pos_ids.insert(cpos.position_id.clone());
            } else if cash_delta_parent_ccy < -1e-6 && !updated_positions.is_empty() {
                return Err(ApiError::unprocessable(format!(
                    "No '{}' cash row exists to fund debit of {} (0 runs created).",
                    rec.proceeds_ticker,
                    format_money(-cash_delta_parent_ccy, &parent.reporting_currency)
                )));
            } else if cash_delta_parent_ccy > 1e-6 {
                let syn_id = format!("hyp_cash_{}", rec.proceeds_ticker);
                updated_positions.push(PositionRecord {
                    position_id: syn_id.clone(),
                    instrument_id: Some(format!("cash_{}", rec.proceeds_ticker)),
                    instrument_name: format!(
                        "Hypothetical {} Proceeds (net of fees)",
                        rec.proceeds_ticker
                    ),
                    ticker: rec.proceeds_ticker.clone(),
                    isin: None,
                    exchange: None,
                    asset_class: AssetClass::Cash,
                    input_mode: PositionInputMode::MonetaryBalance,
                    quantity: cash_delta_parent_ccy,
                    unit_multiplier: 1.0,
                    quotation_convention: None,
                    currency: parent.reporting_currency.clone(),
                    avg_acquisition_price: Some(1.0),
                    original_investment_amount: None,
                    acquisition_date: None,
                    manual_price: Some(1.0),
                    manual_market_value: Some(cash_delta_parent_ccy),
                    manual_valuation_date: parent
                        .effective_pricing_date
                        .as_deref()
                        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()),
                    account: Some("Hypothetical Proceeds".to_string()),
                    brokerage: None,
                    owner_label: Some("Hypothetical".to_string()),
                    tax_wrapper: None,
                    liquidity_tier: None,
                    tags: vec!["hypothetical".to_string(), "cash".to_string()],
                    notes: "net_of_explicit_fees".to_string(),
                    data_source: Some("hypothetical_sizing".to_string()),
                    valuation_method: ValuationMethod::default(),
                    risk_proxy: None,
                    tax_lots: Vec::new(),
                    is_liability: false,
                    source_portfolio_id: None,
                    source_portfolio_ids: Vec::new(),
                    source_position_ids: Vec::new(),
                    lineage_key: None,
                    updated_at: Utc::now(),
                });
                updated_cash_pos_ids.insert(syn_id.clone());
                synthesized_cash_rows.push((
                    syn_id,
                    "Hypothetical Proceeds".to_string(),
                    parent.reporting_currency.clone(),
                    cash_delta_parent_ccy,
                    cash_delta_parent_ccy,
                ));
            }
        }

        // 3. Rebuild `payload["valuation_positions"]` cleanly preserving unit_multiplier and exact
        //    pinned FX (no `.unwrap_or(1.0)` fallbacks, no double-counted cash), and verify that
        //    the reconciled balance-sheet delta matches `-explicit_fee_parent_ccy`!
        if let Some(obj) = next_payload.as_object_mut() {
            if let Some(arr) = obj
                .get("valuation_positions")
                .and_then(|v| v.as_array())
                .cloned()
            {
                let opening_vp_total: f64 = arr
                    .iter()
                    .filter_map(|v| v.get("reporting_market_value").and_then(|x| x.as_f64()))
                    .sum();
                let mut rebuilt = Vec::new();
                let mut reconciled_vp_pos_ids: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                let mut matched_affected_equity_vp: std::collections::HashSet<String> =
                    std::collections::HashSet::new();

                for mut vp in arr {
                    let pid = vp.get("position_id").and_then(|v| v.as_str()).unwrap_or("");
                    let tk = vp.get("ticker").and_then(|v| v.as_str()).unwrap_or("");
                    let acct = vp.get("account").and_then(|v| v.as_str()).unwrap_or("");
                    let upos_opt = if !pid.is_empty() {
                        updated_positions.iter().find(|p| p.position_id == pid)
                    } else {
                        None
                    }
                    .or_else(|| {
                        updated_positions.iter().find(|p| {
                            p.ticker.eq_ignore_ascii_case(tk)
                                && p.account
                                    .as_deref()
                                    .is_some_and(|a| a.eq_ignore_ascii_case(acct))
                        })
                    });
                    if let Some(upos) = upos_opt {
                        reconciled_vp_pos_ids.insert(upos.position_id.clone());
                        if affected_equity_pos_ids.contains(&upos.position_id) {
                            matched_affected_equity_vp.insert(upos.position_id.clone());
                        }
                        let px_local = vp
                            .get("current_price_local")
                            .and_then(|v| v.as_f64())
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or(0.0);
                        let mult = vp
                            .get("unit_multiplier")
                            .and_then(|v| v.as_f64())
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or_else(|| {
                                if upos.unit_multiplier.is_finite() && upos.unit_multiplier > 0.0 {
                                    upos.unit_multiplier
                                } else {
                                    1.0
                                }
                            });
                        let fx = match vp
                            .get("fx_rate_to_reporting")
                            .and_then(|v| v.as_f64())
                            .filter(|v| v.is_finite() && *v > 0.0)
                        {
                            Some(r) => r,
                            None => convert_amount_via_run_fx(
                                parent,
                                1.0,
                                &upos.currency,
                                &parent.reporting_currency,
                            )
                            .ok_or_else(|| {
                                ApiError::unprocessable(format!(
                                    "Missing pinned FX rate from {} to {} for valuation position '{}' (0 runs created).",
                                    upos.currency, parent.reporting_currency, upos.position_id
                                ))
                            })?,
                        };
                        if let Some(vo) = vp.as_object_mut() {
                            vo.insert("quantity".to_string(), json!(upos.quantity));
                            vo.insert("unit_multiplier".to_string(), json!(mult));
                            vo.insert("fx_rate_to_reporting".to_string(), json!(fx));
                            if px_local > 0.0 {
                                vo.insert(
                                    "reporting_market_value".to_string(),
                                    json!(upos.quantity * mult * px_local * fx),
                                );
                            } else if let Some(mmv) = upos.manual_market_value {
                                vo.insert("reporting_market_value".to_string(), json!(mmv * fx));
                            }
                        }
                    }
                    rebuilt.push(vp);
                }

                // Append every synthesized account-scoped cash row that is not yet in `rebuilt`.
                for (syn_id, acct_lbl, ccy_local, qty_local, rep_mv) in &synthesized_cash_rows {
                    if !reconciled_vp_pos_ids.contains(syn_id) {
                        reconciled_vp_pos_ids.insert(syn_id.clone());
                        rebuilt.push(json!({
                            "position_id": syn_id,
                            "ticker": rec.proceeds_ticker,
                            "quantity": qty_local,
                            "unit_multiplier": 1.0,
                            "original_currency": ccy_local,
                            "current_price_local": 1.0,
                            "fx_rate_to_reporting": 1.0,
                            "reporting_market_value": rep_mv,
                            "account": acct_lbl,
                        }));
                    }
                }
                // Append any updated existing cash row that wasn't originally present in `valuation_positions`.
                for cid in &updated_cash_pos_ids {
                    if !reconciled_vp_pos_ids.contains(cid) {
                        if let Some(cpos) = updated_positions.iter().find(|p| p.position_id == *cid)
                        {
                            let fx = convert_amount_via_run_fx(
                                parent,
                                1.0,
                                &cpos.currency,
                                &parent.reporting_currency,
                            )
                            .ok_or_else(|| {
                                ApiError::unprocessable(format!(
                                    "Missing pinned FX rate from {} to {} for cash position '{}' (0 runs created).",
                                    cpos.currency, parent.reporting_currency, cpos.position_id
                                ))
                            })?;
                            let mult =
                                if cpos.unit_multiplier.is_finite() && cpos.unit_multiplier > 0.0 {
                                    cpos.unit_multiplier
                                } else {
                                    1.0
                                };
                            rebuilt.push(json!({
                                "position_id": cpos.position_id,
                                "ticker": cpos.ticker,
                                "quantity": cpos.quantity,
                                "unit_multiplier": mult,
                                "original_currency": cpos.currency,
                                "current_price_local": 1.0,
                                "fx_rate_to_reporting": fx,
                                "reporting_market_value": cpos.quantity * mult * fx,
                                "account": cpos.account.as_deref().unwrap_or("Hypothetical Proceeds"),
                            }));
                        }
                    }
                }

                // Balance-sheet reconciliation invariant: when all traded equity rows were tracked
                // in `valuation_positions`, the net change across `valuation_positions` MUST equal
                // `-explicit_fee_parent_ccy` (catching any double-counted cash, dropped debit, or
                // multiplier/FX drift before persisting!).
                if rec.fee_summary.is_some()
                    && !affected_equity_pos_ids.is_empty()
                    && affected_equity_pos_ids
                        .iter()
                        .all(|id| matched_affected_equity_vp.contains(id))
                {
                    let rebuilt_vp_total: f64 = rebuilt
                        .iter()
                        .filter_map(|v| v.get("reporting_market_value").and_then(|x| x.as_f64()))
                        .sum();
                    let actual_vp_delta = rebuilt_vp_total - opening_vp_total;
                    let expected_vp_delta = -explicit_fee_parent_ccy;
                    let tol = (explicit_fee_parent_ccy.abs() * 1e-3
                        + opening_vp_total.abs() * 1e-5)
                        .max(0.02);
                    if (actual_vp_delta - expected_vp_delta).abs() > tol {
                        return Err(ApiError::unprocessable(format!(
                            "Child valuation_positions balance-sheet delta ({actual_vp_delta:+.2}) disagrees with expected post-fee change ({expected_vp_delta:+.2} {}); refusing to persist unreconciled child (0 runs created).",
                            parent.reporting_currency
                        )));
                    }
                }

                obj.insert("valuation_positions".to_string(), Value::Array(rebuilt));
            }
            if !reconciliation_warnings.is_empty() {
                obj.insert(
                    "position_reconciliation_warnings".to_string(),
                    json!(reconciliation_warnings),
                );
            }
            if let Some(ref fs) = rec.fee_summary {
                obj.insert(
                    "balance_sheet_after".to_string(),
                    json!({
                        "currency": fs.currency,
                        "opening_nav_reporting": fs.opening_nav_reporting,
                        "explicit_fee_reporting": fs.total_fee_reporting,
                        "gross_transfer_reporting": fs.gross_transfer_reporting,
                        "net_cash_delta_reporting": fs.net_cash_delta_reporting,
                        "post_fee_nav_reporting": fs.post_fee_nav_reporting,
                        "scenario_exposure_basis": "common_initial_wealth",
                        "reconciliation_status": if reconciliation_warnings.is_empty() { "reconciled" } else { "warnings" },
                        "account_cash_ledger": account_cash_ledger,
                    }),
                );
            }
        }

        let verified_acct = !rec.account_legs.is_empty()
            && rec.confirmable
            && reconciliation_warnings.is_empty()
            && rec
                .fee_summary
                .as_ref()
                .is_some_and(|f| f.fee_schedule_complete && !f.gross_only_preview);
        let acct_plan_digest = rec.account_plan_digest.clone().unwrap_or_else(|| {
            compute_account_plan_digest(
                &rec.ticker,
                &rec.proceeds_ticker,
                &rec.direction,
                rec.exact_holding_fraction,
                preview_ccy,
                &rec.account_legs,
                rec.fee_summary.as_ref(),
                verified_acct,
            )
        });
        SizingExecutionProvenance {
            preview_id: Some(rec.preview_id.clone()),
            preview_digest: Some(rec.preview_digest.clone()),
            account_plan_digest: Some(acct_plan_digest),
            settings_version: rec.settings_version,
            size_unit: rec.size_unit.clone(),
            size_value: rec.size_value,
            direction: rec.direction.clone(),
            ticker: rec.ticker.clone(),
            proceeds_ticker: rec.proceeds_ticker.clone(),
            exact_holding_fraction: rec.exact_holding_fraction,
            account_legs: rec.account_legs.clone(),
            fee_summary: rec.fee_summary.clone(),
            currency: preview_ccy.to_string(),
            verified_account_level: verified_acct,
            inherited_analytics_invalidated: true,
            predicted_delta_reporting: rec.predicted_effects_by_parent.get(&parent.run_id).copied(),
            actual_gross_delta_reporting: None,
            actual_net_delta_reporting: None,
            account_cash_ledger,
            reconciliation_status: Some(if reconciliation_warnings.is_empty() {
                "reconciled".to_string()
            } else {
                "warnings".to_string()
            }),
            reconciliation_warnings,
        }
    } else {
        // Legacy weights-only execution: NEVER inherits verified account-level status!
        if let Some(obj) = next_payload.as_object_mut() {
            obj.remove("valuation_positions");
        }
        updated_positions.clear();
        SizingExecutionProvenance {
            preview_id: None,
            preview_digest: None,
            account_plan_digest: Some("legacy_weights_only".to_string()),
            settings_version: 0,
            size_unit: "weights".to_string(),
            size_value: 0.0,
            direction: "trim".to_string(),
            ticker: String::new(),
            proceeds_ticker: String::new(),
            exact_holding_fraction: None,
            account_legs: Vec::new(),
            fee_summary: None,
            currency: parent.reporting_currency.clone(),
            verified_account_level: false,
            inherited_analytics_invalidated: true,
            predicted_delta_reporting: None,
            actual_gross_delta_reporting: None,
            actual_net_delta_reporting: None,
            account_cash_ledger: Vec::new(),
            reconciliation_status: Some("legacy_weights_only".to_string()),
            reconciliation_warnings: Vec::new(),
        }
    };
    if let Ok(val) = serde_json::to_value(&provenance) {
        if let Some(obj) = next_payload.as_object_mut() {
            obj.insert("sizing_provenance".to_string(), val);
        }
    }
    Ok((updated_positions, next_payload, provenance))
}

pub async fn execute_multi_market_size_test(
    state: &AppState,
    owner_id: &str,
    input: MultiMarketSizeTestInput,
) -> std::result::Result<MultiMarketSizeTestOutcome, ApiError> {
    let lang = if input.lang.trim().is_empty() {
        "en"
    } else {
        input.lang.as_str()
    };

    // 1. Validate immutable server preview binding when `preview_id` is supplied (NEVER mutate on failure!)
    //    Recovers cleanly from durable persisted comparison views across process restarts while
    //    still enforcing owner, expiry, settings_version, preview_digest, account_plan_digest & parent IDs!
    let bound_preview: Option<SizingPreviewRecord> = if let Some(ref pid) = input.preview_id {
        let rec = lookup_sizing_preview_durable(
            state,
            owner_id,
            pid,
            input.comparison_id.as_deref(),
        )
        .await
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "Preview '{pid}' was not found for this owner or has been evicted. Request a fresh preview before confirming (0 runs created)."
            ))
        })?;
        if rec.expires_at <= Utc::now() {
            return Err(ApiError::conflict(format!(
                "Preview '{pid}' expired at {}. Re-preview before confirming (0 runs created).",
                rec.expires_at.to_rfc3339()
            )));
        }
        if !rec.confirmable {
            return Err(ApiError::unprocessable(format!(
                "Preview '{pid}' ({}) is not confirmable: {} (0 runs created).",
                rec.size_display,
                rec.blocked_reason
                    .as_deref()
                    .unwrap_or("violates financial, step-grid, or account constraints")
            )));
        }
        if let Some(ref exp_dig) = input.preview_digest {
            if exp_dig != &rec.preview_digest {
                return Err(ApiError::conflict(format!(
                    "Preview digest mismatch for '{pid}': confirmation payload does not match the server-validated preview (0 runs created)."
                )));
            }
        }
        if let Some(ref cid) = input.comparison_id {
            if cid != &rec.comparison_id {
                return Err(ApiError::conflict(format!(
                    "Preview '{pid}' belongs to comparison '{}', not '{cid}' (0 runs created).",
                    rec.comparison_id
                )));
            }
        }
        if !input.proposed_weights.is_empty()
            && !holdings_economically_equal(&input.proposed_weights, &rec.proposed_weights)
        {
            return Err(ApiError::conflict(format!(
                "Confirmation weights do not match immutable server preview '{pid}' ({}) — refusing to execute altered weights (0 runs created).",
                rec.size_display
            )));
        }
        if !input.parent_run_ids.is_empty() && input.parent_run_ids != rec.parent_run_ids {
            return Err(ApiError::conflict(format!(
                "Confirmation parent_run_ids do not match immutable server preview '{pid}' (0 runs created)."
            )));
        }
        Some(rec)
    } else {
        None
    };

    let effective_comparison_id = input
        .comparison_id
        .clone()
        .or_else(|| bound_preview.as_ref().map(|p| p.comparison_id.clone()));
    let effective_proposed_weights = if let Some(ref rec) = bound_preview {
        rec.proposed_weights.clone()
    } else {
        input.proposed_weights.clone()
    };
    let effective_parent_ids = if !input.parent_run_ids.is_empty() {
        input.parent_run_ids.clone()
    } else if let Some(ref rec) = bound_preview {
        rec.parent_run_ids.clone()
    } else {
        Vec::new()
    };
    let size_label = if !input.size_label.trim().is_empty() {
        input.size_label.clone()
    } else if let Some(ref rec) = bound_preview {
        format!(
            "{} {} {}",
            if rec.direction == "add" {
                "Add"
            } else {
                "Trim"
            },
            rec.ticker,
            rec.size_display
        )
    } else {
        "Candidate size".to_string()
    };

    if effective_proposed_weights.is_empty() {
        return Err(ApiError::bad_request(
            "test_size_across_markets requires a valid server preview_id or non-empty proposed_weights.",
        ));
    }

    let mut active_rules: Vec<ComparisonThresholdRule> = Vec::new();
    let mut ref_run_id_opt: Option<String> = None;
    let mut eff_ccy = input.reporting_currency.clone();
    let mut base_parents: Vec<AnalysisRunRecord> = Vec::new();

    // STRICT PARENT CHECK: NEVER silently skip an unresolved explicit parent_run_id or infer row 0!
    if !effective_parent_ids.is_empty() {
        for pid in &effective_parent_ids {
            let r = get_cached_analysis_run(state, owner_id, pid)
                .await?
                .ok_or_else(|| {
                    ApiError::not_found(format!(
                        "Explicit parent run '{pid}' was not found or is inaccessible; refusing to drop or substitute another market (0 runs created)."
                    ))
                })?;
            if let Some(ref rec) = bound_preview {
                if let Some(exp_hash) = rec.input_pin_hashes.get(pid) {
                    if &r.input_pin_hash != exp_hash {
                        return Err(ApiError::conflict(format!(
                            "Parent run '{pid}' input hash changed since preview '{}'; re-preview before confirming (0 runs created).",
                            rec.preview_id
                        )));
                    }
                }
            }
            if !base_parents.iter().any(|x| x.run_id == r.run_id) {
                base_parents.push(r);
            }
        }
    }

    if let Some(ref cid) = effective_comparison_id {
        let orig_cmp = Box::pin(resolve_comparison_view(
            state,
            owner_id,
            ResolveComparisonInput {
                comparison_id: Some(cid.clone()),
                reporting_currency: eff_ccy.clone(),
                language: Some(lang.to_string()),
                persist: false,
                ..Default::default()
            },
        ))
        .await?;
        if let Some(ref pv) = orig_cmp.persisted_view {
            let cur_ver = pv.settings_version.max(1);
            if let Some(exp) = input.expected_settings_version {
                if exp != cur_ver {
                    return Err(ApiError::conflict(format!(
                        "Stale comparison settings version: expected v{exp}, current saved settings are v{cur_ver}. Re-preview before confirming (0 runs created)."
                    )));
                }
            }
            if let Some(ref rec) = bound_preview {
                if rec.settings_version != cur_ver {
                    return Err(ApiError::conflict(format!(
                        "Preview '{}' was built on comparison settings v{}, but comparison '{cid}' is now at v{cur_ver}. Re-preview before confirming (0 runs created).",
                        rec.preview_id, rec.settings_version
                    )));
                }
                if !rec.run_ids.is_empty() && pv.run_ids != rec.run_ids {
                    return Err(ApiError::conflict(format!(
                        "Comparison '{cid}' membership changed since preview '{}'. Re-preview before confirming (0 runs created).",
                        rec.preview_id
                    )));
                }
            }
            active_rules = pv.threshold_rules.clone();
            ref_run_id_opt = pv.reference_run_id.clone();
            if eff_ccy.is_none() {
                eff_ccy = Some(pv.reporting_currency.clone());
            }
        }
        if base_parents.is_empty() {
            if let Some(ref m) = orig_cmp.matrix {
                for ci in 0..m.cols.len() {
                    let cell = m
                        .cells
                        .iter()
                        .find(|c| c.row_idx == 0 && c.col_idx == ci && c.status == "present");
                    let Some(rid) = cell.and_then(|c| c.run_id.as_deref()) else {
                        return Err(ApiError::conflict(format!(
                            "Market '{}' is missing a reference parent run; refusing to run an incomplete multi-market test (0 runs created).",
                            m.cols[ci].label
                        )));
                    };
                    let r = get_cached_analysis_run(state, owner_id, rid)
                        .await?
                        .ok_or_else(|| {
                            ApiError::not_found(format!(
                                "Reference parent run '{rid}' under '{}' could not be loaded (0 runs created).",
                                m.cols[ci].label
                            ))
                        })?;
                    if !base_parents.iter().any(|x| x.run_id == r.run_id) {
                        base_parents.push(r);
                    }
                }
            }
        }
    }
    if base_parents.is_empty() {
        return Err(ApiError::not_found(
            "No parent market runs found to test the proposed position size.",
        ));
    }

    let analysis_id = base_parents[0].analysis_id.clone();
    let existing_runs = state
        .store
        .list_analysis_runs(owner_id, Some(&analysis_id))
        .await
        .map_err(map_store_error)?;

    let mut created_runs: Vec<AnalysisRunRecord> = Vec::new();
    let mut predicted_vs_actual: Vec<MultiMarketPredictedVsActualRow> = Vec::new();
    let mut idempotent_hits = 0usize;
    let mut partial_failures: Vec<String> = Vec::new();

    let preview_ccy_ref = bound_preview
        .as_ref()
        .and_then(|p| {
            p.currency
                .as_deref()
                .or_else(|| p.fee_summary.as_ref().map(|f| f.currency.as_str()))
        })
        .unwrap_or(base_parents[0].reporting_currency.as_str());
    let total_fee_in_preview_ccy = bound_preview
        .as_ref()
        .and_then(|p| p.fee_summary.as_ref())
        .map(|f| f.total_fee_reporting)
        .unwrap_or(0.0);
    let fee_ccy_ref = bound_preview
        .as_ref()
        .and_then(|p| p.fee_summary.as_ref())
        .map(|f| f.currency.as_str())
        .unwrap_or(preview_ccy_ref);
    let effective_account_plan_digest = bound_preview
        .as_ref()
        .and_then(|p| p.account_plan_digest.clone())
        .unwrap_or_else(|| "legacy_weights_only".to_string());
    let effective_verified_account_level = bound_preview.as_ref().is_some_and(|p| {
        !p.account_legs.is_empty()
            && p.confirmable
            && p.fee_summary
                .as_ref()
                .is_some_and(|f| f.fee_schedule_complete && !f.gross_only_preview)
    });
    let plan_fp_tag = format!(
        "plan:{}|pv:{}|dig:{}|ver:{}",
        effective_account_plan_digest,
        bound_preview
            .as_ref()
            .map(|p| p.preview_id.as_str())
            .unwrap_or("legacy"),
        bound_preview
            .as_ref()
            .map(|p| p.preview_digest.as_str())
            .unwrap_or("legacy"),
        bound_preview
            .as_ref()
            .map(|p| p.settings_version)
            .unwrap_or(0)
    );

    // Atomic preflight: verify idempotency conflicts AND full per-account balance-sheet
    // reconciliation on EVERY parent BEFORE running the engine or persisting ANY child!
    let mut preflight_norm_weights = IndexMap::new();
    for (k, &v) in &effective_proposed_weights {
        if v.abs() > 1e-8 {
            preflight_norm_weights.insert(k.clone(), v);
        }
    }
    for parent in &base_parents {
        let sub_req_id = input
            .request_id
            .as_deref()
            .map(|r| format!("{r}:{}", parent.run_id));
        let mut fp_locks = parent.locked_factors.clone();
        fp_locks.push(plan_fp_tag.clone());
        let req_fp = compute_request_fingerprint(
            "test_size_across_markets",
            &parent.run_id,
            None,
            &parent.factor_shocks,
            &effective_proposed_weights,
            &fp_locks,
            parent.completion_enabled.unwrap_or(false),
            None,
            &[],
            parent.effective_pricing_date.as_deref(),
            parent.effective_factor_date.as_deref(),
        );
        let has_cached = if let Some(ref srid) = sub_req_id {
            if let Some(existing) = existing_runs
                .iter()
                .find(|r| r.request_id.as_deref() == Some(srid.as_str()))
            {
                if existing.request_fingerprint.as_deref() == Some(req_fp.as_str()) {
                    true
                } else {
                    return Err(ApiError::conflict(format!(
                        "Request ID '{srid}' was already used for a different plan (weights, fees, account split, or preview) on run '{}'; refusing to reuse or overwrite (0 runs created).",
                        existing.run_id
                    )));
                }
            } else {
                false
            }
        } else {
            false
        };
        if !has_cached {
            let _ = build_hypothetical_child_positions_and_payload(
                parent,
                &preflight_norm_weights,
                bound_preview.as_ref(),
                Value::Null,
                Value::Null,
            )?;
        }
    }

    for parent in &base_parents {
        let sub_req_id = input
            .request_id
            .as_deref()
            .map(|r| format!("{r}:{}", parent.run_id));
        let mut fp_locks = parent.locked_factors.clone();
        fp_locks.push(plan_fp_tag.clone());
        let req_fp = compute_request_fingerprint(
            "test_size_across_markets",
            &parent.run_id,
            None,
            &parent.factor_shocks,
            &effective_proposed_weights,
            &fp_locks,
            parent.completion_enabled.unwrap_or(false),
            None,
            &[],
            parent.effective_pricing_date.as_deref(),
            parent.effective_factor_date.as_deref(),
        );

        let child_opt: Option<AnalysisRunRecord> = if let Some(ref srid) = sub_req_id {
            if let Some(existing) = existing_runs
                .iter()
                .find(|r| r.request_id.as_deref() == Some(srid.as_str()))
            {
                // Strict fingerprint equality: a changed fee schedule, account split, preview_id,
                // or settings_version reusing the same request_id MUST return 409 Conflict!
                if existing.request_fingerprint.as_deref() == Some(req_fp.as_str()) {
                    idempotent_hits += 1;
                    Some(existing.clone())
                } else {
                    return Err(ApiError::conflict(format!(
                        "Request ID '{srid}' was already used for a different plan (weights, fees, account split, or preview) on run '{}'; refusing to reuse or overwrite (0 runs created).",
                        existing.run_id
                    )));
                }
            } else {
                None
            }
        } else {
            None
        };

        let child_opt = child_opt.or_else(|| {
            // Reuse existing child ONLY when parent, weights, shocks, pricing date, AND exact
            // `account_plan_digest` + `verified_account_level` match (so S$1+S$2 never reuses S$1+S$3,
            // distinct equal-fee splits never collide, and legacy weights-only never inherits account-verified status!).
            let found = existing_runs.iter().find(|r| {
                let prov_matches = match r.sizing_provenance() {
                    Some(prov) => {
                        prov.account_plan_digest.as_deref()
                            == Some(effective_account_plan_digest.as_str())
                            && prov.verified_account_level == effective_verified_account_level
                    }
                    None => bound_preview.is_none(),
                };
                prov_matches
                    && r.parent_run_id.as_deref() == Some(parent.run_id.as_str())
                    && holdings_economically_equal(&r.holdings_weights, &effective_proposed_weights)
                    && shocks_economically_equal(&r.factor_shocks, &parent.factor_shocks)
                    && r.effective_pricing_date == parent.effective_pricing_date
            });
            if found.is_some() {
                idempotent_hits += 1;
            }
            found.cloned()
        });

        let child = if let Some(existing) = child_opt {
            existing
        } else {
            let mut norm_weights = IndexMap::new();
            for (k, &v) in &effective_proposed_weights {
                if v.abs() > 1e-8 {
                    norm_weights.insert(k.clone(), v);
                }
            }
            let pf = match Portfolio::new(
                parent.scope_label.clone(),
                format!("Multi-market size test ({size_label})"),
                norm_weights.clone(),
                parent.benchmark_ticker.clone(),
            ) {
                Ok(p) => p,
                Err(e) => {
                    partial_failures
                        .push(format!("{}: invalid weights ({e})", parent.branch_label));
                    continue;
                }
            };
            let pinned_date = parent
                .effective_pricing_date
                .as_deref()
                .or(parent.requested_as_of_date.as_deref())
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
            let outcome = match Box::pin(evaluate_shocks_for_portfolio(
                &state.deps,
                &pf,
                &parent.factor_shocks,
                None,
                parent.completion_enabled.unwrap_or(false),
                4.0,
                pinned_date,
            ))
            .await
            {
                Ok(o) => o,
                Err(e) => {
                    partial_failures.push(format!("{}: engine error ({e:?})", parent.branch_label));
                    continue;
                }
            };

            let mut diff = Vec::new();
            let mut all_tks: Vec<String> = parent
                .holdings_weights
                .keys()
                .chain(norm_weights.keys())
                .cloned()
                .collect();
            all_tks.sort();
            all_tks.dedup();
            for tk in all_tks {
                let wb = parent.holdings_weights.get(&tk).copied().unwrap_or(0.0);
                let wa = norm_weights.get(&tk).copied().unwrap_or(0.0);
                if (wa - wb).abs() > 1e-6 {
                    diff.push(AssumptionDiffRow {
                        key: tk.clone(),
                        label: format!("{tk} weight (hypothetical {size_label})"),
                        unit: "weight".to_string(),
                        before: Some(wb),
                        after: Some(wa),
                        delta: Some(wa - wb),
                        before_display: format!("{:.3}%", wb * 100.0),
                        after_display: format!("{:.3}%", wa * 100.0),
                        locked: false,
                        source: "test_size_across_markets".to_string(),
                    });
                }
            }

            let run_id = make_opaque_id(
                "anrun",
                &format!(
                    "{}:size:{size_label}:{}",
                    parent.run_id,
                    &effective_account_plan_digest[..effective_account_plan_digest.len().min(18)]
                ),
            );
            let (child_positions, mut next_payload, mut prov) =
                build_hypothetical_child_positions_and_payload(
                    parent,
                    &norm_weights,
                    bound_preview.as_ref(),
                    json!(outcome.pnl),
                    json!(outcome.ticker_betas_rel),
                )?;
            // Populate actual gross & net deltas in preview currency on the persisted child's provenance.
            if let (Some(bp), Some(nav_pv)) = (
                run_total_pnl(parent),
                run_nav_in_ccy(parent, preview_ccy_ref),
            ) {
                let cp = outcome.pnl.total_pnl;
                let gross_pv = (cp - bp) * nav_pv;
                let fee_pv_opt = if total_fee_in_preview_ccy > 1e-12 {
                    convert_amount_via_run_fx(
                        parent,
                        total_fee_in_preview_ccy,
                        fee_ccy_ref,
                        preview_ccy_ref,
                    )
                } else {
                    Some(0.0)
                };
                prov.actual_gross_delta_reporting = Some(gross_pv);
                prov.actual_net_delta_reporting = fee_pv_opt.map(|fee_pv| gross_pv - fee_pv);
                if let Some(obj) = next_payload.as_object_mut() {
                    if let Ok(v) = serde_json::to_value(&prov) {
                        obj.insert("sizing_provenance".to_string(), v);
                    }
                }
            }
            let preview_note = bound_preview
                .as_ref()
                .map(|r| format!(" · preview `{}` ({})", r.preview_id, r.size_display))
                .unwrap_or_else(|| " · legacy weights-only (not account-verified)".to_string());
            let mut child = AnalysisRunRecord {
                run_id,
                analysis_id: parent.analysis_id.clone(),
                parent_run_id: Some(parent.run_id.clone()),
                owner_id: owner_id.to_string(),
                branch_label: format!("{size_label} · {}", parent.branch_label),
                operation_kind: AnalysisOperationKind::Branch,
                analysis_kind: AnalysisKind::WhatIf,
                scope_label: parent.scope_label.clone(),
                selector: parent.selector.clone(),
                resolved_positions: child_positions,
                holdings_weights: norm_weights.clone(),
                holdings_basis: if bound_preview.is_some()
                    && !bound_preview
                        .as_ref()
                        .unwrap()
                        .account_legs
                        .is_empty()
                {
                    "hypothetical_actual_quantities".to_string()
                } else {
                    parent.holdings_basis.clone()
                },
                nav_reporting: parent.nav_reporting,
                reporting_currency: parent.reporting_currency.clone(),
                fx_rates_to_reporting: parent.fx_rates_to_reporting.clone(),
                fx_snapshot: parent.fx_snapshot.clone(),
                request_id: sub_req_id,
                request_fingerprint: input.request_id.as_ref().map(|_| req_fp),
                data_complete: parent.data_complete,
                excluded_balance_count: parent.excluded_balance_count,
                requested_as_of_date: parent.requested_as_of_date.clone(),
                effective_pricing_date: parent.effective_pricing_date.clone(),
                effective_fx_date: parent.effective_fx_date.clone(),
                effective_factor_date: Some(outcome.factor_date.clone()),
                effective_factor_observation_end: Some(outcome.factor_date.clone()),
                completion_enabled: parent.completion_enabled,
                horizon_label: parent.horizon_label.clone(),
                benchmark_ticker: parent.benchmark_ticker.clone(),
                factor_shocks: parent.factor_shocks.clone(),
                factor_units: parent.factor_units.clone(),
                locked_factors: parent.locked_factors.clone(),
                assumptions_summary: vec![format!(
                    "Multi-market size test ({size_label}) from parent {} (locks preserved: [{}]){preview_note}",
                    parent.run_id,
                    parent.locked_factors.join(", ")
                )],
                assumption_diff: diff,
                model_version: NAMI_ENGINE_VERSION.to_string(),
                seed: None,
                sampler_version: None,
                seed_exact: true,
                cache_key: None,
                input_pin_hash: compute_input_pin_hash(
                    &norm_weights,
                    &parent.factor_shocks,
                    parent.effective_pricing_date.as_deref(),
                    Some(&outcome.factor_date),
                    &parent.reporting_currency,
                    AnalysisKind::WhatIf,
                ),
                run_manifest: manifest_on_factor_data(
                    parent.run_manifest.clone(),
                    outcome.snapshot_as_of,
                ),
                coverage: parent.coverage.clone(),
                warnings: parent.warnings.clone(),
                payload: next_payload,
                default_chart_id: None,
                charts: Vec::new(),
                reviews: Vec::new(),
                created_at: Utc::now(),
                expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
            };
            let wf = build_chart_spec_for_run(
                &child,
                AnalysisChartType::PnlWaterfall,
                Some(&child.reporting_currency),
                Some(8),
                Some("holding"),
                None,
                lang,
                &[],
            );
            child.default_chart_id = Some(wf.chart_id.clone());
            child.charts = vec![wf];
            save_and_cache_run(state, &child).await?;
            register_run_in_thread_atomic(state, owner_id, &child, false).await?;
            child
        };

        // Predicted vs actual comparison per market in `disp_ccy` (with pinned FX conversion so
        // SGD -> JPY confirmation reconciles accurately AND checks whether any limit flipped!)
        let disp_ccy = eff_ccy
            .as_deref()
            .unwrap_or(parent.reporting_currency.as_str());
        let fee_in_disp_opt = if total_fee_in_preview_ccy > 1e-12 {
            convert_amount_via_run_fx(parent, total_fee_in_preview_ccy, fee_ccy_ref, disp_ccy)
                .or_else(|| try_run_explicit_fee_in_ccy(&child, disp_ccy))
        } else {
            try_run_explicit_fee_in_ccy(&child, disp_ccy)
        };
        let predicted_delta = bound_preview
            .as_ref()
            .and_then(|p| p.predicted_effects_by_parent.get(&parent.run_id).copied())
            .and_then(|pred_raw| {
                convert_amount_via_run_fx(parent, pred_raw, preview_ccy_ref, disp_ccy)
            });
        let predicted_gross_delta = predicted_delta.zip(fee_in_disp_opt).map(|(pd, f)| pd + f);
        let actual_gross_delta = match (
            run_total_pnl(parent),
            run_total_pnl(&child),
            run_nav_in_ccy(parent, disp_ccy),
        ) {
            (Some(bp), Some(cp), Some(nav)) => Some((cp - bp) * nav),
            _ => None,
        };
        let actual_delta = actual_gross_delta.zip(fee_in_disp_opt).map(|(g, f)| g - f);
        let discrepancy = match (predicted_delta, actual_delta) {
            (Some(p), Some(a)) => Some(a - p),
            _ => None,
        };
        let tol_rep = actual_delta.map(|a| {
            let floor_t: f64 = if disp_ccy.eq_ignore_ascii_case("JPY") {
                2.0
            } else {
                0.10
            };
            floor_t.max(a.abs() * 2e-3)
        });

        // Check if even a small discrepancy flipped ANY active threshold rule on this market!
        let parent_pnl_pct = run_total_pnl(parent);
        let market_is_selloff = parent_pnl_pct.is_some_and(|p| p < -1e-9);
        let market_is_rebound = parent_pnl_pct.is_some_and(|p| p > 1e-9);
        let mut limit_flipped = false;
        let mut flipped_rule_note: Option<String> = None;
        if let (Some(pred_d), Some(act_d)) = (predicted_delta, actual_delta) {
            for rule in active_rules.iter().filter(|r| r.enabled) {
                let role_matches = match rule.market_role.as_deref().unwrap_or("all") {
                    "selloff" | "downturn" | "loss" => market_is_selloff,
                    "rebound" | "rally" | "upside" | "gain" => market_is_rebound,
                    _ => true,
                };
                if !role_matches || rule.unit != "reporting_money" {
                    continue;
                }
                let r_ccy = rule.currency.as_deref().unwrap_or(disp_ccy);
                let Some(thr_disp) =
                    convert_amount_via_run_fx(parent, rule.threshold_value, r_ccy, disp_ccy)
                else {
                    continue;
                };
                let (pred_pass, act_pass) = match rule.kind.as_str() {
                    "min_savings" | "min_delta_vs_baseline" => {
                        (pred_d + 1e-9 >= thr_disp, act_d + 1e-9 >= thr_disp)
                    }
                    "max_upside_cost" | "max_drag_vs_baseline" => (
                        (-pred_d).max(0.0) <= thr_disp + 1e-9,
                        (-act_d).max(0.0) <= thr_disp + 1e-9,
                    ),
                    _ => (true, true),
                };
                if pred_pass != act_pass {
                    limit_flipped = true;
                    flipped_rule_note = Some(format!(
                        "Limit '{}' flipped ({} predicted vs {} actual: predicted {} vs actual {}, limit {})",
                        rule.label,
                        if pred_pass { "PASS" } else { "FAIL" },
                        if act_pass { "PASS" } else { "FAIL" },
                        format_signed_money(pred_d, disp_ccy),
                        format_signed_money(act_d, disp_ccy),
                        format_money(thr_disp, disp_ccy)
                    ));
                    break;
                }
            }
        }

        let numeric_within_tol = match (discrepancy, tol_rep) {
            (Some(d), Some(tol)) => d.abs() <= tol,
            _ => false,
        };
        let (row_status, within_tolerance, cause, recovery_action, note) = if actual_delta.is_none()
        {
            (
                "failed".to_string(),
                false,
                Some("Engine did not return a modeled P&L for reconciliation.".to_string()),
                Some("Rerun this market after checking pinned market data.".to_string()),
                Some("Actual engine P&L unavailable for reconciliation.".to_string()),
            )
        } else if predicted_delta.is_none() {
            (
                "missing_prediction".to_string(),
                false,
                Some("No preview prediction was bound to this execution (e.g. legacy weights-only request).".to_string()),
                Some("Generate an account-aware sizing preview first so predicted and actual outcomes can be reconciled.".to_string()),
                Some("Missing preview prediction; cannot claim predicted-vs-actual verification.".to_string()),
            )
        } else if limit_flipped {
            let msg = flipped_rule_note.unwrap_or_else(|| {
                "A predicted-vs-actual difference flipped an active threshold limit.".to_string()
            });
            (
                "limit_flipped".to_string(),
                false,
                Some("Engine recomputation crossed an active threshold boundary relative to the linear preview.".to_string()),
                Some("Re-preview under the updated engine outputs or adjust size before acting.".to_string()),
                Some(msg),
            )
        } else if !numeric_within_tol {
            let p = predicted_delta.unwrap_or(0.0);
            let a = actual_delta.unwrap_or(0.0);
            let d = discrepancy.unwrap_or(0.0);
            let msg = format!(
                "Discrepancy detected: engine actual {} differs from preview {} by {} (tolerance {}).",
                format_signed_money(a, disp_ccy),
                format_signed_money(p, disp_ccy),
                format_signed_money(d, disp_ccy),
                format_money(tol_rep.unwrap_or(0.10), disp_ccy)
            );
            (
                "discrepancy".to_string(),
                false,
                Some("Factor bar refresh, rounding, or nonlinear repricing differed from the pinned additive preview.".to_string()),
                Some("Inspect the reloaded child comparison and re-preview if inputs changed.".to_string()),
                Some(msg),
            )
        } else {
            ("verified".to_string(), true, None, None, None)
        };

        predicted_vs_actual.push(MultiMarketPredictedVsActualRow {
            market_col_key: parent.run_id.clone(),
            market_label: parent.branch_label.clone(),
            parent_run_id: parent.run_id.clone(),
            child_run_id: child.run_id.clone(),
            predicted_delta_reporting: predicted_delta,
            actual_delta_reporting: actual_delta,
            discrepancy_reporting: discrepancy,
            within_tolerance,
            note,
            currency: Some(disp_ccy.to_string()),
            predicted_gross_delta_reporting: predicted_gross_delta,
            actual_gross_delta_reporting: actual_gross_delta,
            explicit_fee_reporting: fee_in_disp_opt,
            tolerance_reporting: tol_rep,
            status: row_status,
            limit_flipped,
            cause,
            recovery_action,
        });

        created_runs.push(child);
    }

    // Build a NEW comparison (never overwriting the original saved 6-case comparison!)
    let mut cmp_runs: Vec<AnalysisRunRecord> = Vec::new();
    for p in &base_parents {
        cmp_runs.push(p.clone());
    }
    for c in &created_runs {
        cmp_runs.push(c.clone());
    }
    let mut new_comparison = if cmp_runs.len() >= 2 {
        let cmp = compute_comparison_set(
            &cmp_runs,
            None,
            None,
            &CompareRequestOptions {
                display_currency: eff_ccy.clone(),
                comparison_mode: Some("matrix".to_string()),
                reference_run_id: ref_run_id_opt,
                threshold_rules: active_rules.clone(),
                lang: lang.to_string(),
                ..Default::default()
            },
        )?;
        Some(Box::new(cmp))
    } else {
        None
    };

    // Honest multi-state verification status: NEVER claim "Engine-verified" when any market failed,
    // any prediction was missing, any discrepancy exceeded tolerance, any limit flipped, or any active
    // threshold rule failed!
    let any_limit_flipped = predicted_vs_actual.iter().any(|r| r.limit_flipped);
    let any_discrepancy = predicted_vs_actual
        .iter()
        .any(|r| !r.within_tolerance || r.status != "verified");
    let rules_failed_in_actual = new_comparison
        .as_deref()
        .and_then(|c| c.threshold_evaluation.as_deref())
        .is_some_and(|te| {
            te.overall_status == "fail"
                || te.overall_status == "failed"
                || te.overall_status == "incomplete"
        });
    let verification_status = if !partial_failures.is_empty() && created_runs.is_empty() {
        "failed".to_string()
    } else if !partial_failures.is_empty() {
        "partial_failure".to_string()
    } else if any_limit_flipped {
        "limit_flipped".to_string()
    } else if bound_preview.is_none() {
        "unverified_legacy".to_string()
    } else if any_discrepancy {
        "verified_with_discrepancies".to_string()
    } else if rules_failed_in_actual {
        "verified_with_rule_failure".to_string()
    } else {
        "verified".to_string()
    };

    let verification_summary = match (verification_status.as_str(), lang == "ja") {
        ("verified", true) => format!(
            "{size_label} を全 {} 市場で検証し、予測と実測が許容誤差内で一致・全条件を満たしました（$0・元の比較 `{}` は維持）。",
            base_parents.len(),
            effective_comparison_id.as_deref().unwrap_or("—")
        ),
        ("verified", false) => format!(
            "Verified {size_label} across {} market(s): engine outcomes matched preview within tolerance and satisfied all active limits ($0; original comparison `{}` intact).",
            base_parents.len(),
            effective_comparison_id.as_deref().unwrap_or("—")
        ),
        ("limit_flipped", true) => format!(
            "{size_label} のエンジン再計算は完了しましたが、予測との差異により閾値判定が反転しました（検証通過ではありません）。"
        ),
        ("limit_flipped", false) => format!(
            "Engine run completed for {size_label}, but a predicted-vs-actual difference flipped an active threshold verdict (not a verified pass)."
        ),
        ("verified_with_rule_failure", true) => format!(
            "{size_label} のエンジン計算は完了しましたが、実測結果はいずれかのユーザー条件を満たしていません（計算完了と条件適合は分離しています）。"
        ),
        ("verified_with_rule_failure", false) => format!(
            "Engine run completed for {size_label}, but actual net outcomes did not satisfy all active limits (engine completion does not imply limit pass)."
        ),
        ("verified_with_discrepancies", true) => format!(
            "{size_label} のエンジン計算は完了しましたが、予測値との差異または予測欠落が検出されました（無条件の検証通過ではありません）。"
        ),
        ("verified_with_discrepancies", false) => format!(
            "Engine run completed for {size_label} with predicted-vs-actual discrepancies or missing predictions (not an unconditional verified pass)."
        ),
        ("partial_failure", true) => format!(
            "{size_label} は一部市場で失敗しました（成功 {} 件・失敗 {} 件）。欠落市場のみ再実行して回復できます。",
            created_runs.len(),
            partial_failures.len()
        ),
        ("partial_failure", false) => format!(
            "Partial execution for {size_label}: {} market(s) succeeded, {} failed. Retry the same request to resume only the missing market(s).",
            created_runs.len(),
            partial_failures.len()
        ),
        ("unverified_legacy", true) => format!(
            "{size_label} をレガシー・ウェイト指定で実行しました（口座別の検証済みプレビューとは紐づいていません）。"
        ),
        ("unverified_legacy", false) => format!(
            "Executed {size_label} via legacy weights-only path (no bound preview or account-level verification)."
        ),
        (_, true) => format!("{size_label} の全市場テストは失敗しました（作成件数 0）。"),
        (_, false) => format!("Multi-market test failed for {size_label} (0 child runs created)."),
    };

    let discrepancy_lines: Vec<String> = predicted_vs_actual
        .iter()
        .filter_map(|row| {
            row.note.as_ref().map(|n| {
                let rec_s = row
                    .recovery_action
                    .as_deref()
                    .map(|r| format!(" Recovery: {r}"))
                    .unwrap_or_default();
                format!("- **{} [{}]:** {n}{rec_s}", row.market_label, row.status)
            })
        })
        .collect();
    let failure_lines: Vec<String> = partial_failures
        .iter()
        .map(|f| format!("- **Failed:** {f}"))
        .collect();
    let mut issue_block = String::new();
    if !failure_lines.is_empty() {
        issue_block.push_str(if lang == "ja" {
            "\n**失敗した市場:**\n"
        } else {
            "\n**Failed Markets:**\n"
        });
        issue_block.push_str(&failure_lines.join("\n"));
        issue_block.push('\n');
    }
    if !discrepancy_lines.is_empty() {
        issue_block.push_str(if lang == "ja" {
            "\n**予測値と実測値の照合注意:**\n"
        } else {
            "\n**Predicted vs. Actual Reconciliation Issues:**\n"
        });
        issue_block.push_str(&discrepancy_lines.join("\n"));
        issue_block.push('\n');
    }

    let verification_report = SizingVerificationReport {
        verification_status: verification_status.clone(),
        verification_summary: Some(verification_summary.clone()),
        predicted_vs_actual: predicted_vs_actual.clone(),
        partial_failures: partial_failures.clone(),
        original_comparison_id: effective_comparison_id.clone(),
        currency: new_comparison
            .as_ref()
            .map(|c| c.reporting_currency.clone())
            .or_else(|| eff_ccy.clone()),
    };
    if let Some(ref mut cmp) = new_comparison {
        cmp.verification_report = Some(verification_report.clone());
        if let Some(ref mut pv) = cmp.persisted_view {
            pv.verification_report = Some(verification_report.clone());
            if let Some(ref bp) = bound_preview {
                pv.active_preview_id = Some(bp.preview_id.clone());
                pv.active_preview_digest = Some(bp.preview_digest.clone());
                pv.active_sizing_request = Some(bp.sizing_request.clone());
            }
            let pv_clone = pv.clone();
            let _ = mutate_thread_atomic(state, owner_id, &cmp.analysis_id, |th| {
                upsert_thread_comparison(th, pv_clone.clone());
                th.active_comparison_id = Some(pv_clone.comparison_id.clone());
            })
            .await?;
        }
    }

    let summary_markdown = format!(
        "**{verification_summary}** Completed: {} ({} idempotent reuse), partial failures: {}.{issue_block}\n{}",
        created_runs.len(),
        idempotent_hits,
        partial_failures.len(),
        new_comparison
            .as_ref()
            .map(|c| c.summary_markdown.as_str())
            .unwrap_or("")
    );

    Ok(MultiMarketSizeTestOutcome {
        original_comparison_id: effective_comparison_id,
        preview_id: bound_preview.as_ref().map(|p| p.preview_id.clone()),
        preview_digest: bound_preview.as_ref().map(|p| p.preview_digest.clone()),
        new_comparison,
        created_runs,
        predicted_vs_actual,
        verification_status,
        verification_summary,
        idempotent_hits,
        partial_failures,
        summary_markdown,
        actual_cost_usd: 0.0,
    })
}
