use super::*;

// ============================================================================
// 2. Net-Worth History & Non-Overlapping Change Waterfall
// ============================================================================

/// Compute net-worth history across snapshot dates and a non-overlapping change waterfall
/// between the opening and closing snapshots.
#[allow(clippy::too_many_arguments)]
pub fn compute_wealth_history_and_waterfall(
    household: &HouseholdConfigRecord,
    accounts: &[WealthAccountRecord],
    snapshots: &[WealthSnapshotRecord],
    linked_positions: &[LinkedPortfolioItem],
    reserves: &[ReservePolicyRecord],
    goals: &[FinancialGoalRecord],
    cashflows: &[CashflowEntryRecord],
    fx_per_usd: &IndexMap<String, f64>,
    as_of_date: NaiveDate,
    reporting_currency: &str,
    entity_view: EntityViewMode,
) -> WealthHistoryResponse {
    let rep_ccy = reporting_currency.trim().to_ascii_uppercase();
    let mut dates: Vec<NaiveDate> = snapshots
        .iter()
        .filter(|s| {
            !s.archived
                && s.as_of_date <= as_of_date
                && !matches!(
                    s.snapshot_scope,
                    SnapshotScope::ConsolidatedAggregate | SnapshotScope::CategoryControlTotal
                )
        })
        .map(|s| s.as_of_date)
        .collect();
    dates.push(as_of_date);
    dates.sort();
    dates.dedup();

    let mut sheets: Vec<(NaiveDate, HouseholdBalanceSheet)> = Vec::with_capacity(dates.len());
    let mut points: Vec<NetWorthHistoryPoint> = Vec::with_capacity(dates.len());

    for d in dates {
        // Use snapshot's own FX table when present for that date, falling back to current FX.
        let date_fx = snapshots
            .iter()
            .rev()
            .find(|s| !s.archived && s.as_of_date == d && !s.fx_rates_per_usd.is_empty())
            .map(|s| &s.fx_rates_per_usd)
            .unwrap_or(fx_per_usd);
        let sheet = compute_household_balance_sheet(&BalanceSheetInput {
            household,
            accounts,
            snapshots,
            linked_positions,
            reserves,
            goals,
            fx_per_usd: date_fx,
            as_of_date: d,
            reporting_currency: &rep_ccy,
            entity_view,
            stale_days_threshold: 30,
        });
        let snap_id = snapshots
            .iter()
            .rev()
            .find(|s| !s.archived && s.as_of_date == d)
            .map(|s| s.snapshot_id.clone());
        points.push(NetWorthHistoryPoint {
            as_of_date: d,
            gross_assets: sheet.gross_assets,
            liabilities: sheet.liabilities,
            net_worth: sheet.net_worth,
            liquid_assets: sheet.liquid_assets,
            unknown_value_count: sheet.unknown_value_count,
            snapshot_id: snap_id,
        });
        sheets.push((d, sheet));
    }

    let latest_sheet = sheets.last().map(|(_, s)| s.clone());
    let latest_waterfall = if sheets.len() >= 2 {
        let (d0, ref open) = sheets[sheets.len() - 2];
        let (d1, ref close) = sheets[sheets.len() - 1];
        Some(reconcile_net_worth_waterfall(
            d0,
            open,
            d1,
            close,
            cashflows,
            fx_per_usd,
            &rep_ccy,
            entity_view,
        ))
    } else {
        None
    };

    let manifest = latest_sheet
        .map(|s| s.manifest)
        .unwrap_or_else(|| WealthRunManifest {
            run_ref: format!("hist_{}", as_of_date.format("%Y%m%d")),
            household_id: household.household_id.clone(),
            as_of_date: as_of_date.format("%Y-%m-%d").to_string(),
            reporting_currency: rep_ccy.clone(),
            entity_view,
            engine_version: nami_core::NAMI_ENGINE_VERSION.to_string(),
            schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
            generated_at: Utc::now(),
            ..Default::default()
        });

    WealthHistoryResponse {
        manifest,
        points,
        latest_waterfall,
        warnings: vec![],
        disclaimer: PERSONAL_WEALTH_DISCLAIMER.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_net_worth_waterfall(
    start_date: NaiveDate,
    open: &HouseholdBalanceSheet,
    end_date: NaiveDate,
    close: &HouseholdBalanceSheet,
    cashflows: &[CashflowEntryRecord],
    fallback_fx: &IndexMap<String, f64>,
    rep_ccy: &str,
    entity_view: EntityViewMode,
) -> NetWorthChangeWaterfall {
    let mut reasons = Vec::new();
    let total_change = round_currency(close.net_worth - open.net_worth, rep_ccy);

    // 1. External economic flows in (start_date, end_date]
    let period_flows: Vec<CashflowEntryRecord> = cashflows
        .iter()
        .filter(|c| !c.archived && c.date > start_date && c.date <= end_date)
        .cloned()
        .collect();
    let external_flows = if period_flows.is_empty() {
        reasons.push(format!(
            "No classified cashflow records found in ({start_date}, {end_date}]; external flows default to 0 and flow-driven change appears in residual."
        ));
        0.0
    } else {
        let cf_analysis = analyze_cashflows(
            &open.manifest.household_id,
            &period_flows,
            fallback_fx,
            end_date,
            rep_ccy,
            entity_view,
        );
        cf_analysis.months.iter().map(|m| m.economic_saving).sum()
    };

    // 2. Match items by item_id to separate coverage change, market price moves, FX, and debt change
    let open_map: HashMap<&str, &BalanceSheetInclusion> = open
        .inclusions
        .iter()
        .map(|i| (i.item_id.as_str(), i))
        .collect();
    let close_map: HashMap<&str, &BalanceSheetInclusion> = close
        .inclusions
        .iter()
        .map(|i| (i.item_id.as_str(), i))
        .collect();

    let mut market_moves = 0.0_f64;
    let mut fx_effect = 0.0_f64;
    let mut debt_change = 0.0_f64;
    let mut coverage_change = 0.0_f64;

    for (id, c_item) in &close_map {
        let sign = if c_item.is_liability { -1.0 } else { 1.0 };
        let Some(c_rep) = c_item.reporting_value else {
            reasons.push(format!(
                "Closing item '{}' missing valuation; cannot fully attribute.",
                c_item.name
            ));
            continue;
        };
        if let Some(o_item) = open_map.get(id) {
            let Some(o_rep) = o_item.reporting_value else {
                reasons.push(format!(
                    "Opening item '{}' missing valuation; cannot fully attribute.",
                    o_item.name
                ));
                continue;
            };
            let o_fx = fx_rate_between(&o_item.currency, rep_ccy, &open.manifest.fx_rates_per_usd)
                .or_else(|| fx_rate_between(&o_item.currency, rep_ccy, fallback_fx));
            let c_fx = fx_rate_between(&c_item.currency, rep_ccy, &close.manifest.fx_rates_per_usd)
                .or_else(|| fx_rate_between(&c_item.currency, rep_ccy, fallback_fx));

            if let (Some(o_nat), Some(c_nat), Some(f0), Some(f1)) =
                (o_item.native_value, c_item.native_value, o_fx, c_fx)
            {
                let item_fx = sign * c_nat * (f1 - f0);
                fx_effect += item_fx;

                if c_item.is_liability {
                    // Net worth impact of debt change at opening FX (excluding pure cash settlement already in flows)
                    debt_change += sign * (c_nat - o_nat) * f0;
                } else if matches!(
                    c_item.account_kind,
                    WealthAccountKind::Equity
                        | WealthAccountKind::BrokerageInvestment
                        | WealthAccountKind::MutualFundPer10k
                        | WealthAccountKind::DigitalAsset
                        | WealthAccountKind::Property
                ) {
                    market_moves += (c_nat - o_nat) * f0;
                }
            } else {
                let _ = (c_rep, o_rep);
            }
        } else {
            // Item present only at closing -> source coverage addition
            coverage_change += sign * c_rep;
        }
    }

    for (id, o_item) in &open_map {
        if !close_map.contains_key(id) {
            if let Some(o_rep) = o_item.reporting_value {
                let sign = if o_item.is_liability { -1.0 } else { 1.0 };
                coverage_change -= sign * o_rep;
            }
        }
    }

    let external_flows = round_currency(external_flows, rep_ccy);
    let market_moves = round_currency(market_moves, rep_ccy);
    let fx_effect = round_currency(fx_effect, rep_ccy);
    let debt_principal_change = round_currency(debt_change, rep_ccy);
    let coverage_change = round_currency(coverage_change, rep_ccy);
    let unexplained_residual = round_currency(
        total_change
            - (external_flows + market_moves + fx_effect + debt_principal_change + coverage_change),
        rep_ccy,
    );
    if unexplained_residual.abs() > 1.0 && reasons.is_empty() {
        reasons.push(
            "Residual reflects timing differences between cashflows, intra-period trades, or valuation basis changes.".into(),
        );
    }

    NetWorthChangeWaterfall {
        start_date,
        end_date,
        reporting_currency: rep_ccy.to_string(),
        opening_net_worth: open.net_worth,
        closing_net_worth: close.net_worth,
        total_change,
        external_flows,
        market_moves,
        fx_effect,
        debt_principal_change,
        coverage_change,
        unexplained_residual,
        attribution_complete: reasons.is_empty() && unexplained_residual.abs() <= 1.0,
        insufficient_attribution_reasons: reasons,
    }
}
