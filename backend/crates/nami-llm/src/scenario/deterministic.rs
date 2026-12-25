use super::*;

/// Request parameters for zero-AI deterministic preset replay.
///
/// Guarantees **zero** LLM provider calls at compile time (takes no `GeminiService`).
/// Preserves the caller's exact portfolio scope, date, quantities, NAV, currency, and benchmark.
#[derive(Debug, Clone)]
pub struct RunDeterministicPresetRequest {
    pub sample_scenario_key: String,
    pub portfolio: Portfolio,
    pub portfolio_key: String,
    pub market_date: Option<NaiveDate>,
    pub position_quantities: Option<IndexMap<String, f64>>,
    pub portfolio_nav: Option<f64>,
    pub reporting_currency: Option<String>,
    pub benchmark: Option<String>,
    pub language: SupportedLanguage,
    pub skip_cache: bool,
}

/// Distinct cache key for zero-AI deterministic presets so they never collide with
/// metered AI scenario cache entries and are never invalidated by LLM model, thinking-level,
/// or `PROMPT_VERSION` changes.
#[allow(clippy::too_many_arguments)]
pub fn compute_deterministic_preset_cache_key(
    sample_scenario_key: &str,
    portfolio_key: &str,
    holdings: &IndexMap<String, f64>,
    config: &Config,
    market_date: Option<NaiveDate>,
    position_quantities: Option<&IndexMap<String, f64>>,
    language: SupportedLanguage,
) -> Result<String> {
    let live_as_of = latest_market_date();
    let requested_as_of = market_date.unwrap_or(live_as_of);
    let effective_as_of = resolve_effective_market_date(requested_as_of, live_as_of);
    let active_qty = non_empty_map(position_quantities);
    let holdings_bt: BTreeMap<String, f64> = if active_qty.is_some() {
        BTreeMap::new()
    } else {
        holdings.iter().map(|(k, &v)| (k.clone(), v)).collect()
    };
    let qty_bt: Option<BTreeMap<String, f64>> = active_qty.map(|qtys| {
        qtys.iter()
            .map(|(k, &v)| (k.clone(), v))
            .collect::<BTreeMap<_, _>>()
    });
    let rspec = default_regression_spec(config.beta_lookback_weeks, config.ridge_alpha);
    let ev_ver = events_version()?;
    Ok(scenario_cache_key(&ScenarioCacheKeyInput {
        scenario_text: &format!(
            "deterministic_preset:{sample_scenario_key}:{}",
            scenario_fallback_recipe(sample_scenario_key)
        ),
        portfolio_key,
        portfolio_holdings: &holdings_bt,
        market_date: effective_as_of,
        model_id: "deterministic-preset",
        prompt_version: "deterministic-preset.v1",
        factor_universe_version: factor_universe_version(),
        events_version: ev_ver,
        regression_spec: &rspec,
        position_quantities: qty_bt.as_ref(),
        pinned_event_ids: None,
        structured_thinking_level: None,
        selection_thinking_level: None,
        language: language.as_str(),
    }))
}

/// Deterministic zero-AI fixed-shock replay for curated preset scenarios.
///
/// Reuses read-only cached macro shocks (for live runs only, never invoking an LLM) or
/// derives shocks from the preset's past crisis episodes ending on or before
/// `effective_as_of`. Fails closed with a clear message if no eligible historical analogs
/// exist for the requested date; never falls through to a metered provider.
pub async fn run_deterministic_preset_scenario(
    deps: &ScenarioEngineDeps,
    req: &RunDeterministicPresetRequest,
    progress: &dyn ProgressSink,
) -> Result<ScenarioResult> {
    let Some(sample) = sample_scenario_by_key(&req.sample_scenario_key) else {
        return Err(NamiError::Validation(format!(
            "Unknown deterministic preset '{}'. Select a curated preset for zero-AI fixed-shock replay, or switch to an AI-grounded run for custom text.",
            req.sample_scenario_key
        )));
    };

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
    let benchmark_ticker =
        resolve_benchmark(&req.portfolio, &req.portfolio_key, req.benchmark.as_deref());

    progress.stage("cache_check", "start");
    let key = compute_deterministic_preset_cache_key(
        sample.key,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        Some(effective_as_of),
        req.position_quantities.as_ref(),
        req.language,
    )?;
    if !req.skip_cache {
        let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
        if let Some(cached_val) = cached_json_or_miss(deps, &key, ttl_hours).await {
            if let Ok(cached_result) = serde_json::from_value::<ScenarioResult>(cached_val) {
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
                return Ok(benchmark_overlay(
                    marked,
                    benchmark_ticker.as_deref(),
                    deps,
                    None,
                    None,
                )
                .await);
            }
        }
    }
    progress.cache_hit(false);
    progress.stage("cache_check", "done");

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

    let full_events = load_events()?;
    let events = if is_backdated {
        let filtered = filter_events_as_of(full_events, effective_as_of);
        if filtered.is_empty() {
            return Err(NamiError::Validation(format!(
                "No historical crisis analogs ended on or before {} for deterministic preset '{}'. Choose a later as-of date or run an explicit AI-grounded scenario.",
                effective_as_of.format("%Y-%m-%d"),
                sample.name
            )));
        }
        filtered
    } else {
        full_events.clone()
    };

    let yf_end = if is_backdated {
        Some(checked_next_day(effective_as_of)?)
    } else {
        None
    };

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
    let (prices_res, factors_res, full_matrix_res) = tokio::join!(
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
        deps.warm_cache
            .get_event_returns_matrix(deps.market.as_ref()),
    );
    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;
    let full_matrix = full_matrix_res?;
    let vintage_dropped_factors = if is_backdated {
        apply_vintage_factor_filter(&mut factor_returns, &mut factor_history, None)
    } else {
        Vec::new()
    };
    progress.stage("market", "done");

    progress.stage("analogs", "start");
    let empty_samples = IndexMap::new();
    let samples = sample_portfolios().unwrap_or(&empty_samples);
    let cached_template = if !is_backdated {
        lookup_cached_sample_market_shocks(deps, sample.text, effective_as_of, samples).await
    } else {
        None
    };

    let (shock_source, raw_shocks, selected_ids, cached_summary) =
        if let Some(template) = cached_template {
            let valid_ids: Vec<String> = template
                .analog_ids
                .into_iter()
                .filter(|id| events.contains_key(id.as_str()))
                .collect();
            (
                "cached_macro_shocks",
                template.shocks,
                valid_ids,
                template.summary,
            )
        } else {
            let basis = fit_equity_relative_basis(&factor_returns)?;
            let fallback = scenario_fallback_shocks(&full_matrix, &events, sample.key, &basis);
            (fallback.source, fallback.shocks, fallback.analog_ids, None)
        };

    if raw_shocks.is_empty() {
        return Err(NamiError::Validation(format!(
            "Deterministic preset '{}' has no eligible fixed shocks on or before {}. Choose a later as-of date or explicitly select an AI-grounded run.",
            sample.name,
            effective_as_of.format("%Y-%m-%d")
        )));
    }

    let final_ids: Vec<String> = if selected_ids.is_empty() {
        events.keys().take(2).cloned().collect()
    } else {
        selected_ids
    };
    let selected_events: Vec<AnalogSelection> = final_ids
        .iter()
        .map(|eid| AnalogSelection {
            event_id: eid.clone(),
            why_relevant: if req.language == SupportedLanguage::Ja {
                "固定シナリオ試算（AI不使用）で参照した過去危機エピソード。".to_string()
            } else {
                "Historical crisis episode used for deterministic fixed-shock replay (zero AI calls).".to_string()
            },
        })
        .collect();
    progress.stage("analogs", "done");

    progress.stage("envelope", "start");
    let returns_matrix = deps
        .warm_cache
        .get_selected_event_returns_matrix(&final_ids, &events, deps.market.as_ref())
        .await?;
    let envelope = compute_envelope_from_matrix(&returns_matrix);
    let per_event_returns = build_per_event_records(&returns_matrix, &events)?;
    progress.stage("envelope", "done");

    progress.stage("betas", "start");
    let local_returns = ticker_prices.pct_change_weekly();
    let t_returns =
        convert_weekly_returns_to_usd(&local_returns, deps.market.as_ref(), yf_end).await?;
    let prep_portfolio = portfolio_obj.clone();
    let prep_config = deps.config.clone();
    let prep_factor_returns = factor_returns.clone();
    let model = tokio::task::spawn_blocking(move || {
        fit_book_model_in_relative_basis(
            &prep_portfolio,
            &prep_config,
            &prep_factor_returns,
            &t_returns,
        )
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Beta preparation task failed: {e}")))??;
    let analog_replay = build_analog_replay(
        &portfolio_obj,
        &model.betas_rel,
        &model.basis,
        &returns_matrix,
    );
    progress.stage("betas", "done");

    progress.stage("attribution", "start");
    let vintage_dropped_set: HashSet<&str> =
        vintage_dropped_factors.iter().map(String::as_str).collect();
    let mut applied_factor_shocks: IndexMap<String, f64> = IndexMap::new();
    let mut factor_shocks: Vec<FactorShock> = Vec::new();
    let (blend_en, blend_ja) = if shock_source == FallbackBlend::EpisodeAverage.source() {
        ("average", "平均")
    } else {
        ("median", "中央値")
    };
    let shock_reason = if shock_source == "cached_macro_shocks" {
        if req.language == SupportedLanguage::Ja {
            format!(
                "{} 時点のキャッシュ済みマクロショック・テンプレートを再利用（AI呼び出し 0 回）。",
                effective_as_of.format("%Y-%m-%d")
            )
        } else {
            format!(
                "Reused cached macro shock template for {} (zero AI calls).",
                effective_as_of.format("%Y-%m-%d")
            )
        }
    } else if req.language == SupportedLanguage::Ja {
        format!(
            "過去{}件の類似危機エピソードの{blend_ja}ショックを適用（AI呼び出し 0 回）。",
            final_ids.len()
        )
    } else {
        format!(
            "Historical-analog {blend_en} shock across {} crisis episodes (zero AI calls).",
            final_ids.len()
        )
    };
    for (factor, shock) in &raw_shocks {
        if !shock.is_finite() || shock.abs() <= 1e-12 {
            continue;
        }
        if !vintage_dropped_set.contains(factor.as_str())
            || model.betas_rel.factor_index(factor).is_some()
        {
            applied_factor_shocks.insert(factor.clone(), *shock);
            factor_shocks.push(FactorShock {
                factor: factor.clone(),
                shock: *shock,
                reasoning: shock_reason.clone(),
            });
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
        None,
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
    let applied_shocks_clone = applied_factor_shocks.clone();
    let (portfolio_pnl_model, shock_completion) = tokio::task::spawn_blocking(move || {
        let cov_ref = pnl_cov_pair.as_ref().map(|(c, _)| c);
        let delta = pnl_cov_pair.as_ref().map(|(_, d)| *d).unwrap_or(0.0);
        let direct = portfolio_pnl_direct_relative(
            &pnl_portfolio,
            &pnl_betas,
            &pnl_basis,
            &applied_shocks_clone,
            None,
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

    let factor_envelope = envelope_to_map(&envelope);
    let regression_quality = build_regression_quality(&model.stats, &deps.config);
    let severity_ladder = compute_severity_ladder_coherent(
        portfolio_pnl_model.total_pnl,
        &factor_shocks,
        &factor_envelope,
        None,
        None,
    );
    let mut risk_diagnostics = generate_risk_diagnostics_with_cov(
        &factor_shocks,
        &envelope,
        factor_history.as_ref(),
        full_cov_pair.as_ref().map(|(c, _)| c),
        &portfolio_pnl_model,
        Some(&portfolio_obj.holdings),
        None,
        Some(&regression_quality),
        Some(&analog_replay),
        pnl_uncertainty.as_ref().map(|u| u.horizon_weeks),
    );
    if req.language == SupportedLanguage::Ja {
        localize_diagnostics_ja(&mut risk_diagnostics);
    }

    let narrative = if shock_source == "cached_macro_shocks" {
        let base_note = if req.language == SupportedLanguage::Ja {
            format!(
                "【固定ショック試算・AI不使用（0回）】{} 時点のキャッシュ済みマクロショック（「{}」）を選択中ポートフォリオのファクター感応度に直接適用しました。個別銘柄ショックやライブ検索は実行していません。",
                effective_as_of.format("%Y-%m-%d"),
                sample.name
            )
        } else {
            format!(
                "Deterministic fixed-shock replay (zero AI calls) for '{}' using cached macro shocks as of {}. No live AI inference, web search, or single-name periphery overrides were run.",
                sample.name,
                effective_as_of.format("%Y-%m-%d")
            )
        };
        if let Some(summary) = cached_summary {
            format!("{base_note} {summary}")
        } else {
            base_note
        }
    } else if req.language == SupportedLanguage::Ja {
        format!(
            "【固定ショック試算・AI不使用（0回）】{} 以前の過去{}件の類似危機エピソード（「{}」）の{blend_ja}ファクターショックを選択中ポートフォリオへ直接適用しました。AIナラティブ生成やライブ検索は行っていません。",
            effective_as_of.format("%Y-%m-%d"),
            final_ids.len(),
            sample.name
        )
    } else {
        format!(
            "Deterministic fixed-shock replay (zero AI calls) for '{}' using empirical {blend_en} factor shocks across {} historical crisis episodes on or before {}. No AI inference or live web search was invoked.",
            sample.name,
            final_ids.len(),
            effective_as_of.format("%Y-%m-%d")
        )
    };

    let canonical = ScenarioResult {
        scenario_text: sample.text.to_string(),
        market_date: effective_as_of,
        portfolio_key: req.portfolio_key.clone(),
        portfolio_name: portfolio_obj.name.clone(),
        portfolio_holdings: portfolio_obj.holdings.clone(),
        analogs_selected: selected_events,
        factor_shocks,
        periphery_shocks: Vec::new(),
        narrative,
        citations: Vec::new(),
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
        narrative_mode: NarrativeMode::DeterministicPreset,
        selected_event_ids: final_ids,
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
        if let Ok(Ok(bench_prices)) = handle.join().await {
            let local_bench = bench_prices.pct_change_weekly();
            if let Ok(usd_bench) =
                convert_weekly_returns_to_usd(&local_bench, deps.market.as_ref(), yf_end).await
            {
                benchmark_returns = Some(usd_bench);
            } else {
                benchmark_failed = true;
            }
        } else {
            benchmark_failed = true;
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
