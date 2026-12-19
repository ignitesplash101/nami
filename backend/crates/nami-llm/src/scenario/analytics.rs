use super::*;

/// LLM-free pre-scenario book profile: portfolio factor exposures (absolute-unit equivalent
/// of the relative-basis ridge model, so `E . s_abs == E_rel . s_rel` identically), per-name
/// fit quality sorted descending by `|weight|`, and weekly ±1σ empirical idio vol.
pub async fn compute_book_profile(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
) -> Result<BookProfileResponse> {
    compute_book_profile_as_of(deps, portfolio, None).await
}

pub async fn compute_book_profile_as_of(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    as_of_date: Option<NaiveDate>,
) -> Result<BookProfileResponse> {
    let (model, as_of) = book_betas_as_of(deps, portfolio, as_of_date).await?;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);
    let rel_exposures = model.betas_rel.portfolio_exposures(&portfolio.holdings);
    let factor_exposures = model.basis.exposures_to_absolute(&rel_exposures);
    let (idio_band_weekly, _, _) = portfolio_idio_band_empirical(
        Some(&model.residuals),
        &model.stats,
        &portfolio.holdings,
        1.0,
        MIN_REGRESSION_WEEKS,
    );

    let mut sorted_holdings: Vec<(&String, f64)> =
        portfolio.holdings.iter().map(|(t, &w)| (t, w)).collect();
    sorted_holdings.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));

    let per_name: Vec<BookProfileNameFit> = sorted_holdings
        .into_iter()
        .map(|(ticker, weight)| {
            let s = model.stats.get(ticker);
            BookProfileNameFit {
                ticker: ticker.clone(),
                weight,
                r2: s.map(|v| v.r2),
                r2_adj: s.and_then(|v| v.r2_adj),
                n_obs: s.map(|v| v.n_obs),
                idio_vol_weekly: s.map(|v| v.idio_vol_weekly),
            }
        })
        .collect();

    let run_manifest = build_engine_run_manifest(
        as_of_date,
        &as_of,
        None,
        "USD",
        None,
        curated_as_of,
        &portfolio.holdings,
    );

    Ok(BookProfileResponse {
        portfolio_name: portfolio.name.clone(),
        as_of,
        factor_exposures,
        per_name,
        idio_band_weekly,
        n_factors: model.betas_rel.factors.len(),
        run_manifest: Some(run_manifest),
    })
}

/// LLM-free all-events replay: pushes every registry event's realized factor
/// returns through the portfolio's relative-basis betas, sorted worst-first.
pub async fn compute_events_replay(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
) -> Result<EventsReplayResponse> {
    compute_events_replay_as_of(deps, portfolio, None).await
}

pub async fn compute_events_replay_as_of(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    as_of_date: Option<NaiveDate>,
) -> Result<EventsReplayResponse> {
    let live_as_of = latest_market_date();
    let effective_cutoff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            Some(resolve_effective_market_date(d, live_as_of))
        }
        None => None,
    };
    let (model_res, matrix_res) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
    );
    let (model, as_of) = model_res?;
    let matrix = matrix_res?;
    let events = load_events()?;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);

    let mut per_event = Vec::with_capacity(matrix.event_ids.len());
    for (idx, event_id) in matrix.event_ids.iter().enumerate() {
        let event = events.get(event_id).ok_or_else(|| {
            NamiError::Internal(format!("Event '{event_id}' missing from registry"))
        })?;
        // Point-in-time discipline: exclude events that ended after the requested historical date.
        if let Some(cutoff) = effective_cutoff {
            if event.end_date > cutoff {
                continue;
            }
        }
        let row_map = matrix.row_map(idx);
        let (replay_pnl, covered) =
            analog_replay_pnl_in_basis(portfolio, &model.betas_rel, &model.basis, &row_map);
        per_event.push(EventsReplayRow {
            event_id: event.id.clone(),
            name: event.name.clone(),
            start_date: event.start_date.format("%Y-%m-%d").to_string(),
            end_date: event.end_date.format("%Y-%m-%d").to_string(),
            window_calendar_days: (event.end_date - event.start_date).num_days(),
            tags: event.tags.clone(),
            replay_pnl,
            n_factors_covered: covered,
        });
    }
    per_event.sort_by(|a, b| a.replay_pnl.total_cmp(&b.replay_pnl));

    let run_manifest = build_engine_run_manifest(
        as_of_date,
        &as_of,
        None,
        "USD",
        events_version().ok().map(str::to_string),
        curated_as_of,
        &portfolio.holdings,
    );

    Ok(EventsReplayResponse {
        portfolio_name: portfolio.name.clone(),
        as_of,
        n_factors: model.betas_rel.factors.len(),
        per_event,
        run_manifest: Some(run_manifest),
    })
}

/// Zero-LLM coherent scenario completion + Mahalanobis / Student-t(5) plausibility score.
/// Supports optional point-in-time `as_of_date` so backdated coherence checks use vintage
/// covariance and vintage betas with zero look-ahead leakage.
pub async fn compute_shock_completion(
    deps: &ScenarioEngineDeps,
    anchors: &IndexMap<String, f64>,
    horizon_weeks: f64,
    exposures: Option<&IndexMap<String, f64>>,
    portfolio: Option<&Portfolio>,
    as_of_date: Option<NaiveDate>,
) -> Result<ShockCompletionResponse> {
    let live_as_of = latest_market_date();
    let end_exclusive = match as_of_date.filter(|&d| d < live_as_of) {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            Some(checked_next_day(d)?)
        }
        None => None,
    };

    // On backdated vintages where pre-launch canonical factors (e.g. XLC before 2019)
    // were excluded from the vintage covariance matrix, drop those valid-but-unlaunched
    // keys while preserving unknown/typo keys so `complete_and_score_shocks` still fails closed.
    let filter_vintage_anchors =
        |cov: &nami_core::matrix::CovarianceMatrix| -> IndexMap<String, f64> {
            if end_exclusive.is_none() {
                return anchors.clone();
            }
            anchors
                .iter()
                .filter(|(k, _)| cov.index_of(k).is_some() || factor_by_name(k).is_none())
                .map(|(k, &v)| (k.clone(), v))
                .collect()
        };

    if exposures.is_none() {
        if let Some(book) = portfolio {
            let (cov_res, model_res) = tokio::join!(
                deps.warm_cache.get_factor_covariance_for_vintage(
                    deps.config.beta_lookback_weeks,
                    end_exclusive,
                    deps.market.as_ref(),
                    shrunk_covariance,
                ),
                book_betas_as_of(deps, book, as_of_date),
            );
            let (cov, delta) = cov_res?;
            let (model, _as_of) = model_res?;
            let rel_exp = model.betas_rel.portfolio_exposures(&book.holdings);
            let resolved_exposures = model.basis.exposures_to_absolute(&rel_exp);
            let vintage_anchors = filter_vintage_anchors(&cov);
            return complete_and_score_shocks(
                &vintage_anchors,
                &cov,
                delta,
                horizon_weeks,
                Some(&resolved_exposures),
            );
        }
    }

    let (cov, delta) = deps
        .warm_cache
        .get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            end_exclusive,
            deps.market.as_ref(),
            shrunk_covariance,
        )
        .await?;
    let vintage_anchors = filter_vintage_anchors(&cov);
    complete_and_score_shocks(&vintage_anchors, &cov, delta, horizon_weeks, exposures)
}

pub(super) struct MacroTemplate {
    pub(super) shocks: IndexMap<String, f64>,
    pub(super) analog_ids: Vec<String>,
    pub(super) summary: Option<String>,
}

pub(super) fn extract_macro_template(cached_payload: &Value) -> Option<MacroTemplate> {
    let mut shocks = IndexMap::new();

    if let Some(raw_shocks) = cached_payload
        .get("factor_shocks")
        .and_then(Value::as_array)
    {
        for item in raw_shocks {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(factor) = obj.get("factor").and_then(Value::as_str) else {
                continue;
            };
            let Some(val) = obj.get("shock").and_then(Value::as_f64) else {
                continue;
            };
            if val.is_finite() && val.abs() > 1e-12 {
                shocks.insert(factor.to_string(), val);
            }
        }
    }
    if shocks.is_empty() {
        return None;
    }

    let mut analog_ids: Vec<String> = cached_payload
        .get("selected_event_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    if analog_ids.is_empty() {
        if let Some(arr) = cached_payload
            .get("analogs_selected")
            .and_then(Value::as_array)
        {
            analog_ids = arr
                .iter()
                .filter_map(|a| a.get("event_id").and_then(Value::as_str))
                .map(ToString::to_string)
                .collect();
        }
    }

    let summary = cached_payload
        .get("narrative")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.chars()
                .take(STRESS_PACK_SUMMARY_MAX_CHARS)
                .collect::<String>()
                .trim()
                .to_string()
        });

    Some(MacroTemplate {
        shocks,
        analog_ids,
        summary,
    })
}

pub(super) async fn lookup_cached_sample_market_shocks(
    deps: &ScenarioEngineDeps,
    scenario_text: &str,
    effective_as_of: NaiveDate,
    samples: &IndexMap<String, Portfolio>,
) -> Option<MacroTemplate> {
    let mut candidate_keys = Vec::with_capacity(samples.len());
    for (sample_key, sample_book) in samples {
        if let Ok(ck) = compute_scenario_cache_key_for_effective_date(
            scenario_text,
            sample_key,
            &sample_book.holdings,
            &deps.config,
            effective_as_of,
            None,
            None,
            SupportedLanguage::En,
        ) {
            candidate_keys.push(ck);
        }
    }

    // Pass 1: sub-millisecond in-process hot LRU across all sample books.
    for ck in &candidate_keys {
        if let Some(hit) = deps.warm_cache.get_hot_scenario(ck) {
            if let Some(template) = extract_macro_template(&hit) {
                return Some(template);
            }
        }
    }

    // Pass 2: persistent scenario cache (msci_world checked first).
    let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
    for ck in &candidate_keys {
        if let Some(hit) = cached_json_or_miss(deps, ck, ttl_hours).await {
            if let Some(template) = extract_macro_template(&hit) {
                return Some(template);
            }
        }
    }

    None
}

pub(super) async fn collect_stress_pack_specs(
    deps: &ScenarioEngineDeps,
    matrix: &EventReturnsMatrix,
    events: &IndexMap<String, HistoricalEvent>,
    samples: &IndexMap<String, Portfolio>,
    live_as_of: NaiveDate,
) -> Vec<StressScenarioSpec> {
    let concurrency = STRESS_PACK_MAX_CONCURRENT_LOOKUPS
        .min(SAMPLE_SCENARIOS.len())
        .max(1);
    let sem = Arc::new(Semaphore::new(concurrency));
    let indexed_specs: Vec<(usize, StressScenarioSpec)> =
        join_all(SAMPLE_SCENARIOS.iter().enumerate().map(|(idx, sc)| {
            let sem = Arc::clone(&sem);
            async move {
                let _permit = sem.acquire_owned().await.ok();
                let spec =
                    match lookup_cached_sample_market_shocks(deps, sc.text, live_as_of, samples)
                        .await
                    {
                        Some(template) => StressScenarioSpec {
                            key: sc.key.to_string(),
                            name: sc.name.to_string(),
                            text: sc.text.to_string(),
                            source: "cached_macro_shocks".to_string(),
                            shocks: template.shocks,
                            analog_ids: template.analog_ids,
                            narrative_summary: template.summary,
                        },
                        None => {
                            let raw_tags = scenario_fallback_tags(sc.key);
                            let tags: &[&str] = if raw_tags.is_empty() {
                                &["volatility"]
                            } else {
                                raw_tags
                            };
                            let preferred_ids = scenario_fallback_events(sc.key);
                            let (emp_shocks, matched_ids) =
                                empirical_shocks_for_tags(matrix, events, tags, preferred_ids);
                            StressScenarioSpec {
                                key: sc.key.to_string(),
                                name: sc.name.to_string(),
                                text: sc.text.to_string(),
                                source: "historical_median".to_string(),
                                shocks: emp_shocks,
                                analog_ids: matched_ids,
                                narrative_summary: None,
                            }
                        }
                    };
                (idx, spec)
            }
        }))
        .await;

    let mut ordered = indexed_specs;
    ordered.sort_by_key(|(idx, _)| *idx);
    ordered.into_iter().map(|(_, s)| s).collect()
}

/// Zero-LLM 9-scenario Stress Pack for any portfolio (sample or custom).
///
/// Concurrently fetches portfolio betas, the full historical event matrix, and
/// optional benchmark betas; reuses today's cached macro shocks across the 4
/// sample books (stripping periphery shocks and truncating narratives to 240
/// chars), falling back transparently to empirical historical-analog medians.
pub async fn compute_stress_pack(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    benchmark: Option<&str>,
) -> Result<StressPackResponse> {
    compute_stress_pack_as_of(deps, portfolio, benchmark, None).await
}

pub async fn compute_stress_pack_as_of(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    benchmark: Option<&str>,
    as_of_date: Option<NaiveDate>,
) -> Result<StressPackResponse> {
    let benchmark_ticker = resolve_benchmark(portfolio, "custom", benchmark);
    let live_as_of = latest_market_date();
    let effective_date = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let is_backdated = effective_date < live_as_of;

    let (model_res, matrix_res, bench_betas) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
        async {
            let bt = benchmark_ticker.as_deref()?;
            if !is_backdated {
                if let Some(cached) = deps.warm_cache.get_cached_benchmark_betas(
                    bt,
                    live_as_of,
                    deps.config.beta_lookback_weeks,
                    deps.config.ridge_alpha,
                ) {
                    return Some(cached);
                }
            }
            let mut h = IndexMap::new();
            h.insert(bt.to_string(), 1.0);
            let Ok(bench_portfolio) = Portfolio::new(bt, format!("Benchmark {bt}"), h, None) else {
                return None;
            };
            match book_betas_as_of(deps, &bench_portfolio, as_of_date).await {
                Ok((b_model, _as_of)) => {
                    if !is_backdated {
                        deps.warm_cache.remember_benchmark_betas(
                            bt,
                            live_as_of,
                            deps.config.beta_lookback_weeks,
                            deps.config.ridge_alpha,
                            b_model.betas_rel.clone(),
                        );
                    }
                    Some(b_model.betas_rel)
                }
                Err(err) => {
                    tracing::warn!("Stress-pack benchmark betas unavailable for {bt}: {err}");
                    None
                }
            }
        },
    );

    let (model, as_of) = model_res?;
    let matrix = matrix_res?;
    let events = load_events()?;
    let samples = sample_portfolios()?;
    let specs = collect_stress_pack_specs(deps, &matrix, events, samples, effective_date).await;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);

    let mut resp = score_stress_pack_in_basis(
        portfolio,
        &model.betas_rel,
        Some(&model.basis),
        &specs,
        &as_of,
        benchmark_ticker.as_deref(),
        bench_betas.as_ref(),
    );
    resp.run_manifest = Some(build_engine_run_manifest(
        as_of_date,
        &as_of,
        None,
        "USD",
        events_version().ok().map(str::to_string),
        curated_as_of,
        &portfolio.holdings,
    ));
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Phase 63: Factor-Risk & Stress-Aware Portfolio Optimizer (Zero-LLM)
// ---------------------------------------------------------------------------

/// Input parameters for [`optimize_portfolio`].
#[derive(Debug, Clone)]
pub struct OptimizePortfolioEngineRequest {
    pub portfolio: Portfolio,
    pub portfolio_key: String,
    pub benchmark: Option<String>,
    pub portfolio_nav: Option<f64>,
    pub as_of_date: Option<NaiveDate>,
    pub goal: OptimizationGoal,
    pub book_mode: OptimizationBookMode,
    pub candidate_tickers: Vec<String>,
    pub max_weight: Option<f64>,
    pub min_weight: Option<f64>,
    pub max_gross_exposure: Option<f64>,
    pub max_turnover: Option<f64>,
    pub min_position_weight: f64,
    pub transaction_cost_bps: f64,
    pub risk_aversion: Option<f64>,
    pub factor_bounds: IndexMap<String, OptimizerBound>,
    pub ticker_bounds: IndexMap<String, OptimizerBound>,
    pub locked_tickers: Vec<String>,
    pub excluded_tickers: Vec<String>,
    pub max_stress_loss: Option<f64>,
    pub stress_scenario_keys: Vec<String>,
    pub custom_stress_shocks: Option<IndexMap<String, f64>>,
    pub views: Vec<OptimizerView>,
    pub include_frontier: bool,
}

/// Zero-LLM enhanced risk analytics: Euler MCTR/CCTR, risk-vs-capital scatter, clustered
/// asset correlation matrix, historical/Student-t5 VaR & Expected Shortfall, concentration,
/// and cross-account overlap detection.
#[allow(clippy::too_many_arguments)]
pub async fn compute_book_risk_analytics(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    reporting_currency: &str,
    as_of_date: Option<NaiveDate>,
    valuation: Option<&PortfolioValuationResponse>,
    var_horizon_weeks: f64,
) -> Result<RiskAnalyticsResponse> {
    let live_as_of = latest_market_date();
    let eff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let yf_end = Some(checked_next_day(eff)?);

    let (model_res, cov_res, fr_res) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            yf_end,
            deps.market.as_ref(),
            shrunk_covariance,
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
    );
    let (model, as_of) = model_res?;
    let (cov_1w, _delta) = cov_res?;
    let factor_returns_opt = fr_res.ok().map(|(fr, hist)| hist.unwrap_or(fr));
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);

    let scope_label = portfolio.name.clone();
    let rep_ccy = reporting_currency.to_string();
    let holdings = portfolio.holdings.clone();
    let val_owned = valuation.cloned();
    let as_of_for_manifest = as_of.clone();

    let mut resp = tokio::task::spawn_blocking(move || {
        compute_risk_analytics(&RiskAnalyticsInput {
            scope_label: &scope_label,
            reporting_currency: &rep_ccy,
            as_of_date: &as_of,
            holdings: &holdings,
            betas_rel: &model.betas_rel,
            basis: &model.basis,
            cov_1w_abs: &cov_1w,
            stats: &model.stats,
            factor_returns_weekly: factor_returns_opt.as_ref(),
            valuation: val_owned.as_ref(),
            var_horizon_weeks,
        })
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Risk analytics task failed: {e}")))??;
    resp.run_manifest = Some(build_engine_run_manifest(
        as_of_date,
        &as_of_for_manifest,
        valuation.and_then(|v| v.run_manifest.as_ref()),
        reporting_currency,
        None,
        curated_as_of,
        &portfolio.holdings,
    ));
    Ok(resp)
}

/// Evaluated deterministic factor-shock outcome for interactive branching / replay (Phase 73).
/// Reuses the exact `ridge-rel-v4` factor regression + `portfolio_pnl_direct_relative` /
/// `portfolio_pnl_completed` engine with zero second pricing model.
#[derive(Debug, Clone)]
pub struct EvaluatedShockOutcome {
    pub pnl: nami_core::schemas::PortfolioPnL,
    pub completed_shocks: IndexMap<String, f64>,
    pub factor_date: String,
    pub ticker_betas_rel: IndexMap<String, IndexMap<String, f64>>,
    pub shrinkage_delta: f64,
}

/// Evaluate an explicit native-unit factor-shock vector (either keeping unspecified shocks fixed
/// via `portfolio_pnl_direct_relative`, or completing unspecified shocks conditionally via
/// `portfolio_pnl_completed`) on a pinned portfolio at `as_of_date`.
#[allow(clippy::too_many_arguments)]
pub async fn evaluate_shocks_for_portfolio(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    explicit_shocks: &IndexMap<String, f64>,
    periphery_shocks: Option<&IndexMap<String, f64>>,
    complete_unspecified: bool,
    horizon_weeks: f64,
    as_of_date: Option<NaiveDate>,
) -> Result<EvaluatedShockOutcome> {
    let live_as_of = latest_market_date();
    let eff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let yf_end_date = checked_next_day(eff)?;
    let yf_end = Some(yf_end_date);
    let is_backdated = eff < live_as_of;
    let (model_res, cov_res, fr_res) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            if is_backdated { yf_end } else { None },
            deps.market.as_ref(),
            shrunk_covariance,
        ),
        async {
            if is_backdated {
                deps.warm_cache
                    .get_vintage_factor_returns_with_history(
                        deps.config.beta_lookback_weeks,
                        yf_end_date,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_factor_returns_with_history_for_date(
                        deps.config.beta_lookback_weeks,
                        eff,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
    );
    let (model, factor_date) = model_res?;
    let (cov_1w, shrinkage_delta) = match cov_res {
        Ok((c, d)) => (Some(c), d),
        Err(_) => (None, 0.0),
    };
    let factor_returns_opt = fr_res.ok().map(|(fr, hist)| hist.unwrap_or(fr));

    let completed = if complete_unspecified {
        let Some(ref cov) = cov_1w else {
            return Err(NamiError::Unavailable(
                "Factor covariance unavailable for conditional shock completion.".to_string(),
            ));
        };
        nami_math::shocks::portfolio_pnl_completed(
            portfolio,
            &model.betas_rel,
            &model.basis,
            explicit_shocks,
            periphery_shocks,
            factor_returns_opt.as_ref(),
            cov,
            shrinkage_delta,
            horizon_weeks.max(1.0),
        )?
    } else {
        nami_math::shocks::portfolio_pnl_direct_relative(
            portfolio,
            &model.betas_rel,
            &model.basis,
            explicit_shocks,
            periphery_shocks,
            factor_returns_opt.as_ref(),
            cov_1w.as_ref(),
            shrinkage_delta,
            horizon_weeks.max(1.0),
        )?
    };

    let mut ticker_betas_rel = IndexMap::new();
    for (ti, tk) in model.betas_rel.tickers.iter().enumerate() {
        let mut row = IndexMap::new();
        for (fi, fac) in model.betas_rel.factors.iter().enumerate() {
            let b = model.betas_rel.rows[ti][fi];
            if b.abs() > 1e-6 {
                row.insert(fac.clone(), b);
            }
        }
        ticker_betas_rel.insert(tk.clone(), row);
    }

    Ok(EvaluatedShockOutcome {
        pnl: completed.pnl,
        completed_shocks: completed
            .completion
            .map(|c| c.completed_shocks)
            .unwrap_or_else(|| explicit_shocks.clone()),
        factor_date,
        ticker_betas_rel,
        shrinkage_delta,
    })
}

/// Exact two-factor sensitivity grid evaluation: fits `book_betas_as_of` ONCE and reprices
/// EVERY `(x_val, y_val)` cell in memory via `portfolio_pnl_direct_relative` (zero network
/// calls inside the grid loop, bounded <= 7×7 = 49 cells).
#[allow(clippy::too_many_arguments)]
pub async fn evaluate_two_factor_grid_for_portfolio(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    base_shocks: &IndexMap<String, f64>,
    periphery_shocks: Option<&IndexMap<String, f64>>,
    x_factor: &str,
    x_values_native: &[f64],
    y_factor: &str,
    y_values_native: &[f64],
    horizon_weeks: f64,
    as_of_date: Option<NaiveDate>,
) -> Result<(
    String,
    Vec<(usize, usize, nami_core::schemas::PortfolioPnL)>,
)> {
    if x_values_native.is_empty()
        || y_values_native.is_empty()
        || x_values_native.len() > 7
        || y_values_native.len() > 7
    {
        return Err(NamiError::Validation(
            "Sensitivity heatmap axes must each have between 1 and 7 steps (max 7x7 = 49 cells)."
                .to_string(),
        ));
    }
    let (model, factor_date) = book_betas_as_of(deps, portfolio, as_of_date).await?;
    let mut results = Vec::with_capacity(x_values_native.len() * y_values_native.len());
    for (ri, &yv) in y_values_native.iter().enumerate() {
        for (ci, &xv) in x_values_native.iter().enumerate() {
            let mut shocks = base_shocks.clone();
            shocks.insert(x_factor.to_string(), xv);
            shocks.insert(y_factor.to_string(), yv);
            let res = nami_math::shocks::portfolio_pnl_direct_relative(
                portfolio,
                &model.betas_rel,
                &model.basis,
                &shocks,
                periphery_shocks,
                None,
                None,
                0.0,
                horizon_weeks.max(1.0),
            )?;
            results.push((ri, ci, res.pnl));
        }
    }
    Ok((factor_date, results))
}

/// Zero-LLM closed-form minimum-Mahalanobis reverse stress test.
#[allow(clippy::too_many_arguments)]
pub async fn compute_book_reverse_stress(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    reporting_currency: &str,
    nav_reporting: Option<f64>,
    liquid_assets_reporting: Option<f64>,
    target_loss_pct: Option<f64>,
    target_loss_reporting: Option<f64>,
    horizon_weeks: f64,
    allowed_factors: &[String],
    as_of_date: Option<NaiveDate>,
) -> Result<ReverseStressResponse> {
    let live_as_of = latest_market_date();
    let eff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let yf_end = Some(checked_next_day(eff)?);

    let (model_res, cov_res) = tokio::join!(
        book_betas_as_of(deps, portfolio, as_of_date),
        deps.warm_cache.get_factor_covariance_for_vintage(
            deps.config.beta_lookback_weeks,
            yf_end,
            deps.market.as_ref(),
            shrunk_covariance,
        ),
    );
    let (model, as_of) = model_res?;
    let (cov_1w, _delta) = cov_res?;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);
    let rel_exp = model.betas_rel.portfolio_exposures(&portfolio.holdings);
    let abs_exp = model.basis.exposures_to_absolute(&rel_exp);

    let mut resp = compute_reverse_stress(
        &portfolio.name,
        reporting_currency,
        nav_reporting,
        liquid_assets_reporting,
        &abs_exp,
        &cov_1w,
        target_loss_pct,
        target_loss_reporting,
        horizon_weeks,
        allowed_factors,
    )?;
    resp.run_manifest = Some(build_engine_run_manifest(
        as_of_date,
        &as_of,
        None,
        reporting_currency,
        None,
        curated_as_of,
        &portfolio.holdings,
    ));
    Ok(resp)
}

/// Zero-LLM factor-risk & stress-aware portfolio optimizer orchestrator.
///
/// Concurrently fits `ridge-rel-v4` betas on the union of current holdings and
/// candidate hedge sleeves, loads the Ledoit–Wolf factor covariance + 9 Stress Pack
/// scenarios + optional benchmark betas, and runs [`optimize_portfolio_math_extended`]
/// off the async runtime via `spawn_blocking`.
pub async fn optimize_portfolio(
    deps: &ScenarioEngineDeps,
    req: &OptimizePortfolioEngineRequest,
    progress: &dyn ProgressSink,
) -> Result<PortfolioOptimizeResponse> {
    optimize_portfolio_extended(deps, req, &[], None, progress).await
}

pub async fn optimize_portfolio_extended(
    deps: &ScenarioEngineDeps,
    req: &OptimizePortfolioEngineRequest,
    extra_group_bounds: &[GroupWeightBound],
    executable_input: Option<ExecutablePlanInput>,
    progress: &dyn ProgressSink,
) -> Result<PortfolioOptimizeResponse> {
    let live_as_of = latest_market_date();
    let effective_as_of = match req.as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let is_backdated = effective_as_of < live_as_of;
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };
    let benchmark_ticker =
        resolve_benchmark(&req.portfolio, &req.portfolio_key, req.benchmark.as_deref());

    // Build deduplicated ordered universe: starting holdings + candidate hedges.
    let mut universe_tickers: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut current_holdings: IndexMap<String, f64> = IndexMap::new();
    for (ticker, &w) in &req.portfolio.holdings {
        let up = ticker.trim().to_ascii_uppercase();
        if seen.insert(up.clone()) {
            universe_tickers.push(up.clone());
        }
        *current_holdings.entry(up).or_insert(0.0) += w;
    }

    let mut candidate_set: HashSet<String> = HashSet::new();
    for raw in &req.candidate_tickers {
        let up = raw.trim().to_ascii_uppercase();
        if nami_core::portfolio::validate_ticker_symbol(&up).is_err() {
            return Err(NamiError::Validation(format!(
                "Invalid candidate ticker '{raw}'."
            )));
        }
        if seen.insert(up.clone()) {
            universe_tickers.push(up.clone());
            candidate_set.insert(up);
        }
    }

    if universe_tickers.len() > MAX_PORTFOLIO_POSITIONS {
        return Err(NamiError::Validation(format!(
            "Combined holdings + candidates ({}) exceeds maximum of {MAX_PORTFOLIO_POSITIONS} positions.",
            universe_tickers.len()
        )));
    }

    let fit_portfolio = build_universe_fitting_portfolio(
        &req.portfolio.name,
        &universe_tickers,
        benchmark_ticker.clone(),
    )?;

    let bench_in_universe = benchmark_ticker
        .as_deref()
        .is_some_and(|bt| universe_tickers.iter().any(|t| t.eq_ignore_ascii_case(bt)));

    progress.stage("market", "start");
    let (model_res, cov_res, matrix_res, bench_res) = tokio::join!(
        book_betas_as_of(deps, &fit_portfolio, req.as_of_date),
        async {
            let (cov, _delta) = deps
                .warm_cache
                .get_factor_covariance_for_vintage(
                    deps.config.beta_lookback_weeks,
                    yf_end,
                    deps.market.as_ref(),
                    shrunk_covariance,
                )
                .await?;
            Ok::<_, NamiError>(cov)
        },
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
        async {
            if bench_in_universe {
                return None;
            }
            let bt = benchmark_ticker.as_deref()?;
            if !is_backdated {
                if let Some(cached) = deps.warm_cache.get_cached_benchmark_betas(
                    bt,
                    live_as_of,
                    deps.config.beta_lookback_weeks,
                    deps.config.ridge_alpha,
                ) {
                    return Some((cached, None));
                }
            }
            let mut h = IndexMap::new();
            h.insert(bt.to_string(), 1.0);
            let Ok(bench_portfolio) = Portfolio::new(bt, format!("Benchmark {bt}"), h, None) else {
                return None;
            };
            match book_betas_as_of(deps, &bench_portfolio, req.as_of_date).await {
                Ok((b_model, _)) => {
                    if !is_backdated {
                        deps.warm_cache.remember_benchmark_betas(
                            bt,
                            live_as_of,
                            deps.config.beta_lookback_weeks,
                            deps.config.ridge_alpha,
                            b_model.betas_rel.clone(),
                        );
                    }
                    let idio = b_model.stats.get(bt).map(|s| s.idio_vol_weekly);
                    Some((b_model.betas_rel, idio))
                }
                Err(err) => {
                    tracing::warn!("Optimizer benchmark betas unavailable for {bt}: {err}");
                    None
                }
            }
        },
    );
    progress.stage("market", "done");

    let (model, as_of) = model_res?;
    let cov_1w_abs = cov_res?;
    let matrix = matrix_res?;

    progress.stage("stress_pack", "start");
    let events = load_events()?;
    let samples = sample_portfolios()?;
    let specs = collect_stress_pack_specs(deps, &matrix, events, samples, effective_as_of).await;
    let curated_as_of = deps
        .warm_cache
        .curated_factor_status()
        .await
        .and_then(|s| s.as_of_date);
    let mut scenarios = scenario_inputs_from_stress_pack(&specs, &req.stress_scenario_keys);
    if let Some(ref custom_shocks) = req.custom_stress_shocks {
        if !custom_shocks.is_empty() {
            let mut cleaned = IndexMap::new();
            for (k, &v) in custom_shocks {
                if v.is_finite() {
                    cleaned.insert(k.trim().to_ascii_uppercase(), v);
                }
            }
            if !cleaned.is_empty() {
                scenarios.push(OptimizerScenarioInput {
                    key: "custom_stress".to_string(),
                    name: "Custom stress shock".to_string(),
                    shocks_abs: cleaned,
                    is_custom: true,
                    include_in_objective: true,
                    include_in_comparison: true,
                });
            }
        }
    }
    progress.stage("stress_pack", "done");

    progress.stage("optimize", "start");
    let portfolio_name = req.portfolio.name.clone();
    let goal = req.goal;
    let book_mode = req.book_mode;
    let max_weight = req.max_weight;
    let min_weight = req.min_weight;
    let max_gross_exposure = req.max_gross_exposure;
    let max_turnover = req.max_turnover;
    let min_position_weight = req.min_position_weight;
    let transaction_cost_bps = req.transaction_cost_bps;
    let risk_aversion = req.risk_aversion;
    let factor_bounds = req.factor_bounds.clone();
    let ticker_bounds = req.ticker_bounds.clone();
    let locked_tickers = req.locked_tickers.clone();
    let excluded_tickers = req.excluded_tickers.clone();
    let max_stress_loss = req.max_stress_loss;
    let views = req.views.clone();
    let include_frontier = req.include_frontier;
    let portfolio_nav = req.portfolio_nav;
    let extra_bounds_owned = extra_group_bounds.to_vec();

    let as_of_for_manifest = as_of.clone();
    let holdings_for_manifest = current_holdings.clone();
    let mut response = tokio::task::spawn_blocking(move || {
        optimize_portfolio_math_extended(
            &OptimizePortfolioInput {
                portfolio_name: &portfolio_name,
                as_of: &as_of,
                current_holdings: &current_holdings,
                universe_tickers: &universe_tickers,
                candidate_tickers: &candidate_set,
                betas_rel: &model.betas_rel,
                basis: &model.basis,
                cov_1w_abs: &cov_1w_abs,
                stats: &model.stats,
                benchmark_ticker: benchmark_ticker.as_deref(),
                benchmark_betas_rel: bench_res.as_ref().map(|(b, _)| b),
                benchmark_idio_weekly: bench_res.as_ref().and_then(|(_, idio)| *idio),
                portfolio_nav,
                scenarios: &scenarios,
                goal,
                book_mode,
                max_weight,
                min_weight,
                max_gross_exposure,
                max_turnover,
                min_position_weight,
                transaction_cost_bps,
                risk_aversion,
                factor_bounds: &factor_bounds,
                ticker_bounds: &ticker_bounds,
                locked_tickers: &locked_tickers,
                excluded_tickers: &excluded_tickers,
                max_stress_loss,
                views: &views,
                include_frontier,
            },
            &extra_bounds_owned,
            executable_input.as_ref(),
        )
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Portfolio optimization task failed: {e}")))??;

    response.run_manifest = Some(build_engine_run_manifest(
        req.as_of_date,
        &as_of_for_manifest,
        None,
        "USD",
        events_version().ok().map(str::to_string),
        curated_as_of,
        &holdings_for_manifest,
    ));

    progress.stage("optimize", "done");
    Ok(response)
}

/// Zero-LLM general-purpose portfolio Monte Carlo simulation (`nami-mc-v1`):
/// calibrates tiered relative-basis betas, Ledoit-Wolf factor covariance, and aligned
/// empirical residuals for the union of base holdings, optional CRN comparison holdings,
/// and optional benchmark, then offloads seeded simulation to `tokio::task::spawn_blocking`.
pub async fn compute_book_monte_carlo(
    deps: &ScenarioEngineDeps,
    portfolio: &Portfolio,
    compare_portfolio: Option<&Portfolio>,
    compare_label: Option<String>,
    params: &nami_core::monte_carlo::MonteCarloParams,
    as_of_date: Option<NaiveDate>,
) -> Result<nami_core::monte_carlo::MonteCarloResult> {
    params.validate()?;

    let live_as_of = latest_market_date();
    let effective_as_of = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    let is_backdated = effective_as_of < live_as_of;
    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };

    let mut universe_tickers: Vec<String> = Vec::new();
    let mut push_unique = |t: &str| {
        if !universe_tickers.iter().any(|u| u == t) {
            universe_tickers.push(t.to_string());
        }
    };
    for t in portfolio.holdings.keys() {
        push_unique(t);
    }
    if let Some(cmp) = compare_portfolio {
        for t in cmp.holdings.keys() {
            push_unique(t);
        }
    }
    let benchmark_ticker = portfolio
        .benchmark
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    if let Some(ref bt) = benchmark_ticker {
        push_unique(bt);
    }

    if universe_tickers.len() > MAX_PORTFOLIO_POSITIONS {
        return Err(NamiError::Validation(format!(
            "Combined Monte Carlo universe ({}) exceeds maximum of {MAX_PORTFOLIO_POSITIONS} positions.",
            universe_tickers.len()
        )));
    }

    let fit_portfolio = build_universe_fitting_portfolio(
        &portfolio.name,
        &universe_tickers,
        benchmark_ticker.clone(),
    )?;

    let (model_res, fr_res) =
        tokio::join!(book_betas_as_of(deps, &fit_portfolio, as_of_date), async {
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
        });
    let (model, as_of_str) = model_res?;
    let (mut factor_returns, _) = fr_res?;
    let _ = apply_vintage_factor_filter(&mut factor_returns, &mut None, None);

    let effective_date =
        NaiveDate::parse_from_str(&as_of_str, "%Y-%m-%d").unwrap_or(effective_as_of);
    let portfolio_name = portfolio.name.clone();
    let base_weights = portfolio.holdings.clone();
    let cmp_weights = compare_portfolio.map(|p| p.holdings.clone());
    let params_owned = params.clone();

    tokio::task::spawn_blocking(move || {
        nami_math::run_monte_carlo_simulation(&nami_math::MonteCarloInput {
            portfolio_name,
            as_of_date: effective_date,
            weights: &base_weights,
            compare_weights: cmp_weights.as_ref(),
            compare_label,
            benchmark_ticker: benchmark_ticker.as_deref(),
            factor_returns_weekly: &factor_returns,
            basis: &model.basis,
            betas_rel: &model.betas_rel,
            residuals_weekly: &model.residuals,
            ticker_stats: &model.stats,
            params: &params_owned,
        })
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Monte Carlo simulation task failed: {e}")))?
}
