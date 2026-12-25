use super::*;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateAnalysisRunInput {
    #[serde(default)]
    pub analysis_id: Option<String>,
    #[serde(default)]
    pub selector: Option<UnifiedPortfolioSelector>,
    #[serde(default)]
    pub portfolio_holdings: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub portfolio_name: Option<String>,
    #[serde(default)]
    pub portfolio_nav: Option<f64>,
    #[serde(default)]
    pub reporting_currency: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub scenario_key: Option<String>,
    #[serde(default)]
    pub scenario_text: Option<String>,
    #[serde(default)]
    pub factor_shocks: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub locked_factors: Vec<String>,
    #[serde(default)]
    pub analysis_kind: Option<AnalysisKind>,
    #[serde(default)]
    pub branch_label: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub benchmark: Option<String>,
}

/// Server-side lineage of a run created from an existing one. Kept out of
/// `CreateAnalysisRunInput` because clients deserialize that type and must not claim a parent.
#[derive(Debug, Clone)]
pub(super) struct RunLineage {
    pub parent_run_id: String,
    pub operation_kind: AnalysisOperationKind,
    pub complete_unspecified: bool,
    /// Set when the holdings are the parent's own weights rather than a re-resolved book.
    pub carried_holdings_basis: Option<String>,
    pub warnings: Vec<String>,
}

/// Create and persist a new immutable, user-scoped `AnalysisRunRecord` + thread anchor.
pub async fn create_analysis_run(
    state: &AppState,
    owner_id: &str,
    input: CreateAnalysisRunInput,
) -> std::result::Result<AnalysisRunRecord, ApiError> {
    create_analysis_run_with_lineage(state, owner_id, input, None).await
}

pub(super) async fn create_analysis_run_with_lineage(
    state: &AppState,
    owner_id: &str,
    input: CreateAnalysisRunInput,
    lineage: Option<RunLineage>,
) -> std::result::Result<AnalysisRunRecord, ApiError> {
    let complete_unspecified = lineage.as_ref().is_some_and(|l| l.complete_unspecified);
    let lang = input.language.as_deref().unwrap_or("en");
    let kind = input.analysis_kind.unwrap_or(AnalysisKind::Stress);

    let (
        scope_label,
        selector_used,
        resolved_positions,
        risk_portfolio,
        nav_reporting,
        reporting_currency,
        fx_rates_to_reporting,
        fx_snapshot,
        effective_pricing_date,
        effective_fx_date,
        run_manifest,
        coverage,
        mut warnings,
        valuation_opt,
        data_complete,
        excluded_balance_count,
    ) = if let Some(ref sel) = input.selector {
        let mut eff_sel = sel.clone();
        if let Some(ref ccy) = input.reporting_currency {
            eff_sel.reporting_currency = Some(ccy.to_ascii_uppercase());
        }
        if eff_sel.as_of_date.is_none() {
            eff_sel.as_of_date = input.as_of_date;
        }
        let (resolved, val) =
            Box::pin(evaluate_selector_mtm(state, &eff_sel, HashMap::new())).await?;
        let risk_pf = risk_portfolio_from_valuation(&val, input.benchmark.clone())?;
        let fx_target_date = eff_sel.as_of_date.or_else(|| {
            val.run_manifest
                .as_ref()
                .and_then(|m| m.effective_fx_date.as_deref())
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        });
        let (fx_tbl, fx_snap, resolved_fx_date) = Box::pin(resolve_dated_fx_snapshot(
            state,
            &val.reporting_currency,
            fx_target_date,
            Some(&val.fx_rates_to_reporting),
            Some(&val.fx_dates_by_currency),
        ))
        .await;
        let px_date = val
            .run_manifest
            .as_ref()
            .and_then(|m| m.effective_pricing_date.clone())
            .or_else(|| Some(val.as_of_date.clone()));
        let fx_date = resolved_fx_date
            .or_else(|| {
                val.run_manifest
                    .as_ref()
                    .and_then(|m| m.effective_fx_date.clone())
            })
            .or_else(|| Some(val.as_of_date.clone()));
        let pos_vec = resolved.items.iter().map(|i| i.position.clone()).collect();
        let complete = val.data_complete && !val.valuation_unresolved;
        let excl_cnt = val.excluded_snapshot_balance_count;
        let mut valuation_warnings = val.warnings.clone();
        if (val.modeled_capital() - val.nav).abs() > 1.0 {
            valuation_warnings.push(format!(
                "Amounts cover the modeled holdings ({:.0} {ccy}); total NAV is {:.0} {ccy} including unmodeled assets and liabilities.",
                val.modeled_capital(),
                val.nav,
                ccy = val.reporting_currency
            ));
        }
        (
            resolved.scope_label,
            resolved.selector,
            pos_vec,
            risk_pf,
            Some(val.modeled_capital()),
            val.reporting_currency.clone(),
            fx_tbl,
            Some(fx_snap),
            px_date,
            fx_date,
            val.run_manifest.clone(),
            Some(val.coverage.clone()),
            valuation_warnings,
            Some(val),
            Some(complete),
            excl_cnt,
        )
    } else if let Some(ref h) = input.portfolio_holdings {
        let name = input
            .portfolio_name
            .clone()
            .unwrap_or_else(|| "Custom Portfolio".to_string());
        let pf = Portfolio::new("custom", &name, h.clone(), input.benchmark.clone())
            .map_err(map_free_engine_error)?;
        let ccy = input
            .reporting_currency
            .clone()
            .unwrap_or_else(|| "USD".to_string())
            .to_ascii_uppercase();
        let (fx_tbl, fx_snap, resolved_fx_date) = Box::pin(resolve_dated_fx_snapshot(
            state,
            &ccy,
            input.as_of_date,
            None,
            None,
        ))
        .await;
        let d_str = input
            .as_of_date
            .unwrap_or_else(latest_market_date)
            .format("%Y-%m-%d")
            .to_string();
        let fx_date = resolved_fx_date.or_else(|| Some(d_str.clone()));
        let mut init_warnings = Vec::new();
        if fx_snap.has_mismatched_closes {
            init_warnings.push(
                "FX snapshot contains mismatched leg observation dates; inspect FX provenance before cross-currency comparison."
                    .to_string(),
            );
        }
        if fx_snap.has_stale_or_missing_legs {
            init_warnings.push(
                "One or more FX legs were stale or unavailable; missing legs fail closed rather than substituting sample rates."
                    .to_string(),
            );
        }
        (
            name,
            UnifiedPortfolioSelector {
                reporting_currency: Some(ccy.clone()),
                as_of_date: input.as_of_date,
                ..Default::default()
            },
            Vec::new(),
            pf,
            input.portfolio_nav,
            ccy,
            fx_tbl,
            Some(fx_snap),
            Some(d_str),
            fx_date,
            None,
            None,
            init_warnings,
            None,
            Some(true),
            0,
        )
    } else {
        return Err(ApiError::bad_request(
            "Provide either a saved portfolio/group selector or inline portfolio_holdings.",
        ));
    };

    let (scenario_key, scenario_label, base_shocks) = if let Some(ref explicit) =
        input.factor_shocks
    {
        (
            input
                .scenario_key
                .clone()
                .unwrap_or_else(|| "custom_shocks".to_string()),
            input
                .scenario_text
                .clone()
                .unwrap_or_else(|| "Custom Factor Shocks".to_string()),
            explicit.clone(),
        )
    } else {
        let hint = input
            .scenario_key
            .as_deref()
            .or(input.scenario_text.as_deref())
            .unwrap_or("ai_capex_unwind");
        let (k, l, s) = preset_stress_shocks(hint).ok_or_else(|| {
                ApiError::unprocessable(format!(
                    "'{hint}' is not a built-in scenario. Use ai_capex_unwind, yen_carry_unwind, rates_inflation_shock, global_recession or oil_energy_shock, or pass factor_shocks."
                ))
            })?;
        (k.to_string(), l.to_string(), s)
    };

    // The selector's own date priced the holdings, so the shocks must use the same one.
    let eval_date = selector_used.as_of_date.or(input.as_of_date);
    // Compute stress P&L first so `ScenarioSingleFlight`'s bounded book-model cache warms once,
    // then `compute_book_risk_analytics` hits the cached fitted betas directly without double regression!
    let outcome = Box::pin(evaluate_shocks_for_portfolio(
        &state.deps,
        &risk_portfolio,
        &base_shocks,
        None,
        complete_unspecified,
        4.0,
        eval_date,
    ))
    .await
    .map_err(map_free_engine_error)?;

    let risk_analytics: Option<RiskAnalyticsResponse> = Box::pin(compute_book_risk_analytics(
        &state.deps,
        &risk_portfolio,
        &reporting_currency,
        eval_date,
        valuation_opt.as_ref(),
        4.0,
    ))
    .await
    .ok();

    let performance_opt = if input.selector.is_some() {
        Box::pin(compute_selector_performance(state, &selector_used))
            .await
            .ok()
    } else {
        None
    };

    let mut factor_units = IndexMap::new();
    for k in base_shocks.keys() {
        let u = factor_by_name(k)
            .map(|f| f.unit.as_str())
            .unwrap_or("simple_return");
        factor_units.insert(k.clone(), u.to_string());
    }

    let analysis_id = input
        .analysis_id
        .unwrap_or_else(|| make_opaque_id("an", &format!("{owner_id}:{scope_label}")));
    let run_id = make_opaque_id("anrun", &format!("{analysis_id}:{scenario_key}"));
    let pin_hash = compute_input_pin_hash(
        &risk_portfolio.holdings,
        &base_shocks,
        effective_pricing_date.as_deref(),
        Some(&outcome.factor_date),
        &reporting_currency,
        kind,
    );

    if let Some(ref val) = valuation_opt {
        if val.valuation_unresolved {
            warnings.push(
                "Unresolved household aggregation overlap detected; reconcile lineage before relying on totals.".to_string(),
            );
        }
    }

    if let Some(ref l) = lineage {
        warnings.extend(l.warnings.iter().cloned());
    }

    let payload = json!({
        "scenario_key": scenario_key,
        "scenario_label": scenario_label,
        "portfolio_pnl": outcome.pnl,
        "ticker_betas_rel": outcome.ticker_betas_rel,
        "shrinkage_delta": outcome.shrinkage_delta,
        "risk_analytics": risk_analytics,
        "valuation_positions": valuation_opt.as_ref().map(|v| &v.positions),
        "performance": performance_opt,
        "valuation_unresolved": valuation_opt.as_ref().map(|v| v.valuation_unresolved).unwrap_or(false),
    });

    let branch_label = input
        .branch_label
        .unwrap_or_else(|| format!("Original ({scenario_label})"));

    let mut run = AnalysisRunRecord {
        run_id: run_id.clone(),
        analysis_id: analysis_id.clone(),
        parent_run_id: lineage.as_ref().map(|l| l.parent_run_id.clone()),
        owner_id: owner_id.to_string(),
        branch_label,
        operation_kind: lineage
            .as_ref()
            .map(|l| l.operation_kind)
            .unwrap_or(AnalysisOperationKind::Origin),
        analysis_kind: kind,
        scope_label: scope_label.clone(),
        selector: selector_used,
        resolved_positions,
        holdings_weights: risk_portfolio.holdings.clone(),
        holdings_basis: lineage
            .as_ref()
            .and_then(|l| l.carried_holdings_basis.clone())
            .or_else(|| run_manifest.as_ref().map(|m| m.holdings_basis.clone()))
            .unwrap_or_else(|| {
                if valuation_opt.is_some() {
                    "actual_units".to_string()
                } else {
                    "hypothetical_weights".to_string()
                }
            }),
        nav_reporting,
        reporting_currency: reporting_currency.clone(),
        fx_rates_to_reporting,
        fx_snapshot,
        request_id: None,
        request_fingerprint: None,
        data_complete,
        excluded_balance_count,
        requested_as_of_date: eval_date.map(|d| d.format("%Y-%m-%d").to_string()),
        effective_pricing_date,
        effective_fx_date,
        effective_factor_date: Some(outcome.factor_date.clone()),
        effective_factor_observation_end: Some(outcome.factor_date),
        completion_enabled: Some(complete_unspecified),
        horizon_label: "1M (4W)".to_string(),
        benchmark_ticker: input.benchmark.or(risk_portfolio.benchmark.clone()),
        factor_shocks: base_shocks,
        factor_units,
        locked_factors: input.locked_factors,
        assumptions_summary: vec![
            format!("Scenario: {scenario_label}"),
            format!("Reporting currency: {reporting_currency}"),
        ],
        assumption_diff: Vec::new(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: None,
        sampler_version: None,
        seed_exact: true,
        cache_key: None,
        input_pin_hash: pin_hash,
        run_manifest: manifest_on_factor_data(run_manifest, outcome.snapshot_as_of),
        coverage,
        warnings,
        payload,
        default_chart_id: None,
        charts: Vec::new(),
        reviews: Vec::new(),
        created_at: Utc::now(),
        expires_at: Some(Utc::now() + ChronoDuration::days(ANALYSIS_RUN_TTL_DAYS)),
    };

    let wf_chart = build_chart_spec_for_run(
        &run,
        AnalysisChartType::PnlWaterfall,
        None,
        Some(8),
        Some("holding"),
        None,
        lang,
        &[],
    );
    let scatter_chart = build_chart_spec_for_run(
        &run,
        AnalysisChartType::RiskVsCapitalScatter,
        None,
        None,
        None,
        None,
        lang,
        &[],
    );
    run.default_chart_id = Some(wf_chart.chart_id.clone());
    run.charts = vec![wf_chart, scatter_chart];

    save_and_cache_run(state, &run).await?;

    // Create or atomically update durable cross-client thread (serialized per analysis_id)
    let lock = state
        .analysis_review_cache
        .thread_lock(owner_id, &analysis_id);
    let _guard = lock.lock().await;
    let existing_thread = state
        .store
        .get_analysis_thread(owner_id, &analysis_id)
        .await
        .map_err(map_store_error)?;
    if let Some(mut t) = existing_thread {
        let exp = t.version;
        t.active_run_id = run.run_id.clone();
        t.active_chart_id = run.default_chart_id.clone();
        t.active_currency = run.reporting_currency.clone();
        if !t.run_ids.contains(&run.run_id) {
            t.run_ids.push(run.run_id.clone());
        }
        state
            .store
            .save_analysis_thread(&t, Some(exp))
            .await
            .map_err(map_store_error)?;
    } else {
        let t = AnalysisThreadRecord {
            analysis_id: analysis_id.clone(),
            owner_id: owner_id.to_string(),
            title: format!("{scope_label} · {scenario_label}"),
            language: lang.to_string(),
            active_run_id: run.run_id.clone(),
            active_chart_id: run.default_chart_id.clone(),
            active_comparison_id: None,
            active_currency: run.reporting_currency.clone(),
            run_ids: vec![run.run_id.clone()],
            turns: Vec::new(),
            comparisons: Vec::new(),
            version: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        state
            .store
            .save_analysis_thread(&t, None)
            .await
            .map_err(map_store_error)?;
    }
    Ok(run)
}

/// Branch a specified immutable parent run with validated native-unit factor overrides/deltas,
/// leaving the parent completely untouched.
#[allow(clippy::too_many_arguments)]
pub async fn branch_stress_run(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    factor_overrides: &IndexMap<String, f64>,
    factor_deltas: &IndexMap<String, f64>,
    new_locks: &[String],
    complete_unspecified: bool,
    branch_label: String,
    operation_kind: AnalysisOperationKind,
    lang: &str,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    branch_stress_run_inner(
        state,
        owner_id,
        parent,
        factor_overrides,
        factor_deltas,
        new_locks,
        complete_unspecified,
        branch_label,
        operation_kind,
        lang,
        None,
        None,
    )
    .await
}

/// Branch a specified immutable parent run with an explicit idempotency `request_id`.
/// Reusing the same `request_id` with identical inputs returns the existing child; reusing it
/// with different financial inputs returns `409 Conflict`.
#[allow(clippy::too_many_arguments)]
pub async fn branch_stress_run_with_request_id(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    factor_overrides: &IndexMap<String, f64>,
    factor_deltas: &IndexMap<String, f64>,
    new_locks: &[String],
    complete_unspecified: bool,
    branch_label: String,
    operation_kind: AnalysisOperationKind,
    lang: &str,
    request_id: Option<&str>,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    branch_stress_run_inner(
        state,
        owner_id,
        parent,
        factor_overrides,
        factor_deltas,
        new_locks,
        complete_unspecified,
        branch_label,
        operation_kind,
        lang,
        request_id,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn branch_stress_run_inner(
    state: &AppState,
    owner_id: &str,
    parent: &AnalysisRunRecord,
    factor_overrides: &IndexMap<String, f64>,
    factor_deltas: &IndexMap<String, f64>,
    new_locks: &[String],
    complete_unspecified: bool,
    branch_label: String,
    operation_kind: AnalysisOperationKind,
    lang: &str,
    request_id: Option<&str>,
    request_fingerprint_override: Option<&str>,
) -> std::result::Result<(AnalysisRunRecord, Vec<AssumptionDiffRow>), ApiError> {
    let req_fp = match request_fingerprint_override {
        Some(fp) => fp.to_string(),
        None => compute_request_fingerprint(
            "branch",
            &parent.run_id,
            None,
            factor_overrides,
            factor_deltas,
            new_locks,
            complete_unspecified,
            None,
            &[],
            parent.effective_pricing_date.as_deref(),
            parent.effective_factor_date.as_deref(),
        ),
    };
    if let Some(existing) =
        resolve_idempotent_or_conflict(state, owner_id, &parent.analysis_id, request_id, &req_fp)
            .await?
    {
        let diff = existing.assumption_diff.clone();
        return Ok((existing, diff));
    }
    let mut next_shocks = parent.factor_shocks.clone();
    let mut locks = parent.locked_factors.clone();
    for l in new_locks {
        let u = l.trim().to_ascii_uppercase();
        if !u.is_empty() && !locks.iter().any(|x| x.eq_ignore_ascii_case(&u)) {
            locks.push(u);
        }
    }

    let mut diff_rows = Vec::new();
    for (fk, &val) in factor_overrides {
        let fku = fk.trim().to_ascii_uppercase();
        if factor_by_name(&fku).is_none() {
            return Err(ApiError::unprocessable(format!(
                "Unsupported factor '{fku}' not present in live FACTORS registry."
            )));
        }
        let before = parent.factor_shocks.get(&fku).copied();
        next_shocks.insert(fku.clone(), val);
        let unit = factor_by_name(&fku)
            .map(|f| f.unit.as_str())
            .unwrap_or("simple_return");
        diff_rows.push(AssumptionDiffRow {
            key: fku.clone(),
            label: factor_by_name(&fku)
                .map(|f| f.display_name.to_string())
                .unwrap_or_else(|| fku.clone()),
            unit: unit.to_string(),
            before,
            after: Some(val),
            delta: Some(val - before.unwrap_or(0.0)),
            before_display: before
                .map(|b| format_factor_val(&fku, b))
                .unwrap_or_else(|| "0 (unset)".to_string()),
            after_display: format_factor_val(&fku, val),
            locked: locks.iter().any(|x| x.eq_ignore_ascii_case(&fku)),
            source: "override".to_string(),
        });
    }
    for (fk, &delta) in factor_deltas {
        let fku = fk.trim().to_ascii_uppercase();
        if factor_by_name(&fku).is_none() {
            return Err(ApiError::unprocessable(format!(
                "Unsupported factor '{fku}' not present in live FACTORS registry."
            )));
        }
        let before = next_shocks.get(&fku).copied().unwrap_or(0.0);
        let after = before + delta;
        next_shocks.insert(fku.clone(), after);
        let unit = factor_by_name(&fku)
            .map(|f| f.unit.as_str())
            .unwrap_or("simple_return");
        diff_rows.push(AssumptionDiffRow {
            key: fku.clone(),
            label: factor_by_name(&fku)
                .map(|f| f.display_name.to_string())
                .unwrap_or_else(|| fku.clone()),
            unit: unit.to_string(),
            before: Some(before),
            after: Some(after),
            delta: Some(delta),
            before_display: format_factor_val(&fku, before),
            after_display: format_factor_val(&fku, after),
            locked: locks.iter().any(|x| x.eq_ignore_ascii_case(&fku)),
            source: "incremental_delta".to_string(),
        });
    }

    let pf = Portfolio::new(
        &parent.run_id,
        &parent.scope_label,
        parent.holdings_weights.clone(),
        parent.benchmark_ticker.clone(),
    )
    .map_err(map_free_engine_error)?;
    let pinned_date = parent
        .requested_as_of_date
        .as_deref()
        .or(parent.effective_pricing_date.as_deref())
        .or(parent.effective_factor_date.as_deref())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());

    let outcome = evaluate_shocks_for_portfolio(
        &state.deps,
        &pf,
        &next_shocks,
        None,
        complete_unspecified,
        4.0,
        pinned_date,
    )
    .await
    .map_err(map_free_engine_error)?;

    let mut factor_units = parent.factor_units.clone();
    for k in next_shocks.keys() {
        let u = factor_by_name(k)
            .map(|f| f.unit.as_str())
            .unwrap_or("simple_return");
        factor_units.insert(k.clone(), u.to_string());
    }

    let run_id = make_opaque_id("anrun", &format!("{}:branch", parent.run_id));
    let pin_hash = compute_input_pin_hash(
        &parent.holdings_weights,
        &next_shocks,
        parent.effective_pricing_date.as_deref(),
        Some(&outcome.factor_date),
        &parent.reporting_currency,
        parent.analysis_kind,
    );

    let mut next_payload = parent.payload.clone();
    if let Some(obj) = next_payload.as_object_mut() {
        obj.insert("portfolio_pnl".to_string(), json!(outcome.pnl));
        obj.insert(
            "ticker_betas_rel".to_string(),
            json!(outcome.ticker_betas_rel),
        );
    }

    let mut child = AnalysisRunRecord {
        run_id: run_id.clone(),
        analysis_id: parent.analysis_id.clone(),
        parent_run_id: Some(parent.run_id.clone()),
        owner_id: owner_id.to_string(),
        branch_label,
        operation_kind,
        analysis_kind: parent.analysis_kind,
        scope_label: parent.scope_label.clone(),
        selector: parent.selector.clone(),
        resolved_positions: parent.resolved_positions.clone(),
        holdings_weights: parent.holdings_weights.clone(),
        holdings_basis: parent.holdings_basis.clone(),
        nav_reporting: parent.nav_reporting,
        reporting_currency: parent.reporting_currency.clone(),
        fx_rates_to_reporting: parent.fx_rates_to_reporting.clone(),
        fx_snapshot: parent.fx_snapshot.clone(),
        request_id: request_id.map(str::to_string),
        request_fingerprint: request_id.map(|_| req_fp.clone()),
        data_complete: parent.data_complete,
        excluded_balance_count: parent.excluded_balance_count,
        requested_as_of_date: parent.requested_as_of_date.clone(),
        effective_pricing_date: parent.effective_pricing_date.clone(),
        effective_fx_date: parent.effective_fx_date.clone(),
        effective_factor_date: Some(outcome.factor_date.clone()),
        effective_factor_observation_end: Some(outcome.factor_date),
        completion_enabled: Some(complete_unspecified),
        horizon_label: parent.horizon_label.clone(),
        benchmark_ticker: parent.benchmark_ticker.clone(),
        factor_shocks: next_shocks,
        factor_units,
        locked_factors: locks,
        assumptions_summary: diff_rows
            .iter()
            .map(|d| format!("{}: {} → {}", d.key, d.before_display, d.after_display))
            .collect(),
        assumption_diff: diff_rows.clone(),
        model_version: NAMI_ENGINE_VERSION.to_string(),
        seed: parent.seed.clone(),
        sampler_version: parent.sampler_version.clone(),
        seed_exact: parent.seed_exact,
        cache_key: None,
        input_pin_hash: pin_hash,
        run_manifest: manifest_on_factor_data(parent.run_manifest.clone(), outcome.snapshot_as_of),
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
        None,
        Some(8),
        Some("holding"),
        None,
        lang,
        &[],
    );
    let cmp = build_chart_spec_for_run(
        &child,
        AnalysisChartType::ScenarioComparison,
        None,
        None,
        None,
        None,
        lang,
        &[parent.clone(), child.clone()],
    );
    child.default_chart_id = Some(cmp.chart_id.clone());
    child.charts = vec![cmp, wf];

    save_and_cache_run(state, &child).await?;
    register_run_in_thread_atomic(state, owner_id, &child, true).await?;
    Ok((child, diff_rows))
}

pub(super) const MAX_AXIS_POINTS: usize = 7;

/// Grid points that always reach both ends of the requested range. A step too fine for
/// `MAX_AXIS_POINTS` is widened by whole multiples; `true` reports that the step was changed.
pub(super) fn build_axis_steps(lo: f64, hi: f64, step: f64) -> (Vec<f64>, bool) {
    if !(lo.is_finite() && hi.is_finite() && step.is_finite()) {
        return (vec![0.0], true);
    }
    let (lo, hi) = (lo.min(hi), lo.max(hi));
    let base = step.abs().max(0.5);
    let max_intervals = (MAX_AXIS_POINTS - 1) as f64;
    let intervals = (hi - lo) / base;
    let fewest = ((intervals - 1e-6) / max_intervals).ceil().max(1.0);
    // Prefer a multiple that lands on both ends over the finest one that does not.
    let multiple = [fewest, fewest + 1.0, fewest + 2.0]
        .into_iter()
        .find(|m| (intervals / m - (intervals / m).round()).abs() < 1e-6)
        .filter(|_| fewest > 1.0)
        .unwrap_or(fewest);
    let s = base * multiple;
    let round2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut vals: Vec<f64> = (0..MAX_AXIS_POINTS)
        .map(|i| lo + s * i as f64)
        .take_while(|v| *v <= hi + 1e-6)
        .map(round2)
        .collect();
    if vals.len() < MAX_AXIS_POINTS && vals.last().is_some_and(|v| hi - v > 1e-2) {
        vals.push(round2(hi));
    }
    (vals, (s - step.abs()).abs() > 1e-9)
}

/// Axis label in the factor's own unit (`bp` for yields) with only the decimals it needs.
pub(super) fn format_axis_step(factor: &str, value: f64) -> String {
    let unit = match factor_by_name(factor).map(|f| f.unit) {
        Some(FactorReturnUnit::YieldChange) => " bp",
        _ => "%",
    };
    let decimals = (0..2)
        .find(|d| {
            let scale = 10_f64.powi(*d);
            ((value * scale).round() / scale - value).abs() < 1e-9
        })
        .unwrap_or(2) as usize;
    format!("{value:+.decimals$}{unit}")
}

pub(super) fn pct_to_native_shock(factor: &str, pct_points: f64) -> f64 {
    let unit = factor_by_name(factor)
        .map(|f| f.unit)
        .unwrap_or(FactorReturnUnit::SimpleReturn);
    match unit {
        FactorReturnUnit::LogReturn => (1.0 + pct_points / 100.0).max(0.05).ln(),
        FactorReturnUnit::YieldChange => pct_points / 10_000.0,
        FactorReturnUnit::SimpleReturn => pct_points / 100.0,
    }
}
