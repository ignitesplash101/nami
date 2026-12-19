use super::*;

// ---------------------------------------------------------------------------
// Primary scenario orchestrator
// ---------------------------------------------------------------------------

/// End-to-end scenario pipeline: cache check, optional MTM marking, concurrent
/// market/regime/benchmark fetch, background FX + beta + explainer preparation,
/// Gemini analog selection & two-step shock proposal, attribution, diagnostics,
/// canonical caching, and post-cache MTM + benchmark overlays.
pub async fn run_scenario(
    deps: &ScenarioEngineDeps,
    gemini: &GeminiService,
    req: &RunScenarioRequest,
    progress: &dyn ProgressSink,
) -> Result<ScenarioResult> {
    // 1. Single live-date anchor so runs crossing 16:00 ET stay self-consistent.
    let live_as_of = latest_market_date();
    let requested_as_of = req.market_date.unwrap_or(live_as_of);
    if requested_as_of < nami_core::calendar::min_market_date() {
        return Err(NamiError::Validation(format!(
            "as_of_date ({requested_as_of}) is earlier than the minimum supported market date ({}).",
            nami_core::calendar::min_market_date()
        )));
    }
    let effective_as_of = resolve_effective_market_date(requested_as_of, live_as_of);
    let is_backdated = effective_as_of < live_as_of;
    let use_analog_only = is_backdated || req.pinned_event_ids.is_some();

    let benchmark_ticker =
        resolve_benchmark(&req.portfolio, &req.portfolio_key, req.benchmark.as_deref());

    // 2. Cache check.
    progress.stage("cache_check", "start");
    let key = compute_scenario_cache_key_for_effective_date(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        effective_as_of,
        req.position_quantities.as_ref(),
        req.pinned_event_ids.as_deref(),
        req.language,
    )?;

    // 3. Hot LRU -> GCS cache lookup unless skip_cache.
    if !req.skip_cache {
        let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
        if let Some(cached_val) = cached_json_or_miss(deps, &key, ttl_hours).await {
            let cached_result: ScenarioResult =
                serde_json::from_value(cached_val).map_err(|e| {
                    NamiError::Internal(format!(
                        "Cached scenario payload could not be decoded: {e}"
                    ))
                })?;
            progress.stage("cache_hit", "done");
            progress.cache_hit(true);
            let qty_for_mtm = non_empty_map(req.position_quantities.as_ref())
                .or_else(|| non_empty_map(cached_result.position_quantities.as_ref()))
                .cloned();
            let ccy_for_mtm = req
                .reporting_currency
                .as_deref()
                .or(cached_result.reporting_currency.as_deref())
                .map(ToString::to_string);
            let marked = apply_mtm(
                cached_result,
                qty_for_mtm.as_ref(),
                req.portfolio_nav,
                ccy_for_mtm.as_deref(),
                None,
                deps.market.as_ref(),
            )
            .await?;
            return Ok(
                benchmark_overlay(marked, benchmark_ticker.as_deref(), deps, None, None).await,
            );
        }
    }
    progress.cache_hit(false);
    progress.stage("cache_check", "done");

    // 4. Pre-LLM MTM marking (fail-closed) when position_quantities is supplied.
    let mut portfolio_obj = req.portfolio.clone();
    let active_quantities = non_empty_map(req.position_quantities.as_ref());
    let mut mark_result: Option<MarkResult> = None;
    if let Some(qtys) = active_quantities {
        let ccy = req.reporting_currency.as_deref().unwrap_or("USD");
        let mr = mark_book(qtys, effective_as_of, ccy, deps.market.as_ref()).await?;
        portfolio_obj = Portfolio::new(
            portfolio_obj.name,
            portfolio_obj.description,
            mr.weights.clone(),
            portfolio_obj.benchmark,
        )?;
        mark_result = Some(mr);
    }

    // 5. Event registry (end-date filtered when backdated).
    let full_events = load_events()?;
    let (events, analog_summaries) = if is_backdated {
        let filtered = filter_events_as_of(full_events, effective_as_of);
        if filtered.len() < MIN_ELIGIBLE_ANALOG_EVENTS {
            return Err(NamiError::Validation(format!(
                "Backdating to {} leaves only {} eligible historical analogs \
(minimum {MIN_ELIGIBLE_ANALOG_EVENTS} required). Try a more recent as-of date.",
                effective_as_of.format("%Y-%m-%d"),
                filtered.len(),
            )));
        }
        let summaries = summarize_events(&filtered);
        (filtered, summaries)
    } else {
        (full_events.clone(), summarize_events(full_events))
    };

    let mut factor_universe_desc = factor_prompt_descriptions(None);
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };

    // 6. Concurrent market fetch (portfolio prices, benchmark background task,
    //    factor returns+history, and fail-open regime indicators).
    progress.stage("market", "start");
    let benchmark_handle: Option<AbortOnDrop<Result<TimeSeriesMatrix>>> =
        benchmark_ticker.clone().map(|bt| {
            let market = Arc::clone(&deps.market);
            let lookback = deps.config.beta_lookback_weeks;
            AbortOnDrop::new(tokio::spawn(async move {
                market
                    .fetch_weekly_prices(&[bt], None, yf_end, Some(lookback))
                    .await
            }))
        });

    let market_tickers = portfolio_obj.market_tickers();
    let (prices_res, factors_res, regime_prices, fred_curves, jgb_curves) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        ),
        async {
            if let Some(cutoff) = yf_end {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        cutoff,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
        async {
            if is_backdated {
                fetch_regime_indicators(yf_end, REGIME_LOOKBACK_WEEKS, deps.market.as_ref()).await
            } else {
                deps.warm_cache
                    .get_regime_indicators(REGIME_LOOKBACK_WEEKS, deps.market.as_ref())
                    .await
            }
        },
        deps.warm_cache.get_fred_macro_curves(),
        deps.warm_cache.get_jgb_macro_curves(),
    );

    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;

    // 7. Pre-2019 vintage factor dropping when backdated.
    let vintage_dropped_factors = if is_backdated {
        apply_vintage_factor_filter(
            &mut factor_returns,
            &mut factor_history,
            Some(&mut factor_universe_desc),
        )
    } else {
        Vec::new()
    };

    // 8. Market regime context snapshot (including vintage-safe US FRED + Japan MOF JGB curves).
    let market_context = merge_jgb_macro_context(
        build_market_regime_context(
            effective_as_of,
            Some(&factor_returns),
            Some(&ticker_prices),
            Some(&portfolio_obj.holdings),
            regime_prices.as_ref(),
            fred_curves.as_ref(),
        ),
        jgb_curves.as_ref(),
        effective_as_of,
    );
    progress.stage("market", "done");

    // 9. Background engine-prep task overlapping the Gemini chain.
    let prep_portfolio = portfolio_obj.clone();
    let prep_config = deps.config.clone();
    let prep_market = Arc::clone(&deps.market);
    let prep_factor_returns = factor_returns.clone();
    let prep_factor_history = factor_history.clone();

    let betas_handle: AbortOnDrop<Result<FittedBookModel>> =
        AbortOnDrop::new(tokio::spawn(async move {
            let local_returns = ticker_prices.pct_change_weekly();
            let t_returns =
                convert_weekly_returns_to_usd(&local_returns, prep_market.as_ref(), yf_end).await?;
            tokio::task::spawn_blocking(move || {
                let model = fit_book_model_in_relative_basis(
                    &prep_portfolio,
                    &prep_config,
                    &prep_factor_returns,
                    &t_returns,
                )?;
                if let Some(ref hist) = prep_factor_history {
                    let rel_hist = model.basis.transform_returns(hist);
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        warm_full_conditional_explainer(
                            &model.betas_rel,
                            &prep_portfolio.holdings,
                            &rel_hist,
                            DEFAULT_MIN_BACKGROUND_ROWS,
                        );
                    }));
                }
                Ok(model)
            })
            .await
            .map_err(|e| NamiError::Internal(format!("Beta preparation task failed: {e}")))?
        }));

    // 10. Analog selection (pinned or LLM) + registry & cardinality validation.
    progress.stage("analogs", "start");
    let (selected_events, selected_ids) = if let Some(ref pinned) = req.pinned_event_ids {
        let ids = pinned.clone();
        let selections: Vec<AnalogSelection> = ids
            .iter()
            .map(|eid| AnalogSelection {
                event_id: eid.clone(),
                why_relevant: "Pinned from the source scenario (fixed-context decomposition)."
                    .to_string(),
            })
            .collect();
        (selections, ids)
    } else {
        let analog_out = gemini
            .select_analogs(
                &req.scenario_text,
                &analog_summaries,
                market_context.as_ref(),
                req.language.as_str(),
            )
            .await?;
        let ids: Vec<String> = analog_out
            .selected_events
            .iter()
            .map(|a| a.event_id.clone())
            .collect();
        (analog_out.selected_events, ids)
    };

    let unknown_ids: Vec<String> = selected_ids
        .iter()
        .filter(|eid| !events.contains_key(eid.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !unknown_ids.is_empty() {
        let prefix = if is_backdated { "backdated " } else { "" };
        return Err(NamiError::Validation(format!(
            "Analog selector returned event ids not in the {prefix}registry: {unknown_ids:?}. Please re-run the scenario."
        )));
    }

    let unique_ids: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
    if !(MIN_SELECTED_ANALOGS..=MAX_SELECTED_ANALOGS).contains(&unique_ids.len()) {
        return Err(NamiError::Validation(format!(
            "Analog selection must contain {MIN_SELECTED_ANALOGS} to {MAX_SELECTED_ANALOGS} unique events; got {}. Please re-run the scenario.",
            unique_ids.len(),
        )));
    }
    progress.stage("analogs", "done");

    // 11. Empirical envelope & per-event returns.
    progress.stage("envelope", "start");
    let returns_matrix = deps
        .warm_cache
        .get_selected_event_returns_matrix(&selected_ids, &events, deps.market.as_ref())
        .await?;
    let envelope = compute_envelope_from_matrix(&returns_matrix);
    let per_event_returns = build_per_event_records(&returns_matrix, &events)?;
    progress.stage("envelope", "done");

    // 12. Grounded or analog-only narrative + structured shock extraction.
    progress.stage("narrative", "start");
    let selected_analog_summaries: Option<Vec<EventSummary>> = if use_analog_only {
        Some(
            selected_ids
                .iter()
                .filter_map(|eid| events.get(eid))
                .map(|e| EventSummary {
                    id: e.id.clone(),
                    name: e.name.clone(),
                    start_date: e.start_date.format("%Y-%m-%d").to_string(),
                    end_date: e.end_date.format("%Y-%m-%d").to_string(),
                    tags: e.tags.clone(),
                    description: e.description.clone(),
                })
                .collect(),
        )
    } else {
        None
    };

    let propose_req = ProposeShocksRequest {
        scenario_text: &req.scenario_text,
        portfolio: &portfolio_obj,
        factor_universe_descriptions: &factor_universe_desc,
        envelope: &envelope,
        analog_grounded: use_analog_only,
        as_of_date: if use_analog_only {
            Some(effective_as_of)
        } else {
            None
        },
        selected_analog_events: selected_analog_summaries.as_deref(),
        per_event_returns: Some(&per_event_returns),
        market_context: market_context.as_ref(),
        language: req.language.as_str(),
    };
    let (shock_out, citations) = gemini
        .propose_shocks_with_retry(
            &propose_req,
            |output| validate_shock_proposal(output, &envelope, &portfolio_obj),
            1,
        )
        .await?;
    progress.stage("narrative", "done");

    // 13. Join background betas & compute analog replay in the relative basis.
    progress.stage("betas", "start");
    let model = betas_handle
        .join()
        .await
        .map_err(|e| NamiError::Internal(format!("Beta preparation task join failed: {e}")))??;
    let analog_replay = build_analog_replay(
        &portfolio_obj,
        &model.betas_rel,
        &model.basis,
        &returns_matrix,
    );
    progress.stage("betas", "done");

    // 14. Attribution & completed pricing (filter vintage-dropped factors, strip CASH periphery).
    progress.stage("attribution", "start");
    let vintage_dropped_set: HashSet<&str> =
        vintage_dropped_factors.iter().map(String::as_str).collect();
    let mut applied_factor_shocks: IndexMap<String, f64> = IndexMap::new();
    for fs in &shock_out.factor_shocks {
        if !vintage_dropped_set.contains(fs.factor.as_str())
            || model.betas_rel.factor_index(&fs.factor).is_some()
        {
            applied_factor_shocks.insert(fs.factor.clone(), fs.shock);
        }
    }
    let mut applied_periphery_shocks: IndexMap<String, f64> = IndexMap::new();
    for ps in &shock_out.periphery_shocks {
        if ps.ticker != CASH_TICKER {
            applied_periphery_shocks.insert(ps.ticker.clone(), ps.shock);
        }
    }

    let window_days: Vec<i64> = per_event_returns
        .iter()
        .map(|r| r.window_calendar_days)
        .collect();
    let pnl_uncertainty = build_pnl_uncertainty(
        Some(&model.residuals),
        &model.stats,
        &portfolio_obj.holdings,
        &window_days,
        shock_out.horizon_weeks,
    );
    let horizon_weeks = pnl_uncertainty
        .as_ref()
        .map(|u| u.horizon_weeks)
        .filter(|h| h.is_finite() && *h > 0.0)
        .unwrap_or(4.0);

    let full_cov_pair = shrunk_covariance(&factor_returns).ok();

    let pnl_portfolio = portfolio_obj.clone();
    let pnl_betas = model.betas_rel.clone();
    let pnl_basis = model.basis.clone();
    let pnl_history = factor_history.clone();
    let pnl_cov_pair = full_cov_pair.clone();
    let (portfolio_pnl_model, shock_completion) = tokio::task::spawn_blocking(move || {
        let cov_ref = pnl_cov_pair.as_ref().map(|(c, _)| c);
        let delta = pnl_cov_pair.as_ref().map(|(_, d)| *d).unwrap_or(0.0);
        let direct = portfolio_pnl_direct_relative(
            &pnl_portfolio,
            &pnl_betas,
            &pnl_basis,
            &applied_factor_shocks,
            Some(&applied_periphery_shocks),
            pnl_history.as_ref(),
            cov_ref,
            delta,
            horizon_weeks,
        )?;
        Ok::<_, NamiError>((direct.pnl, direct.completion))
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Attribution task join failed: {e}")))??;
    progress.stage("attribution", "done");

    // 15. Analytical summary blocks & diagnostics.
    let factor_envelope = envelope_to_map(&envelope);
    let regression_quality = build_regression_quality(&model.stats, &deps.config);
    let severity_ladder = compute_severity_ladder_coherent(
        portfolio_pnl_model.total_pnl,
        &shock_out.factor_shocks,
        &factor_envelope,
        shock_out.mild_scale,
        shock_out.severe_scale,
    );
    let mut risk_diagnostics = generate_risk_diagnostics_with_cov(
        &shock_out.factor_shocks,
        &envelope,
        factor_history.as_ref(),
        full_cov_pair.as_ref().map(|(c, _)| c),
        &portfolio_pnl_model,
        Some(&portfolio_obj.holdings),
        Some(&shock_out.periphery_shocks),
        Some(&regression_quality),
        Some(&analog_replay),
        pnl_uncertainty.as_ref().map(|u| u.horizon_weeks),
    );
    if req.language == SupportedLanguage::Ja {
        localize_diagnostics_ja(&mut risk_diagnostics);
    }

    // 16. Canonical return-space result (no MTM dollar outputs or benchmark overlay).
    let canonical = ScenarioResult {
        scenario_text: req.scenario_text.clone(),
        market_date: effective_as_of,
        portfolio_key: req.portfolio_key.clone(),
        portfolio_name: portfolio_obj.name.clone(),
        portfolio_holdings: portfolio_obj.holdings.clone(),
        analogs_selected: selected_events,
        factor_shocks: shock_out.factor_shocks,
        periphery_shocks: shock_out.periphery_shocks,
        narrative: shock_out.narrative,
        citations,
        factor_envelope,
        portfolio_pnl: portfolio_pnl_model,
        narrative_shapley: None,
        adjustment_history: Vec::new(),
        risk_diagnostics,
        regression_quality: Some(regression_quality),
        analog_event_returns: Some(per_event_returns),
        analog_replay: Some(analog_replay),
        pnl_uncertainty,
        severity_ladder: Some(severity_ladder),
        requested_as_of_date: Some(requested_as_of),
        narrative_mode: if use_analog_only {
            NarrativeMode::AnalogOnly
        } else {
            NarrativeMode::Grounded
        },
        selected_event_ids: selected_ids,
        portfolio_nav: None,
        reporting_currency: if active_quantities.is_some() {
            Some(
                req.reporting_currency
                    .clone()
                    .unwrap_or_else(|| "USD".to_string()),
            )
        } else {
            None
        },
        position_quantities: active_quantities.cloned(),
        position_values: None,
        mark_prices: None,
        price_date_by_ticker: None,
        fx_rates: None,
        fx_date_by_currency: None,
        benchmark_ticker: None,
        benchmark_pnl: None,
        active_return: None,
        language: req.language,
        shock_completion,
    };

    put_json_best_effort(deps, &key, &canonical).await;

    // 17. Post-cache MTM & fail-open benchmark overlays.
    let marked = apply_mtm(
        canonical,
        active_quantities,
        req.portfolio_nav,
        req.reporting_currency.as_deref(),
        mark_result,
        deps.market.as_ref(),
    )
    .await?;

    let mut benchmark_returns: Option<TimeSeriesMatrix> = None;
    let mut benchmark_failed = false;
    if let Some(handle) = benchmark_handle {
        match handle.join().await {
            Ok(Ok(bench_prices)) => {
                let local_bench = bench_prices.pct_change_weekly();
                match convert_weekly_returns_to_usd(&local_bench, deps.market.as_ref(), yf_end)
                    .await
                {
                    Ok(usd_bench) => benchmark_returns = Some(usd_bench),
                    Err(err) => {
                        tracing::warn!(
                            "Benchmark FX conversion unavailable for {:?}: {err}",
                            benchmark_ticker
                        );
                        benchmark_failed = true;
                    }
                }
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    "Benchmark price fetch unavailable for {:?}: {err}",
                    benchmark_ticker
                );
                benchmark_failed = true;
            }
            Err(join_err) => {
                tracing::warn!(
                    "Benchmark price fetch task failed for {:?}: {join_err}",
                    benchmark_ticker
                );
                benchmark_failed = true;
            }
        }
    }
    if benchmark_failed {
        return Ok(marked);
    }

    Ok(benchmark_overlay(
        marked,
        benchmark_ticker.as_deref(),
        deps,
        Some(&factor_returns),
        benchmark_returns.as_ref(),
    )
    .await)
}
