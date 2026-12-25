use super::*;

// ---------------------------------------------------------------------------
// Phase 59: Multi-Horizon Macro Stress & Trajectory Pipelines
// ---------------------------------------------------------------------------

/// Input parameters for [`run_horizon_scenario`].
#[derive(Debug, Clone)]
pub struct RunHorizonScenarioRequest {
    pub scenario_text: String,
    pub horizons: Vec<(String, f64)>,
    pub weight_mode: HorizonWeightMode,
    pub portfolio: Portfolio,
    pub portfolio_key: String,
    pub market_date: Option<NaiveDate>,
    pub benchmark: Option<String>,
    pub language: SupportedLanguage,
    pub skip_cache: bool,
}

/// Default tactical horizon grid (`1W`, `1M`, `3M`, `6M`, `1Y` in exact integer weeks).
pub fn default_tactical_horizons() -> Vec<(String, f64)> {
    vec![
        ("1W".to_string(), 1.0),
        ("1M".to_string(), 4.0),
        ("3M".to_string(), 13.0),
        ("6M".to_string(), 26.0),
        ("1Y".to_string(), 52.0),
    ]
}

/// Deterministic cache key for LLM multi-horizon macro scenario runs.
#[allow(clippy::too_many_arguments)]
pub fn compute_horizon_cache_key(
    scenario_text: &str,
    portfolio_key: &str,
    portfolio_holdings: &IndexMap<String, f64>,
    horizons: &[(String, f64)],
    weight_mode: HorizonWeightMode,
    config: &Config,
    market_date: Option<NaiveDate>,
    benchmark_ticker: Option<&str>,
    language: SupportedLanguage,
) -> String {
    let today = latest_market_date();
    let effective_as_of = resolve_effective_market_date(market_date.unwrap_or(today), today);
    let holdings_bt: BTreeMap<String, f64> = portfolio_holdings
        .iter()
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    let rspec = default_regression_spec(config.beta_lookback_weeks, config.ridge_alpha);
    horizon_scenario_cache_key(&HorizonCacheKeyInput {
        scenario_text,
        portfolio_key,
        portfolio_holdings: &holdings_bt,
        horizons,
        weight_mode: weight_mode.as_str(),
        market_date: effective_as_of,
        model_id: &config.vertex_model_id,
        horizon_prompt_version: HORIZON_PROMPT_VERSION,
        factor_universe_version: factor_universe_version(),
        regression_spec: &rspec,
        benchmark_ticker,
        structured_thinking_level: config.structured_thinking_level.as_deref(),
        language: language.as_str(),
    })
}

pub(super) async fn fit_benchmark_betas_for_horizon(
    deps: &ScenarioEngineDeps,
    benchmark_ticker: Option<&str>,
    as_of: NaiveDate,
    is_backdated: bool,
    yf_end: Option<NaiveDate>,
    factor_returns: &TimeSeriesMatrix,
    basis: &RelativeBasis,
) -> Option<BetaMatrix> {
    let bt = benchmark_ticker?;
    if !is_backdated {
        if let Some(cached) = deps.warm_cache.get_cached_benchmark_betas(
            bt,
            as_of,
            deps.config.beta_lookback_weeks,
            deps.config.ridge_alpha,
            factor_returns,
        ) {
            return Some(cached);
        }
    }
    let bench_prices = deps
        .market
        .fetch_weekly_prices(
            &[bt.to_string()],
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        )
        .await
        .ok()?;
    let local_bench = bench_prices.pct_change_weekly();
    let bench_returns = convert_weekly_returns_to_usd(&local_bench, deps.market.as_ref(), yf_end)
        .await
        .ok()?;
    let mut h = IndexMap::new();
    h.insert(bt.to_string(), 1.0);
    let bench_portfolio = Portfolio::new(bt, "Benchmark", h, None).ok()?;
    let factor_returns_rel = basis.transform_returns(factor_returns);
    let (betas, _, _) = estimate_betas_cash_aware(
        &bench_portfolio,
        &deps.config,
        &factor_returns_rel,
        &bench_returns,
    )
    .ok()?;
    if !is_backdated {
        deps.warm_cache.remember_benchmark_betas(
            bt,
            as_of,
            deps.config.beta_lookback_weeks,
            deps.config.ridge_alpha,
            factor_returns,
            betas.clone(),
        );
    }
    Some(betas)
}

/// Zero-LLM multi-horizon macro completion, dual plausibility, compounded path pricing, and
/// `1e-12`-reconciled Conditional Shapley attribution (used by Sandbox & Merged Scenarios).
#[allow(clippy::too_many_arguments)]
pub async fn compute_horizon_path_free(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    portfolio_key: &str,
    checkpoints: &[HorizonCheckpointInput],
    weight_mode: HorizonWeightMode,
    benchmark: Option<&str>,
    as_of_date: Option<NaiveDate>,
    source_mode: &str,
    narrative: &str,
    macro_assumptions: &[String],
) -> Result<HorizonPathResponse> {
    let live_as_of = latest_market_date();
    if let Some(req_d) = as_of_date {
        nami_core::calendar::validate_market_date(req_d, live_as_of)?;
    }
    let effective_as_of =
        resolve_effective_market_date(as_of_date.unwrap_or(live_as_of), live_as_of);
    let is_backdated = effective_as_of < live_as_of;
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };
    let benchmark_ticker = resolve_benchmark(portfolio, portfolio_key, benchmark);
    let market_tickers = portfolio.market_tickers();

    let (prices_res, factors_res, cov_res, full_curated) = tokio::join!(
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
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            yf_end,
            deps.market.as_ref(),
            shrunk_covariance,
        ),
        deps.warm_cache.get_curated_full_factor_returns(),
    );

    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;
    if is_backdated {
        apply_vintage_factor_filter(&mut factor_returns, &mut factor_history, None);
    }
    let (cov_1w, shrinkage_delta) = cov_res?;

    let local_returns = ticker_prices.pct_change_weekly();
    let ticker_returns =
        convert_weekly_returns_to_usd(&local_returns, deps.market.as_ref(), yf_end).await?;

    let book_owned = portfolio.clone();
    let config_owned = deps.config.clone();
    let fr_for_fit = factor_returns.clone();
    let model = tokio::task::spawn_blocking(move || {
        fit_book_model_in_relative_basis(&book_owned, &config_owned, &fr_for_fit, &ticker_returns)
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Horizon beta fit failed: {e}")))??;

    let bench_betas = fit_benchmark_betas_for_horizon(
        deps,
        benchmark_ticker.as_deref(),
        effective_as_of,
        is_backdated,
        yf_end,
        &factor_returns,
        &model.basis,
    )
    .await;

    let rolling_source = full_curated.unwrap_or_else(|| factor_returns.clone());
    let portfolio_owned = portfolio.clone();
    let portfolio_key_owned = portfolio_key.to_string();
    let checkpoints_owned = checkpoints.to_vec();
    let source_mode_owned = source_mode.to_string();
    let narrative_owned = narrative.to_string();
    let macro_assumptions_owned = macro_assumptions.to_vec();

    tokio::task::spawn_blocking(move || {
        compute_horizon_path(&HorizonPathComputeInput {
            portfolio: &portfolio_owned,
            portfolio_key: &portfolio_key_owned,
            as_of: effective_as_of,
            checkpoints: &checkpoints_owned,
            weight_mode,
            betas_rel: &model.betas_rel,
            basis: &model.basis,
            cov_1w: &cov_1w,
            shrinkage_delta,
            factor_history_abs: factor_history.as_ref(),
            residuals: Some(&model.residuals),
            stats: &model.stats,
            rolling_history_returns: Some(&rolling_source),
            benchmark_ticker: benchmark_ticker.as_deref(),
            benchmark_betas_rel: bench_betas.as_ref(),
            scenario_text: "",
            narrative: &narrative_owned,
            macro_assumptions: &macro_assumptions_owned,
            citations: &[],
            source_mode: &source_mode_owned,
            language: SupportedLanguage::En,
            cache_key: None,
        })
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Horizon path computation failed: {e}")))?
}

/// One-shot LLM Macro-First Multi-Horizon scenario orchestrator:
/// cache check -> parallel market + FRED + MOF JGB + rolling-H envelopes + overlapped betas
/// -> two-call grounded narrative + structured multi-horizon macro proposal -> deterministic
/// horizon completion, dual plausibility, compounded path pricing, and Conditional Shapley.
pub async fn run_horizon_scenario(
    deps: &ScenarioEngineDeps,
    model: &GeminiService,
    req: &RunHorizonScenarioRequest,
    progress: &dyn ProgressSink,
) -> Result<HorizonPathResponse> {
    let horizons = if req.horizons.is_empty() {
        default_tactical_horizons()
    } else {
        req.horizons.clone()
    };
    if horizons.is_empty() || horizons.len() > nami_math::MAX_HORIZON_CHECKPOINTS {
        return Err(NamiError::Validation(format!(
            "Horizons must contain 1 to {} checkpoints; got {}",
            nami_math::MAX_HORIZON_CHECKPOINTS,
            horizons.len()
        )));
    }
    let mut prev_h = 0.0_f64;
    for (label, w) in &horizons {
        if label.trim().is_empty()
            || !w.is_finite()
            || *w <= prev_h
            || *w > nami_math::MAX_HORIZON_WEEKS
        {
            return Err(NamiError::Validation(format!(
                "Invalid horizon slot ('{label}', {w}): must be strictly increasing in (0, {}]",
                nami_math::MAX_HORIZON_WEEKS
            )));
        }
        prev_h = *w;
    }

    let today = latest_market_date();
    if let Some(req_d) = req.market_date {
        nami_core::calendar::validate_market_date(req_d, today)?;
    }
    let effective_as_of = resolve_effective_market_date(req.market_date.unwrap_or(today), today);
    let is_backdated = effective_as_of < today;
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };

    let benchmark_ticker =
        resolve_benchmark(&req.portfolio, &req.portfolio_key, req.benchmark.as_deref());
    let cache_key = compute_horizon_cache_key(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &horizons,
        req.weight_mode,
        &deps.config,
        req.market_date,
        benchmark_ticker.as_deref(),
        req.language,
    );
    let _flight = deps.single_flight.acquire(&cache_key).await;

    let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
    progress.stage("cache_check", "start");
    if !req.skip_cache {
        if let Some(hit) = deps.warm_cache.get_hot_scenario(&cache_key) {
            if let Ok(mut cached_resp) = serde_json::from_value::<HorizonPathResponse>(hit) {
                cached_resp.cache_key = Some(cache_key.clone());
                progress.cache_hit(true);
                progress.stage("cache_hit", "done");
                return Ok(cached_resp);
            }
        }
        if let Some(hit) = cached_json_or_miss(deps, &cache_key, ttl_hours).await {
            if let Ok(mut cached_resp) = serde_json::from_value::<HorizonPathResponse>(hit.clone())
            {
                deps.warm_cache.put_hot_scenario(cache_key.clone(), hit);
                cached_resp.cache_key = Some(cache_key.clone());
                progress.cache_hit(true);
                progress.stage("cache_hit", "done");
                return Ok(cached_resp);
            }
        }
    }
    progress.cache_hit(false);
    progress.stage("cache_check", "done");

    // 1. Concurrent market + macro curves + full history fetches.
    progress.stage("market", "start");
    let market_tickers = req.portfolio.market_tickers();
    let (prices_res, factors_res, cov_res, regime_prices, fred_curves, jgb_curves, full_curated) = tokio::join!(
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
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            yf_end,
            deps.market.as_ref(),
            shrunk_covariance,
        ),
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
        deps.warm_cache.get_curated_full_factor_returns(),
    );

    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;
    let (cov_1w, shrinkage_delta) = cov_res?;

    let mut factor_universe_desc = factor_prompt_descriptions(None);
    if is_backdated {
        apply_vintage_factor_filter(
            &mut factor_returns,
            &mut factor_history,
            Some(&mut factor_universe_desc),
        );
    }

    let market_context = merge_jgb_macro_context(
        build_market_regime_context(
            effective_as_of,
            Some(&factor_returns),
            Some(&ticker_prices),
            Some(&req.portfolio.holdings),
            regime_prices.as_ref(),
            fred_curves.as_ref(),
        ),
        jgb_curves.as_ref(),
        effective_as_of,
    );
    progress.stage("market", "done");

    // 2. Vintage rolling-H empirical envelopes + overlapped portfolio/benchmark beta prep.
    progress.stage("envelope", "start");
    let rolling_source = full_curated.unwrap_or_else(|| factor_returns.clone());
    let mut envelopes_by_label: IndexMap<String, Vec<RollingEnvelopeRow>> = IndexMap::new();
    for (label, weeks) in &horizons {
        let rows = compute_rolling_horizon_envelope(&rolling_source, *weeks, Some(effective_as_of));
        if !rows.is_empty() {
            envelopes_by_label.insert(label.clone(), rows);
        }
    }
    progress.stage("envelope", "done");

    let prep_portfolio = req.portfolio.clone();
    let prep_config = deps.config.clone();
    let prep_market = Arc::clone(&deps.market);
    let prep_fr = factor_returns.clone();
    let prep_hist = factor_history.clone();
    let betas_handle: AbortOnDrop<Result<FittedBookModel>> =
        AbortOnDrop::new(tokio::spawn(async move {
            let local_returns = ticker_prices.pct_change_weekly();
            let t_returns =
                convert_weekly_returns_to_usd(&local_returns, prep_market.as_ref(), yf_end).await?;
            tokio::task::spawn_blocking(move || {
                let model = fit_book_model_in_relative_basis(
                    &prep_portfolio,
                    &prep_config,
                    &prep_fr,
                    &t_returns,
                )?;
                if let Some(ref hist) = prep_hist {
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
            .map_err(|e| NamiError::Internal(format!("Horizon beta prep failed: {e}")))?
        }));

    // 3. Two-step grounded narrative + multi-horizon macro anchor proposal.
    progress.stage("narrative", "start");
    let allowed_factors: IndexMap<String, usize> = cov_1w
        .factors
        .iter()
        .enumerate()
        .map(|(i, f)| (f.clone(), i))
        .collect();
    let propose_req = ProposeHorizonShocksRequest {
        scenario_text: &req.scenario_text,
        portfolio: &req.portfolio,
        horizons: &horizons,
        factor_universe_descriptions: &factor_universe_desc,
        rolling_envelopes: &envelopes_by_label,
        is_backdated,
        as_of_date: effective_as_of,
        market_context: market_context.as_ref(),
        language: req.language.as_str(),
    };
    let betas_handle = betas_handle.stop_if_failed("Horizon beta").await?;
    let (proposal, citations) = model
        .propose_horizon_shocks_with_retry(
            &propose_req,
            |out| {
                validate_horizon_proposal(
                    out,
                    &horizons,
                    &envelopes_by_label,
                    &req.portfolio,
                    &allowed_factors,
                )
            },
            1,
        )
        .await?;
    progress.stage("narrative", "done");

    // 4. Join betas + fit benchmark + compute full multi-horizon trajectory.
    progress.stage("betas", "start");
    let model = betas_handle
        .join()
        .await
        .map_err(|e| NamiError::Internal(format!("Horizon beta join failed: {e}")))??;
    let bench_betas = fit_benchmark_betas_for_horizon(
        deps,
        benchmark_ticker.as_deref(),
        effective_as_of,
        is_backdated,
        yf_end,
        &factor_returns,
        &model.basis,
    )
    .await;
    progress.stage("betas", "done");

    progress.stage("attribution", "start");
    let checkpoint_inputs: Vec<HorizonCheckpointInput> = proposal
        .checkpoints
        .iter()
        .zip(horizons.iter())
        .map(|(cp, (exp_label, exp_weeks))| {
            let macro_anchors: IndexMap<String, f64> = cp
                .macro_anchors
                .iter()
                .filter(|fs| allowed_factors.contains_key(&fs.factor))
                .map(|fs| (fs.factor.clone(), fs.shock))
                .collect();
            let overrides: IndexMap<String, f64> = cp
                .overrides
                .iter()
                .filter(|fs| allowed_factors.contains_key(&fs.factor))
                .map(|fs| (fs.factor.clone(), fs.shock))
                .collect();
            let periphery_shocks: IndexMap<String, f64> = cp
                .periphery_shocks
                .iter()
                .filter(|ps| {
                    ps.ticker != CASH_TICKER && req.portfolio.holdings.contains_key(&ps.ticker)
                })
                .map(|ps| (ps.ticker.clone(), ps.shock))
                .collect();
            HorizonCheckpointInput {
                label: exp_label.clone(),
                horizon_weeks: *exp_weeks,
                macro_anchors,
                overrides,
                periphery_shocks,
                narrative_note: Some(cp.narrative_note.clone()),
            }
        })
        .collect();

    let portfolio_owned = req.portfolio.clone();
    let portfolio_key_owned = req.portfolio_key.clone();
    let scenario_text_owned = req.scenario_text.clone();
    let narrative_owned = proposal.narrative.clone();
    let macro_assumptions_owned = proposal.macro_assumptions.clone();
    let citations_owned = citations.clone();
    let language = req.language;
    let weight_mode = req.weight_mode;
    let cache_key_owned = cache_key.clone();

    let response = tokio::task::spawn_blocking(move || {
        compute_horizon_path(&HorizonPathComputeInput {
            portfolio: &portfolio_owned,
            portfolio_key: &portfolio_key_owned,
            as_of: effective_as_of,
            checkpoints: &checkpoint_inputs,
            weight_mode,
            betas_rel: &model.betas_rel,
            basis: &model.basis,
            cov_1w: &cov_1w,
            shrinkage_delta,
            factor_history_abs: factor_history.as_ref(),
            residuals: Some(&model.residuals),
            stats: &model.stats,
            rolling_history_returns: Some(&rolling_source),
            benchmark_ticker: benchmark_ticker.as_deref(),
            benchmark_betas_rel: bench_betas.as_ref(),
            scenario_text: &scenario_text_owned,
            narrative: &narrative_owned,
            macro_assumptions: &macro_assumptions_owned,
            citations: &citations_owned,
            source_mode: "llm",
            language,
            cache_key: Some(cache_key_owned),
        })
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Horizon attribution failed: {e}")))??;
    progress.stage("attribution", "done");

    if let Ok(val) = serde_json::to_value(&response) {
        deps.warm_cache
            .put_hot_scenario(cache_key.clone(), val.clone());
        if let Err(err) = deps.scenario_cache.put_json(&cache_key, &val).await {
            tracing::warn!(
                cache_key = %cache_key,
                error = %err,
                "Failed to persist horizon scenario cache entry"
            );
        }
    }

    Ok(response)
}
