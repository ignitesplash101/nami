use super::*;

// ---------------------------------------------------------------------------
// Iterative shock adjustment
// ---------------------------------------------------------------------------

/// Apply a manual or LLM-assisted shock edit to a cached canonical scenario.
///
/// Re-fetches the trusted canonical by `cache_key`, enforces exact XOR between
/// `overrides` and `adjustment_text`, recomputes betas/P&L under vintage-matched
/// market data, preserves narrative/citations/analogs/periphery/envelope/replay
/// byte-for-byte, and NEVER caches the derived result.
pub async fn adjust_scenario_shocks(
    deps: &ScenarioEngineDeps,
    gemini: &GeminiService,
    req: &AdjustScenarioRequest,
) -> Result<ScenarioResult> {
    if req.overrides.is_some() == req.adjustment_text.is_some() {
        return Err(NamiError::Validation(
            "Exactly one of `overrides` or `adjustment_text` must be set.".to_string(),
        ));
    }

    // Validate cache_key format before touching the hot LRU or persistent cache.
    nami_data::validate_document_id(&req.cache_key)
        .map_err(|_| NamiError::Validation("Invalid cache_key format.".to_string()))?;

    // Required canonical lookup: backend outages surface distinctly as
    // ScenarioCacheUnavailable rather than Expired.
    let use_hot = deps.scenario_cache.uses_hot_lru();
    let mut cached_opt = if use_hot {
        deps.warm_cache.get_hot_scenario(&req.cache_key)
    } else {
        None
    };
    if cached_opt.is_none() {
        let ttl_hours = 24 * deps.config.llm_cache_ttl_days;
        match deps
            .scenario_cache
            .get_json(&req.cache_key, ttl_hours)
            .await
        {
            Ok(hit) => {
                if let Some(ref val) = hit {
                    if use_hot {
                        deps.warm_cache
                            .put_hot_scenario(&req.cache_key, val.clone());
                    }
                }
                cached_opt = hit;
            }
            Err(err) => {
                return Err(NamiError::ScenarioCacheUnavailable(format!(
                    "Scenario cache unavailable: {err}"
                )));
            }
        }
    }
    let Some(cached_val) = cached_opt else {
        return Err(NamiError::Expired(
            "Scenario cache entry has expired; please re-run the scenario.".to_string(),
        ));
    };
    let canonical: ScenarioResult = serde_json::from_value(cached_val).map_err(|e| {
        NamiError::Internal(format!("Cached scenario payload could not be decoded: {e}"))
    })?;

    // Reconstruct portfolio from canonical holdings for ALL books (sample & custom).
    let portfolio_obj = Portfolio::new(
        canonical.portfolio_name.clone(),
        "Canonical portfolio (reconstructed for adjustment)",
        canonical.portfolio_holdings.clone(),
        canonical
            .benchmark_ticker
            .clone()
            .or_else(|| sample_benchmark(&canonical.portfolio_key)),
    )?;
    let benchmark_ticker = resolve_benchmark(
        &portfolio_obj,
        &canonical.portfolio_key,
        req.benchmark.as_deref(),
    );

    let canonical_shocks: IndexMap<String, f64> = canonical
        .factor_shocks
        .iter()
        .map(|fs| (fs.factor.clone(), fs.shock))
        .collect();

    let canonical_envelope = envelope_from_map(&canonical.factor_envelope);

    let (kind, prompt_text, new_shocks, new_reasonings) = if let Some(ref overrides) = req.overrides
    {
        let errors = validate_factor_overrides(&canonical, overrides);
        if !errors.is_empty() {
            return Err(NamiError::Validation(format!(
                "Override validation failed: {}",
                errors.join(" | ")
            )));
        }
        let mut reasonings = IndexMap::new();
        for (factor, &val) in overrides {
            if canonical_shocks.get(factor).copied() != Some(val) {
                let formatted = match factor_unit_for_column(factor) {
                    FactorReturnUnit::YieldChange => format!("{:+.0} bps", val * 10_000.0),
                    _ => format!("{val:.4}"),
                };
                reasonings.insert(
                    factor.clone(),
                    format!("Manual override: {factor} set to {formatted}."),
                );
            }
        }
        (
            ShockAdjustmentKind::Manual,
            None,
            overrides.clone(),
            reasonings,
        )
    } else {
        let adjustment_text = req.adjustment_text.as_deref().unwrap_or("");
        let factor_universe_desc = factor_prompt_descriptions(None);
        let patch = gemini
            .propose_shock_edit(
                &canonical.factor_shocks,
                adjustment_text,
                &canonical_envelope,
                &factor_universe_desc,
                canonical.language.as_str(),
            )
            .await?;

        if patch.scope == ShockEditScope::RerunRequired {
            let reason = patch
                .rejection_reason
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    "This adjustment changes the scenario; please rerun with new text.".to_string()
                });
            return Err(NamiError::RerunRequired(reason));
        }

        let mut merged_shocks = canonical_shocks.clone();
        let mut reasonings = IndexMap::new();
        for edit in patch.edits {
            merged_shocks.insert(edit.factor.clone(), edit.new_shock);
            reasonings.insert(edit.factor, edit.reasoning);
        }

        let errors = validate_factor_overrides(&canonical, &merged_shocks);
        if !errors.is_empty() {
            return Err(NamiError::Validation(format!(
                "Patch validation failed: {}",
                errors.join(" | ")
            )));
        }

        (
            ShockAdjustmentKind::Prompt,
            Some(adjustment_text.to_string()),
            merged_shocks,
            reasonings,
        )
    };

    // Vintage-controlled market refetch.
    let canonical_is_backdated = canonical.market_date < latest_market_date();
    let yf_end = if canonical_is_backdated {
        Some(checked_next_day(canonical.market_date)?)
    } else {
        None
    };

    let market_tickers = portfolio_obj.market_tickers();
    let (prices_res, factors_res, bench_res) = tokio::join!(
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
            match benchmark_ticker.as_deref() {
                Some(bt) => Some(
                    deps.market
                        .fetch_weekly_prices(
                            &[bt.to_string()],
                            None,
                            yf_end,
                            Some(deps.config.beta_lookback_weeks),
                        )
                        .await,
                ),
                None => None,
            }
        },
    );

    let ticker_prices = prices_res?;
    let (mut factor_returns, mut factor_history) = factors_res?;

    let adj_dropped_factors: HashSet<String> = if canonical_is_backdated {
        apply_vintage_factor_filter(&mut factor_returns, &mut factor_history, None)
            .into_iter()
            .collect()
    } else {
        HashSet::new()
    };

    let mut adj_benchmark_returns: Option<TimeSeriesMatrix> = None;
    let mut adj_benchmark_failed = false;
    if let Some(res) = bench_res {
        match res {
            Ok(bench_prices) => {
                let local_bench = bench_prices.pct_change_weekly();
                match convert_weekly_returns_to_usd(&local_bench, deps.market.as_ref(), yf_end)
                    .await
                {
                    Ok(usd_bench) => adj_benchmark_returns = Some(usd_bench),
                    Err(err) => {
                        tracing::warn!(
                            "Benchmark FX conversion unavailable for {:?} during adjust: {err}",
                            benchmark_ticker
                        );
                        adj_benchmark_failed = true;
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    "Benchmark price fetch unavailable for {:?} during adjust: {err}",
                    benchmark_ticker
                );
                adj_benchmark_failed = true;
            }
        }
    }

    let local_returns = ticker_prices.pct_change_weekly();
    let ticker_returns =
        convert_weekly_returns_to_usd(&local_returns, deps.market.as_ref(), yf_end).await?;

    let periph_map: IndexMap<String, f64> = canonical
        .periphery_shocks
        .iter()
        .filter(|ps| ps.ticker != CASH_TICKER)
        .map(|ps| (ps.ticker.clone(), ps.shock))
        .collect();

    let window_days: Vec<i64> = canonical
        .analog_event_returns
        .as_ref()
        .map(|recs| recs.iter().map(|r| r.window_calendar_days).collect())
        .unwrap_or_default();
    let canonical_horizon_override = canonical
        .pnl_uncertainty
        .as_ref()
        .map(|u| u.horizon_weeks)
        .filter(|h| h.is_finite() && *h > 0.0);
    let horizon_weeks = canonical_horizon_override
        .or_else(|| {
            if window_days.is_empty() {
                None
            } else {
                Some(median_i64(&window_days) / 7.0)
            }
        })
        .unwrap_or(4.0);

    let full_cov_pair = shrunk_covariance(&factor_returns).ok();

    let pnl_portfolio = portfolio_obj.clone();
    let pnl_config = deps.config.clone();
    let pnl_factor_returns = factor_returns.clone();
    let pnl_factor_history = factor_history.clone();
    let pnl_new_shocks = new_shocks.clone();
    let pnl_cov_pair = full_cov_pair.clone();

    let (model, portfolio_pnl_model, shock_completion) = tokio::task::spawn_blocking(move || {
        let model = fit_book_model_in_relative_basis(
            &pnl_portfolio,
            &pnl_config,
            &pnl_factor_returns,
            &ticker_returns,
        )?;
        let mut applied_shocks = IndexMap::new();
        for (factor, val) in &pnl_new_shocks {
            if !adj_dropped_factors.contains(factor)
                || model.betas_rel.factor_index(factor).is_some()
            {
                applied_shocks.insert(factor.clone(), *val);
            }
        }
        let cov_ref = pnl_cov_pair.as_ref().map(|(c, _)| c);
        let delta = pnl_cov_pair.as_ref().map(|(_, d)| *d).unwrap_or(0.0);
        let direct = portfolio_pnl_direct_relative(
            &pnl_portfolio,
            &model.betas_rel,
            &model.basis,
            &applied_shocks,
            Some(&periph_map),
            pnl_factor_history.as_ref(),
            cov_ref,
            delta,
            horizon_weeks,
        )?;
        Ok::<_, NamiError>((model, direct.pnl, direct.completion))
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Adjustment computation task failed: {e}")))??;

    let new_factor_shocks: Vec<FactorShock> = canonical
        .factor_shocks
        .iter()
        .map(|fs| {
            let new_val = new_shocks.get(&fs.factor).copied().unwrap_or(fs.shock);
            FactorShock {
                factor: fs.factor.clone(),
                shock: new_val,
                reasoning: new_reasonings
                    .get(&fs.factor)
                    .cloned()
                    .unwrap_or_else(|| fs.reasoning.clone()),
            }
        })
        .collect();

    let mut changed: IndexMap<String, Vec<f64>> = IndexMap::new();
    for fs in &canonical.factor_shocks {
        let old_val = canonical_shocks[&fs.factor];
        let new_val = new_shocks.get(&fs.factor).copied().unwrap_or(old_val);
        if new_val != old_val {
            changed.insert(fs.factor.clone(), vec![old_val, new_val]);
        }
    }

    let new_entry = ShockAdjustment {
        kind,
        prompt_text,
        timestamp: Utc::now(),
        changed_factors: changed,
    };

    let regression_quality = build_regression_quality(&model.stats, &deps.config);
    let pnl_uncertainty = build_pnl_uncertainty(
        Some(&model.residuals),
        &model.stats,
        &canonical.portfolio_holdings,
        &window_days,
        canonical_horizon_override,
    );
    let severity_ladder = compute_severity_ladder_coherent(
        portfolio_pnl_model.total_pnl,
        &new_factor_shocks,
        &canonical.factor_envelope,
        canonical
            .severity_ladder
            .as_ref()
            .and_then(|l| l.mild_scale),
        canonical
            .severity_ladder
            .as_ref()
            .and_then(|l| l.severe_scale),
    );
    let mut risk_diagnostics = generate_risk_diagnostics_with_cov(
        &new_factor_shocks,
        &canonical_envelope,
        factor_history.as_ref(),
        full_cov_pair.as_ref().map(|(c, _)| c),
        &portfolio_pnl_model,
        Some(&canonical.portfolio_holdings),
        Some(&canonical.periphery_shocks),
        Some(&regression_quality),
        canonical.analog_replay.as_ref(),
        pnl_uncertainty.as_ref().map(|u| u.horizon_weeks),
    );
    if canonical.language == SupportedLanguage::Ja {
        localize_diagnostics_ja(&mut risk_diagnostics);
    }

    // Clone canonical so narrative, citations, analogs, periphery, envelope,
    // analog_event_returns, analog_replay, selected_event_ids, narrative_mode,
    // and language stay byte-for-byte identical. NEVER cache adjusted results.
    let mut adjusted = canonical;
    adjusted.factor_shocks = new_factor_shocks;
    adjusted.portfolio_pnl = portfolio_pnl_model;
    adjusted.risk_diagnostics = risk_diagnostics;
    adjusted.regression_quality = Some(regression_quality);
    adjusted.pnl_uncertainty = pnl_uncertainty;
    adjusted.severity_ladder = Some(severity_ladder);
    adjusted.shock_completion = shock_completion;
    adjusted.adjustment_history.push(new_entry);

    let qty_for_mtm = adjusted.position_quantities.clone();
    let ccy_for_mtm = adjusted.reporting_currency.clone();
    let marked = apply_mtm(
        adjusted,
        qty_for_mtm.as_ref(),
        None,
        ccy_for_mtm.as_deref(),
        None,
        deps.market.as_ref(),
    )
    .await?;

    if adj_benchmark_failed {
        return Ok(marked);
    }

    Ok(benchmark_overlay(
        marked,
        benchmark_ticker.as_deref(),
        deps,
        Some(&factor_returns),
        adj_benchmark_returns.as_ref(),
    )
    .await)
}

// ---------------------------------------------------------------------------
// LLM-free analytics surfaces
// ---------------------------------------------------------------------------

pub(super) fn build_engine_run_manifest(
    requested_as_of: Option<NaiveDate>,
    effective_factor_date: &str,
    valuation_manifest: Option<&RunManifest>,
    valuation_currency: &str,
    events_ver: Option<String>,
    curated_snapshot_as_of: Option<String>,
    holdings: &IndexMap<String, f64>,
) -> RunManifest {
    let mut manifest = if let Some(base) = valuation_manifest {
        let mut m = base.clone();
        if m.requested_as_of_date.is_none() {
            m.requested_as_of_date = requested_as_of.map(|d| d.format("%Y-%m-%d").to_string());
        }
        m.effective_factor_date = Some(effective_factor_date.to_string());
        if events_ver.is_some() {
            m.events_version = events_ver;
        }
        m.curated_snapshot_as_of = curated_snapshot_as_of;
        m
    } else {
        let mut pairs: Vec<String> = holdings
            .iter()
            .map(|(k, v)| format!("{}={:.10}", k.to_ascii_uppercase(), v))
            .collect();
        pairs.sort();
        let pin_raw = format!(
            "{}|{}|{}|{}",
            valuation_currency,
            effective_factor_date,
            REGRESSION_ESTIMATOR_ID,
            pairs.join(",")
        );
        let pin_hash = nami_core::hashing::sha256_hex_16(&pin_raw);
        RunManifest {
            requested_as_of_date: requested_as_of.map(|d| d.format("%Y-%m-%d").to_string()),
            effective_pricing_date: None,
            effective_fx_date: None,
            effective_factor_date: Some(effective_factor_date.to_string()),
            holdings_basis: "portfolio_weights".to_string(),
            holdings_as_of_date: None,
            market_timezone: "America/New_York".to_string(),
            valuation_currency: valuation_currency.to_string(),
            factor_universe_version: factor_universe_version().to_string(),
            regression_estimator: REGRESSION_ESTIMATOR_ID.to_string(),
            events_version: events_ver,
            curated_snapshot_as_of,
            holdings_snapshot_id: None,
            market_snapshot_id: Some(format!("fac-{effective_factor_date}-{valuation_currency}")),
            input_pin_hash: pin_hash,
            pricing_coverage_pct: None,
            risk_model_coverage_pct: None,
            proxy_coverage_pct: None,
            unmodeled_exposure_pct: None,
            unknown_value_count: 0,
            price_date_by_ticker: IndexMap::new(),
            fx_date_by_currency: IndexMap::new(),
            affected_instruments: Vec::new(),
            assumptions: Vec::new(),
        }
    };

    if let Some(ref pricing_d) = manifest.effective_pricing_date {
        if pricing_d != effective_factor_date {
            let note = format!(
                "Weekly factor bar ({effective_factor_date}, Monday-snapped 1wk close) differs from daily MTM close ({pricing_d}); both effective dates are reported explicitly."
            );
            if !manifest.assumptions.iter().any(|a| a == &note) {
                manifest.assumptions.push(note);
            }
        }
    }
    manifest
}

/// Fitted model of `book`, its factor date, and the `as_of_date` of the curated snapshot whose
/// factor returns it was fitted on (`None` for live market data).
pub(super) async fn book_betas_as_of(
    deps: &ScenarioEngineDeps,
    book: &Portfolio,
    as_of_date: Option<NaiveDate>,
) -> Result<(FittedBookModel, String, Option<String>)> {
    let live_as_of = latest_market_date();
    let eff = match as_of_date {
        Some(d) => {
            nami_core::calendar::validate_market_date(d, live_as_of)?;
            resolve_effective_market_date(d, live_as_of)
        }
        None => live_as_of,
    };
    // Always enforce an explicit exclusive upper bound (`eff + 1 day`) on weekly price, FX,
    // and factor fetches so live Monday/holiday open bars past `eff` can never leak into
    // fitted betas or stamp a future `effective_factor_date` (e.g. Dec 14 on a Dec 11 close).
    let yf_end_date = checked_next_day(eff)?;
    let yf_end = Some(yf_end_date);
    let is_backdated = eff < live_as_of;

    let market_tickers = book.market_tickers();
    // Models are kept per data source: one fitted on live data while the snapshot could not be
    // read must not be served as soon as the snapshot is back.
    let cache_key = |snapshot_as_of: Option<&str>| {
        let mut raw = format!(
            "book_model|{}|{}|{:x}|{}",
            eff.format("%Y-%m-%d"),
            deps.config.beta_lookback_weeks,
            deps.config.ridge_alpha.to_bits(),
            snapshot_as_of.unwrap_or("live"),
        );
        let mut sorted: Vec<(&String, &f64)> = book.holdings.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(b.0));
        for (tk, w) in sorted {
            raw.push_str(&format!("|{tk}={:.8}", w));
        }
        nami_core::hashing::sha256_hex_16(&raw)
    };
    let snapshot_returns = if is_backdated {
        deps.warm_cache
            .snapshot_vintage_factor_returns(deps.config.beta_lookback_weeks, yf_end_date)
            .await
    } else {
        deps.warm_cache
            .snapshot_factor_returns(deps.config.beta_lookback_weeks, eff)
            .await
    };
    let usable_snapshot = snapshot_returns
        .as_ref()
        .and_then(|returns| returns.snapshot_as_of.clone());
    if let Some((model, as_of)) = deps
        .single_flight
        .get_cached_book_model(&cache_key(usable_snapshot.as_deref()))
    {
        return Ok((model, as_of, usable_snapshot));
    }

    let (prices_res, factors_res) = tokio::join!(
        deps.market.fetch_weekly_prices(
            &market_tickers,
            None,
            yf_end,
            Some(deps.config.beta_lookback_weeks),
        ),
        async {
            if let Some(returns) = snapshot_returns {
                Ok(returns)
            } else if is_backdated {
                deps.warm_cache
                    .get_sourced_vintage_factor_returns(
                        deps.config.beta_lookback_weeks,
                        yf_end_date,
                        deps.market.as_ref(),
                    )
                    .await
            } else {
                deps.warm_cache
                    .get_sourced_factor_returns_for_date(
                        deps.config.beta_lookback_weeks,
                        eff,
                        deps.market.as_ref(),
                    )
                    .await
            }
        },
    );
    let prices = prices_res?;
    let SourcedFactorReturns {
        raw: factor_returns,
        snapshot_as_of,
        ..
    } = factors_res?;
    let local_returns = prices.pct_change_weekly();
    let ticker_returns =
        convert_weekly_returns_to_usd(&local_returns, deps.market.as_ref(), yf_end).await?;

    // Derive `as_of` from the ACTUAL overlapping weekly observations `<= eff` used in the fit
    // (never blindly from an unconstrained `ticker_returns.dates.max()`).
    let factor_date_set: std::collections::HashSet<NaiveDate> = factor_returns
        .dates
        .iter()
        .copied()
        .filter(|d| *d <= eff)
        .collect();
    let fallback_overlap_max = ticker_returns
        .dates
        .iter()
        .copied()
        .filter(|d| *d <= eff && factor_date_set.contains(d))
        .max()
        .or_else(|| {
            factor_returns
                .dates
                .iter()
                .copied()
                .filter(|d| *d <= eff)
                .max()
        })
        .or_else(|| {
            ticker_returns
                .dates
                .iter()
                .copied()
                .filter(|d| *d <= eff)
                .max()
        });

    let book_owned = book.clone();
    let config_owned = deps.config.clone();
    let model = tokio::task::spawn_blocking(move || {
        fit_book_model_in_relative_basis(
            &book_owned,
            &config_owned,
            &factor_returns,
            &ticker_returns,
        )
    })
    .await
    .map_err(|e| NamiError::Internal(format!("Book betas task failed: {e}")))??;

    let fitted_max = model
        .residuals
        .dates
        .iter()
        .copied()
        .filter(|d| *d <= eff)
        .max()
        .or(fallback_overlap_max)
        .ok_or_else(|| {
            NamiError::InsufficientHistory(
                "No weekly return dates available on or before effective market date.".to_string(),
            )
        })?;
    let as_of = fitted_max.format("%Y-%m-%d").to_string();

    deps.single_flight.put_cached_book_model(
        cache_key(snapshot_as_of.as_deref()),
        model.clone(),
        as_of.clone(),
    );
    Ok((model, as_of, snapshot_as_of))
}
