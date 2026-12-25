use super::test_support::*;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration as StdDuration;

use nami_core::portfolio::get_sample_portfolio;
use nami_core::traits::{GenerateContentResponse, GroundingWebChunk, NoopProgress};
use nami_data::InMemoryCache;
use serde_json::json;
use tokio::sync::Barrier;

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn base_req(portfolio: Portfolio, portfolio_key: &str) -> RunScenarioRequest {
    RunScenarioRequest {
        scenario_text: "Broad tech valuation reset and credit squeeze".to_string(),
        portfolio,
        portfolio_key: portfolio_key.to_string(),
        market_date: None,
        position_quantities: None,
        portfolio_nav: None,
        reporting_currency: None,
        benchmark: None,
        pinned_event_ids: None,
        language: SupportedLanguage::En,
        skip_cache: false,
    }
}

#[tokio::test]
async fn live_cache_miss_then_hit_with_hot_lru_and_benchmark_overlay() {
    let market = Arc::new(MockMarketProvider::new());
    let cache = Arc::new(ConfigurableCache::new(true));
    let deps = make_deps(market, cache.clone());

    let transport = Arc::new(DispatchGeminiTransport::standard(
        vec![
            "covid-crash-2020".to_string(),
            "lehman-gfc-2008".to_string(),
            "svb-banking-2023".to_string(),
        ],
        vec![("SPY", -0.14), ("XLK", -0.19), ("VIX", 0.55)],
    ));
    let gemini = GeminiService::new(transport.clone(), &deps.config);
    let req = base_req(two_stock_portfolio(Some("QQQ")), "custom");

    // Miss run
    let p1 = RecordingProgress::default();
    let res1 = run_scenario(&deps, &gemini, &req, &p1).await.unwrap();
    assert_eq!(res1.narrative_mode, NarrativeMode::Grounded);
    assert_eq!(res1.citations.len(), 1);
    assert_eq!(res1.selected_event_ids.len(), 3);
    assert!(res1.analog_replay.is_some());
    assert!(res1.pnl_uncertainty.is_some());
    assert!(res1.severity_ladder.is_some());
    assert!(res1.regression_quality.is_some());
    assert_eq!(res1.benchmark_ticker.as_deref(), Some("QQQ"));
    assert!(res1.benchmark_pnl.is_some());
    assert!(res1.active_return.is_some());
    let bench_pnl = res1.benchmark_pnl.as_ref().unwrap();
    assert!(bench_pnl.by_factor_conditional_shapley.is_none());
    assert!(bench_pnl.by_factor_conditional_shapley_explicit.is_none());
    assert!(bench_pnl.by_factor_conditional_shapley_grouped.is_none());
    assert!(
        (res1.active_return.unwrap() - (res1.portfolio_pnl.total_pnl - bench_pnl.total_pnl)).abs()
            < 1e-12
    );
    // 3 Gemini calls: select_analogs + grounded_narrative + extract_structured_shocks
    assert_eq!(transport.call_count(), 3);
    assert_eq!(*p1.cache_hits.lock().unwrap(), vec![false]);

    // Canonical stored in cache MUST NOT carry benchmark overlay or NAV.
    let key = compute_scenario_cache_key(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        req.market_date,
        None,
        None,
        req.language,
    )
    .unwrap();
    let stored = cache.inner.get_sync(&key).unwrap();
    assert!(stored["benchmark_ticker"].is_null());
    assert!(stored["active_return"].is_null());
    assert!(stored["portfolio_nav"].is_null());

    // Second run hits hot LRU (zero backend get_json calls, zero Gemini calls)
    let gets_before_hit = cache.get_calls.load(Ordering::SeqCst);
    let p2 = RecordingProgress::default();
    let res2 = run_scenario(&deps, &gemini, &req, &p2).await.unwrap();
    assert_eq!(transport.call_count(), 3);
    assert_eq!(cache.get_calls.load(Ordering::SeqCst), gets_before_hit);
    assert_eq!(*p2.cache_hits.lock().unwrap(), vec![true]);
    assert_eq!(
        *p2.stages.lock().unwrap(),
        vec![
            ("cache_check".to_string(), "start".to_string()),
            ("cache_hit".to_string(), "done".to_string()),
        ]
    );
    assert_eq!(res2.benchmark_ticker.as_deref(), Some("QQQ"));
    assert!((res2.portfolio_pnl.total_pnl - res1.portfolio_pnl.total_pnl).abs() < 1e-12);

    // skip_cache=true bypasses cache and re-runs Gemini
    let mut skip_req = req.clone();
    skip_req.skip_cache = true;
    let _res3 = run_scenario(&deps, &gemini, &skip_req, &NoopProgress)
        .await
        .unwrap();
    assert_eq!(transport.call_count(), 6);
}

#[tokio::test]
async fn run_scenario_survives_cache_outage_and_benchmark_failure_fail_open() {
    let market = Arc::new(MockMarketProvider::new());
    market
        .fail_weekly_tickers
        .lock()
        .unwrap()
        .insert("QQQ".to_string());
    let cache = Arc::new(ConfigurableCache::new(false));
    cache.fail_get.store(true, Ordering::SeqCst);
    cache.fail_put.store(true, Ordering::SeqCst);
    let deps = make_deps(market, cache.clone());

    let transport = Arc::new(DispatchGeminiTransport::standard(
        vec![
            "covid-crash-2020".to_string(),
            "lehman-gfc-2008".to_string(),
        ],
        vec![("SPY", -0.10)],
    ));
    let gemini = GeminiService::new(transport, &deps.config);
    let req = base_req(two_stock_portfolio(Some("QQQ")), "custom");

    let res = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap();
    assert_eq!(cache.get_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cache.put_calls.load(Ordering::SeqCst), 1);
    // Benchmark failed open -> None rather than erroring a paid run.
    assert!(res.benchmark_ticker.is_none());
    assert!(res.benchmark_pnl.is_none());
    assert!(res.active_return.is_none());
}

#[tokio::test]
async fn backdated_run_enforces_analog_only_end_date_filter_warm_bypass_and_vintage_drop() {
    let market = Arc::new(MockMarketProvider::new());
    // Simulate pre-2019 vintage where XLC has fewer than 40 observations.
    market
        .thin_factors
        .lock()
        .unwrap()
        .insert("XLC".to_string());
    let cache = Arc::new(InMemoryCache::new());
    let deps = make_deps(market.clone(), cache);

    // Pre-populate warm cache on live date to prove backdated run bypasses it.
    let _ = deps
        .warm_cache
        .get_factor_returns_with_history(deps.config.beta_lookback_weeks, market.as_ref())
        .await
        .unwrap();
    let calls_after_live_warm = market.weekly_calls.lock().unwrap().len();

    let transport = Arc::new(DispatchGeminiTransport::standard(
        vec![
            "lehman-gfc-2008".to_string(),
            "euro-crisis-2010".to_string(),
        ],
        // Model proposes SPY plus vintage-dropped XLC -> XLC must be safely ignored by attribution.
        vec![("SPY", -0.12), ("XLC", -0.08)],
    ));
    let gemini = GeminiService::new(transport.clone(), &deps.config);

    // Pick a Saturday in 2018 -> resolves to Friday 2018-06-01.
    let requested_sat = d(2018, 6, 2);
    let expected_eff = d(2018, 6, 1);
    let expected_yf_end = expected_eff + Duration::days(1);

    let mut req = base_req(two_stock_portfolio(None), "custom");
    req.market_date = Some(requested_sat);

    let res = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap();
    assert_eq!(res.market_date, expected_eff);
    assert_eq!(res.requested_as_of_date, Some(requested_sat));
    assert_eq!(res.narrative_mode, NarrativeMode::AnalogOnly);
    assert!(res.citations.is_empty());

    // Verify no Google Search call happened, and post-2018 events & XLC were excluded from prompts.
    let captured = transport.captured();
    assert!(captured.iter().all(|c| !c.use_google_search));
    assert!(!captured[0].user_message.contains("covid-crash-2020"));
    assert!(!captured[1].user_message.contains("\"name\": \"XLC\""));
    assert!(!captured[2].user_message.contains("\"name\": \"XLC\""));

    // Verify market calls passed `end = effective_as_of + 1d` and bypassed warm cache.
    {
        let calls = market.weekly_calls.lock().unwrap();
        let new_calls = &calls[calls_after_live_warm..];
        assert!(new_calls.len() >= 3);
        assert!(new_calls.iter().all(|c| c.end == Some(expected_yf_end)));
        assert!(new_calls.iter().any(|c| {
            c.lookback_weeks == Some(deps.config.beta_lookback_weeks) && c.start.is_none()
        }));
    }

    // Backdating prior to all events -> < MIN_ELIGIBLE_ANALOG_EVENTS -> Validation error.
    let mut too_old = req.clone();
    too_old.market_date = Some(d(1999, 1, 5));
    let err = run_scenario(&deps, &gemini, &too_old, &NoopProgress)
        .await
        .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));
    assert!(err.to_string().contains("eligible historical analogs"));
}

#[tokio::test]
async fn analog_validation_rejects_unknown_and_out_of_range_ids() {
    let market = Arc::new(MockMarketProvider::new());
    let deps = make_deps(market, Arc::new(InMemoryCache::new()));

    // Unknown event ID
    let bad_id_transport = Arc::new(DispatchGeminiTransport::standard(
        vec![
            "not-a-real-event".to_string(),
            "covid-crash-2020".to_string(),
        ],
        vec![("SPY", -0.10)],
    ));
    let gemini = GeminiService::new(bad_id_transport, &deps.config);
    let req = base_req(two_stock_portfolio(None), "custom");
    let err = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));
    assert!(err.to_string().contains("not in the"));

    // Cardinality < 2 (pinned path)
    let mut pinned_one = req.clone();
    pinned_one.pinned_event_ids = Some(vec!["covid-crash-2020".to_string()]);
    let err = run_scenario(&deps, &gemini, &pinned_one, &NoopProgress)
        .await
        .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));
    assert!(err.to_string().contains("2 to 5"));

    // Cardinality > 5
    let six_ids = vec![
        "covid-crash-2020".to_string(),
        "lehman-gfc-2008".to_string(),
        "brexit-2016".to_string(),
        "svb-banking-2023".to_string(),
        "china-deval-2015".to_string(),
        "taper-tantrum-2013".to_string(),
    ];
    let mut pinned_six = req;
    pinned_six.pinned_event_ids = Some(six_ids);
    let err = run_scenario(&deps, &gemini, &pinned_six, &NoopProgress)
        .await
        .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));
    assert!(err.to_string().contains("2 to 5"));
}

#[tokio::test]
async fn cash_sentinel_dilutes_exposure_and_mtm_quantity_mode_remarks_on_hit() {
    let market = Arc::new(MockMarketProvider::new());
    let cache = Arc::new(InMemoryCache::new());
    let deps = make_deps(market.clone(), cache.clone());

    let transport = Arc::new(DispatchGeminiTransport::standard(
        vec![
            "covid-crash-2020".to_string(),
            "lehman-gfc-2008".to_string(),
        ],
        vec![("SPY", -0.10)],
    ));
    let gemini = GeminiService::new(transport.clone(), &deps.config);

    // Provisional weights intentionally differ from MTM weights.
    let mut prov_h = IndexMap::new();
    prov_h.insert("AAPL".to_string(), 0.4);
    prov_h.insert("MSFT".to_string(), 0.4);
    prov_h.insert("CASH".to_string(), 0.2);
    let provisional = Portfolio::new("MTM Cash Book", "mtm", prov_h, None).unwrap();

    // AAPL: 10 * $200 = $2000 (50%); MSFT: 2.5 * $400 = $1000 (25%); CASH: $1000 (25%); NAV = $4000
    let mut qtys = IndexMap::new();
    qtys.insert("AAPL".to_string(), 10.0);
    qtys.insert("MSFT".to_string(), 2.5);
    qtys.insert("CASH".to_string(), 1000.0);

    let mut req = base_req(provisional, "custom");
    req.position_quantities = Some(qtys.clone());
    req.reporting_currency = Some("USD".to_string());

    let res1 = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap();
    assert!((res1.portfolio_nav.unwrap() - 4000.0).abs() < 1e-9);
    assert!((res1.portfolio_holdings["AAPL"] - 0.50).abs() < 1e-9);
    assert!((res1.portfolio_holdings["CASH"] - 0.25).abs() < 1e-9);
    assert_eq!(res1.portfolio_pnl.by_ticker_total["CASH"], 0.0);
    assert!(!res1
        .regression_quality
        .as_ref()
        .unwrap()
        .by_ticker
        .contains_key("CASH"));

    // Verify CASH was never requested and raw daily closes (auto_adjust=false) were used for MTM.
    for call in market.weekly_calls.lock().unwrap().iter() {
        assert!(!call.tickers.iter().any(|t| t == "CASH"));
    }
    let daily_calls = market.daily_calls.lock().unwrap().clone();
    for call in &daily_calls {
        assert!(!call.tickers.iter().any(|t| t == "CASH"));
    }
    assert!(daily_calls
        .iter()
        .any(|c| !c.auto_adjust && c.start.is_some() && c.end.is_some()));
    assert!(daily_calls.iter().any(|c| c.auto_adjust));

    // Canonical cached payload keeps position_quantities + reporting_currency, NOT nav/values.
    let key = compute_scenario_cache_key(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        req.market_date,
        req.position_quantities.as_ref(),
        None,
        req.language,
    )
    .unwrap();
    let stored = cache.get_sync(&key).unwrap();
    assert!(stored["portfolio_nav"].is_null());
    assert!(stored["position_values"].is_null());
    assert_eq!(stored["reporting_currency"], json!("USD"));
    assert!(stored["position_quantities"].is_object());

    // Move AAPL mark price to $300 -> cache hit re-marks live NAV without calling Gemini!
    market
        .mark_overrides
        .lock()
        .unwrap()
        .insert("AAPL".to_string(), 300.0);
    let res2 = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap();
    assert_eq!(transport.call_count(), 3);
    assert!((res2.portfolio_nav.unwrap() - 5000.0).abs() < 1e-9);

    // Fail-closed marking: stale mark (> 7 days) raises MarkingUnavailable.
    *market.stale_mark_offset_days.lock().unwrap() = 10;
    let err = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap_err();
    assert!(matches!(err, NamiError::MarkingUnavailable(_)));
}

#[tokio::test]
async fn adjust_scenario_shocks_manual_prompt_rerun_expired_and_cache_outage() {
    let market = Arc::new(MockMarketProvider::new());
    let cache = Arc::new(ConfigurableCache::new(false));
    let deps = make_deps(market, cache.clone());

    // Use 3 analogs so SPY/XLK/VIX have count == 3 (banded in [p10, p90]), and
    // test keep-or-remove via manual and prompt edits.
    let transport = Arc::new(DispatchGeminiTransport::new(|req| {
        if req.use_google_search {
            return Ok(GenerateContentResponse {
                text: Some("Original grounded narrative.".to_string()),
                grounding_chunks: vec![GroundingWebChunk {
                    uri: "https://example.org/orig".to_string(),
                    title: Some("Orig".to_string()),
                    raw: json!({"web": {"uri": "https://example.org/orig", "title": "Orig"}}),
                }],
                ..Default::default()
            });
        }
        let props = req
            .response_schema
            .as_ref()
            .unwrap()
            .get("properties")
            .and_then(Value::as_object)
            .unwrap();
        if props.contains_key("selected_events") {
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "selected_events": [
                            {"event_id": "covid-crash-2020", "why_relevant": "a"},
                            {"event_id": "lehman-gfc-2008", "why_relevant": "b"},
                            {"event_id": "svb-banking-2023", "why_relevant": "c"}
                        ],
                        "reasoning": "three analogs"
                    })
                    .to_string(),
                ),
                ..Default::default()
            });
        }
        if props.contains_key("factor_shocks") {
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "factor_shocks": [
                            {"factor": "SPY", "shock": -0.14, "reasoning": "orig spy"},
                            {"factor": "VIX", "shock": 0.55, "reasoning": "orig vix"}
                        ],
                        "periphery_shocks": [
                            {"ticker": "AAPL", "shock": -0.05, "reasoning": "orig idio"}
                        ],
                        "narrative": "echo"
                    })
                    .to_string(),
                ),
                ..Default::default()
            });
        }
        if props.contains_key("scope") {
            if req.user_message.contains("oil supply") {
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "scope": "rerun_required",
                            "edits": [],
                            "rejection_reason": "Adding an oil supply shock requires rerunning."
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "scope": "local",
                        "edits": [
                            {"factor": "VIX", "new_shock": 0.0, "reasoning": "Removed VIX per request."}
                        ],
                        "rejection_reason": null
                    })
                    .to_string(),
                ),
                ..Default::default()
            });
        }
        unreachable!()
    }));
    let gemini = GeminiService::new(transport.clone(), &deps.config);

    let req = base_req(two_stock_portfolio(Some("QQQ")), "custom");
    let orig = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap();
    let key = compute_scenario_cache_key(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        req.market_date,
        None,
        None,
        req.language,
    )
    .unwrap();

    // 1. XOR guard (both None or both Some -> Validation)
    let err = adjust_scenario_shocks(
        &deps,
        &gemini,
        &AdjustScenarioRequest {
            cache_key: key.clone(),
            overrides: None,
            adjustment_text: None,
            benchmark: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));

    // 2. Manual adjustment: in-band re-tune of VIX (0.55 -> 0.60) + zero-removal test.
    let calls_before_manual = transport.call_count();
    let mut retune_ov = IndexMap::new();
    retune_ov.insert("SPY".to_string(), -0.14);
    retune_ov.insert("VIX".to_string(), 0.60);
    let retuned = adjust_scenario_shocks(
        &deps,
        &gemini,
        &AdjustScenarioRequest {
            cache_key: key.clone(),
            overrides: Some(retune_ov),
            adjustment_text: None,
            benchmark: Some("QQQ".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(retuned.analog_replay, orig.analog_replay);
    assert_ne!(
        retuned.severity_ladder.as_ref().unwrap().base_pnl,
        orig.severity_ladder.as_ref().unwrap().base_pnl
    );

    let mut overrides = IndexMap::new();
    overrides.insert("SPY".to_string(), -0.14);
    overrides.insert("VIX".to_string(), 0.0);

    let manual = adjust_scenario_shocks(
        &deps,
        &gemini,
        &AdjustScenarioRequest {
            cache_key: key.clone(),
            overrides: Some(overrides),
            adjustment_text: None,
            benchmark: Some("QQQ".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(transport.call_count(), calls_before_manual); // Zero LLM calls!
    assert_eq!(manual.narrative, orig.narrative);
    assert_eq!(manual.citations, orig.citations);
    assert_eq!(manual.analogs_selected, orig.analogs_selected);
    assert_eq!(manual.periphery_shocks, orig.periphery_shocks);
    assert_eq!(manual.factor_envelope, orig.factor_envelope);
    assert_eq!(manual.analog_replay, orig.analog_replay);
    assert_eq!(manual.adjustment_history.len(), 1);
    assert_eq!(
        manual.adjustment_history[0].kind,
        ShockAdjustmentKind::Manual
    );
    assert_eq!(
        manual.adjustment_history[0].changed_factors["VIX"],
        vec![0.55, 0.0]
    );
    assert_eq!(manual.benchmark_ticker.as_deref(), Some("QQQ"));
    // Canonical cache untouched (still has adjustment_history == []).
    let cached_after: ScenarioResult =
        serde_json::from_value(cache.inner.get_sync(&key).unwrap()).unwrap();
    assert!(cached_after.adjustment_history.is_empty());

    // 3. Prompt local edit -> calls Gemini once, removes VIX, preserves canonical fields.
    let prompt_adj = adjust_scenario_shocks(
        &deps,
        &gemini,
        &AdjustScenarioRequest {
            cache_key: key.clone(),
            overrides: None,
            adjustment_text: Some("Remove the VIX shock".to_string()),
            benchmark: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(transport.call_count(), calls_before_manual + 1);
    assert_eq!(
        prompt_adj.adjustment_history[0].kind,
        ShockAdjustmentKind::Prompt
    );
    assert_eq!(prompt_adj.factor_shocks[1].shock, 0.0);
    assert_eq!(prompt_adj.narrative, orig.narrative);

    // 4. Prompt rerun_required -> NamiError::RerunRequired
    let err = adjust_scenario_shocks(
        &deps,
        &gemini,
        &AdjustScenarioRequest {
            cache_key: key.clone(),
            overrides: None,
            adjustment_text: Some("Also model an oil supply shock".to_string()),
            benchmark: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, NamiError::RerunRequired(_)));
    assert!(err.to_string().contains("oil supply"));

    // 5. Missing/expired key -> NamiError::Expired
    let err = adjust_scenario_shocks(
        &deps,
        &gemini,
        &AdjustScenarioRequest {
            cache_key: "nonexistent-key".to_string(),
            overrides: Some(IndexMap::new()),
            adjustment_text: None,
            benchmark: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, NamiError::Expired(_)));

    // 6. Cache backend outage -> NamiError::ScenarioCacheUnavailable (NOT Expired!)
    cache.fail_get.store(true, Ordering::SeqCst);
    let err = adjust_scenario_shocks(
        &deps,
        &gemini,
        &AdjustScenarioRequest {
            cache_key: key,
            overrides: Some(IndexMap::new()),
            adjustment_text: None,
            benchmark: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, NamiError::ScenarioCacheUnavailable(_)));
}

#[tokio::test]
async fn adjust_allows_free_tuning_for_low_evidence_factors_and_enforces_physical_bounds() {
    let market = Arc::new(MockMarketProvider::new());
    let cache = Arc::new(InMemoryCache::new());
    let deps = make_deps(market, cache.clone());

    // Only 2 analogs -> every factor has count == 2 < 3; Phase 61 unlocks free tuning
    // within physical sanity bounds while keeping exact 0.0 removal.
    let transport = Arc::new(DispatchGeminiTransport::standard(
        vec![
            "covid-crash-2020".to_string(),
            "lehman-gfc-2008".to_string(),
        ],
        vec![("SPY", -0.10)],
    ));
    let model = GeminiService::new(transport, &deps.config);
    let req = base_req(two_stock_portfolio(None), "custom");
    let _ = run_scenario(&deps, &model, &req, &NoopProgress)
        .await
        .unwrap();
    let key = compute_scenario_cache_key(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        req.market_date,
        None,
        None,
        req.language,
    )
    .unwrap();

    // Re-tuning a count<3 factor to a realistic non-zero value succeeds cleanly.
    let mut tuned_ov = IndexMap::new();
    tuned_ov.insert("SPY".to_string(), -0.15);
    let tuned = adjust_scenario_shocks(
        &deps,
        &model,
        &AdjustScenarioRequest {
            cache_key: key.clone(),
            overrides: Some(tuned_ov),
            adjustment_text: None,
            benchmark: None,
        },
    )
    .await
    .unwrap();
    assert!((tuned.factor_shocks[0].shock - (-0.15)).abs() < 1e-12);

    // Physically impossible equity move (<= -95%) is still rejected.
    let mut bad_ov = IndexMap::new();
    bad_ov.insert("SPY".to_string(), -0.99);
    let err = adjust_scenario_shocks(
        &deps,
        &model,
        &AdjustScenarioRequest {
            cache_key: key.clone(),
            overrides: Some(bad_ov),
            adjustment_text: None,
            benchmark: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));

    // Setting it to 0.0 (remove) succeeds and produces exact 0.0 factor P&L.
    let mut remove_ov = IndexMap::new();
    remove_ov.insert("SPY".to_string(), 0.0);
    let ok = adjust_scenario_shocks(
        &deps,
        &model,
        &AdjustScenarioRequest {
            cache_key: key,
            overrides: Some(remove_ov),
            adjustment_text: None,
            benchmark: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(ok.factor_shocks[0].shock, 0.0);
}

#[tokio::test]
async fn llm_free_analytics_profile_replay_completion_and_stress_pack() {
    let market = Arc::new(MockMarketProvider::new());
    let cache = Arc::new(InMemoryCache::new());
    let deps = make_deps(market, cache.clone());

    let mut h = IndexMap::new();
    h.insert("AAPL".to_string(), 0.5);
    h.insert("MSFT".to_string(), 0.3);
    h.insert("CASH".to_string(), 0.2);
    let book = Portfolio::new("Cash Mix", "test", h, Some("QQQ".to_string())).unwrap();

    // 1. Book profile
    let profile = compute_book_profile(&deps, &book).await.unwrap();
    assert_eq!(profile.portfolio_name, "Cash Mix");
    assert_eq!(profile.n_factors, 28);
    assert_eq!(profile.per_name.len(), 3);
    // Sorted descending by |weight|: AAPL (0.5), MSFT (0.3), CASH (0.2)
    assert_eq!(profile.per_name[0].ticker, "AAPL");
    assert!(profile.per_name[0].r2.is_some());
    assert_eq!(profile.per_name[2].ticker, "CASH");
    assert!(profile.per_name[2].r2.is_none());
    assert!(profile.idio_band_weekly > 0.0);

    // 2. Events replay (all 31 events, sorted worst-first)
    let replay = compute_events_replay(&deps, &book).await.unwrap();
    assert_eq!(replay.per_event.len(), 31);
    for w in replay.per_event.windows(2) {
        assert!(w[0].replay_pnl <= w[1].replay_pnl + 1e-12);
    }

    // 3. Shock completion (with portfolio -> populates anchored/completed P&L + Student-t)
    let mut anchors = IndexMap::new();
    anchors.insert("SPY".to_string(), -0.10);
    let comp = compute_shock_completion(&deps, &anchors, 4.0, None, Some(&book), None)
        .await
        .unwrap();
    assert_eq!(comp.dof, 1);
    assert!(comp.anchored_pnl.is_some());
    assert!(comp.completed_pnl.is_some());
    assert!(comp.completion_delta.is_some());
    assert!(comp.student_t_tail_prob.is_some());
    assert_eq!(comp.completed_shocks.len(), 28);

    // 4. Stress pack: seed 1 cached sample scenario (with long >240-char narrative & periphery)
    let first_sc = &SAMPLE_SCENARIOS[0];
    let msci = get_sample_portfolio("msci_world").unwrap();
    let live_day = latest_market_date();
    let ck = compute_scenario_cache_key_for_effective_date(
        first_sc.text,
        "msci_world",
        &msci.holdings,
        &deps.config,
        live_day,
        None,
        None,
        SupportedLanguage::En,
    )
    .unwrap();
    let long_narrative = "A".repeat(300);
    cache
        .put_json(
            &ck,
            &json!({
                "factor_shocks": [
                    {"factor": "SPY", "shock": -0.11, "reasoning": "macro"},
                    {"factor": "XLK", "shock": -0.18, "reasoning": "tech"}
                ],
                "periphery_shocks": [
                    {"ticker": "NVDA", "shock": -0.50, "reasoning": "should be stripped"}
                ],
                "selected_event_ids": ["dotcom-crash-2000", "ai-capex-shock-2025"],
                "narrative": long_narrative
            }),
        )
        .await
        .unwrap();

    let pack = compute_stress_pack(&deps, &book, None).await.unwrap();
    assert_eq!(pack.scenarios.len(), 9);
    assert_eq!(pack.benchmark_ticker.as_deref(), Some("QQQ"));
    assert_eq!(pack.summary.n_cached_macro, 1);
    assert_eq!(pack.summary.n_historical_median, 8);
    let cached_row = pack
        .scenarios
        .iter()
        .find(|s| s.key == first_sc.key)
        .unwrap();
    assert_eq!(cached_row.source, "cached_macro_shocks");
    assert_eq!(
        cached_row
            .narrative_summary
            .as_ref()
            .unwrap()
            .chars()
            .count(),
        240
    );
    assert!(cached_row.benchmark_pnl.is_some());
    assert!(cached_row.active_return.is_some());
}

#[tokio::test]
async fn ai_selloff_preset_and_stress_pack_average_the_same_episodes() {
    let deps = make_deps(
        Arc::new(MockMarketProvider::new()),
        Arc::new(InMemoryCache::new()),
    );
    let mut h = IndexMap::new();
    h.insert("AAPL".to_string(), 0.6);
    h.insert("MSFT".to_string(), 0.4);
    let book = Portfolio::new("Tech", "test", h, None).unwrap();

    let pack = compute_stress_pack(&deps, &book, None).await.unwrap();
    assert_eq!(pack.summary.n_historical_average, 1);
    assert_eq!(pack.summary.n_historical_median, 8);
    let row = pack
        .scenarios
        .iter()
        .find(|s| s.key == "ai_capex_unwind")
        .unwrap();
    assert_eq!(row.source, "historical_average");

    let replay = compute_events_replay(&deps, &book).await.unwrap();
    let losses: Vec<f64> = replay
        .per_event
        .iter()
        .filter(|e| row.analog_ids.contains(&e.event_id))
        .map(|e| e.replay_pnl)
        .collect();
    assert_eq!(losses.len(), row.analog_ids.len());
    let average = losses.iter().sum::<f64>() / losses.len() as f64;
    assert!((row.total_pnl - average).abs() < 1e-9);

    let preset = run_deterministic_preset_scenario(
        &deps,
        &RunDeterministicPresetRequest {
            sample_scenario_key: "ai_capex_unwind".to_string(),
            portfolio: book,
            portfolio_key: "custom".to_string(),
            market_date: None,
            position_quantities: None,
            portfolio_nav: None,
            reporting_currency: None,
            benchmark: None,
            language: SupportedLanguage::En,
            skip_cache: true,
        },
        &nami_core::traits::NoopProgress,
    )
    .await
    .unwrap();
    assert!((preset.portfolio_pnl.total_pnl - row.total_pnl).abs() < 1e-9);
    assert!(preset.factor_shocks[0].reasoning.contains("analog average"));
    assert!(preset.narrative.contains("empirical average"));
}

#[tokio::test]
async fn single_flight_serializes_same_key_allows_parallel_distinct_keys_and_handles_cap() {
    let sf = Arc::new(ScenarioSingleFlight::new());

    // 1. Same key serialized, computed once under double-check pattern, map cleaned up.
    let computed = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let sf_c = Arc::clone(&sf);
        let comp_c = Arc::clone(&computed);
        let bar_c = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            bar_c.wait().await;
            let guard = sf_c.acquire("same-key").await;
            assert!(guard.is_held());
            if comp_c.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(StdDuration::from_millis(25)).await;
                comp_c.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(computed.load(Ordering::SeqCst), 1);
    assert_eq!(sf.inflight_count(), 0);

    // 2. Distinct keys overlap concurrently without blocking each other.
    let overlap_barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&overlap_barrier);
    let b2 = Arc::clone(&overlap_barrier);
    let sf1 = Arc::clone(&sf);
    let sf2 = Arc::clone(&sf);
    let (r1, r2) = tokio::join!(
        async move {
            let _g = sf1.acquire("key-a").await;
            tokio::time::timeout(StdDuration::from_secs(2), b1.wait())
                .await
                .unwrap();
        },
        async move {
            let _g = sf2.acquire("key-b").await;
            tokio::time::timeout(StdDuration::from_secs(2), b2.wait())
                .await
                .unwrap();
        }
    );
    let _ = (r1, r2);
    assert_eq!(sf.inflight_count(), 0);

    // 3. Cancellation while awaiting lock still decrements refcount & prunes slot.
    let held_guard = sf.acquire("cancel-key").await;
    let sf_waiter = Arc::clone(&sf);
    let waiter = tokio::spawn(async move {
        let _g = sf_waiter.acquire("cancel-key").await;
    });
    tokio::time::sleep(StdDuration::from_millis(15)).await;
    waiter.abort();
    let _ = waiter.await;
    drop(held_guard);
    assert_eq!(sf.inflight_count(), 0);

    // 4. Max-keys cap degrades gracefully to unserialized (is_held == false).
    let tiny = ScenarioSingleFlight::with_max_keys(2);
    let g1 = tiny.acquire("k1").await;
    let g2 = tiny.acquire("k2").await;
    let g3 = tiny.acquire("k3").await;
    assert!(g1.is_held());
    assert!(g2.is_held());
    assert!(!g3.is_held());
    assert_eq!(tiny.inflight_count(), 2);
    drop((g1, g2, g3));
    assert_eq!(tiny.inflight_count(), 0);
}

#[tokio::test]
async fn japanese_language_is_threaded_and_uses_separate_cache_entry() {
    let market = Arc::new(MockMarketProvider::new());
    let cache = Arc::new(InMemoryCache::new());
    let deps = make_deps(market, cache.clone());

    let transport = Arc::new(DispatchGeminiTransport::standard(
        vec![
            "covid-crash-2020".to_string(),
            "lehman-gfc-2008".to_string(),
        ],
        vec![("SPY", -0.10)],
    ));
    let gemini = GeminiService::new(transport.clone(), &deps.config);

    let en_req = base_req(two_stock_portfolio(None), "custom");
    let mut ja_req = en_req.clone();
    ja_req.language = SupportedLanguage::Ja;

    let res_en = run_scenario(&deps, &gemini, &en_req, &NoopProgress)
        .await
        .unwrap();
    let res_ja = run_scenario(&deps, &gemini, &ja_req, &NoopProgress)
        .await
        .unwrap();

    assert_eq!(res_en.language, SupportedLanguage::En);
    assert_eq!(res_ja.language, SupportedLanguage::Ja);
    assert_eq!(cache.len(), 2);
    let captured = transport.captured();
    assert_eq!(captured.len(), 6);
    assert!(captured[3].user_message.contains("OUTPUT LANGUAGE"));
    assert!(captured[5].user_message.contains("OUTPUT LANGUAGE"));
}

#[tokio::test]
async fn nav_scalar_overlay_and_shock_validation_retry_and_backdated_adjust() {
    let market = Arc::new(MockMarketProvider::new());
    market
        .thin_factors
        .lock()
        .unwrap()
        .insert("XLC".to_string());
    let cache = Arc::new(InMemoryCache::new());
    let deps = make_deps(market.clone(), cache.clone());

    // Attempt 1 proposes physically impossible VIX (4.5 > 3.5 log bound), attempt 2 fixes it.
    let extract_attempt = Arc::new(AtomicUsize::new(0));
    let ea = Arc::clone(&extract_attempt);
    let transport = Arc::new(DispatchGeminiTransport::new(move |req| {
        if req.response_schema.is_none() {
            return Ok(GenerateContentResponse {
                text: Some("Analog-grounded retry narrative.".to_string()),
                ..Default::default()
            });
        }
        let props = req
            .response_schema
            .as_ref()
            .unwrap()
            .get("properties")
            .and_then(Value::as_object)
            .unwrap();
        if props.contains_key("selected_events") {
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "selected_events": [
                            {"event_id": "lehman-gfc-2008", "why_relevant": "a"},
                            {"event_id": "euro-crisis-2010", "why_relevant": "b"},
                            {"event_id": "taper-tantrum-2013", "why_relevant": "c"}
                        ],
                        "reasoning": "three pre-2018 analogs"
                    })
                    .to_string(),
                ),
                ..Default::default()
            });
        }
        if props.contains_key("factor_shocks") {
            let n = ea.fetch_add(1, Ordering::SeqCst);
            let vix_shock = if n == 0 { 4.5 } else { 0.55 };
            if n > 0 {
                assert!(req
                    .user_message
                    .contains("YOUR PREVIOUS PROPOSAL HAD THESE ISSUES"));
            }
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "factor_shocks": [
                            {"factor": "SPY", "shock": -0.14, "reasoning": "spy"},
                            {"factor": "VIX", "shock": vix_shock, "reasoning": "vix"},
                            {"factor": "XLC", "shock": -0.05, "reasoning": "vintage dropped"}
                        ],
                        "periphery_shocks": [],
                        "narrative": "echo"
                    })
                    .to_string(),
                ),
                ..Default::default()
            });
        }
        unreachable!()
    }));
    let gemini = GeminiService::new(transport, &deps.config);

    let mut req = base_req(two_stock_portfolio(None), "custom");
    req.market_date = Some(d(2018, 6, 1));
    req.portfolio_nav = Some(250_000.0);

    let res = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap();
    assert_eq!(extract_attempt.load(Ordering::SeqCst), 2);
    assert_eq!(res.portfolio_nav, Some(250_000.0));
    assert_eq!(res.reporting_currency.as_deref(), Some("USD"));

    let key = compute_scenario_cache_key(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        req.market_date,
        None,
        None,
        req.language,
    )
    .unwrap();
    let stored = cache.get_sync(&key).unwrap();
    assert!(stored["portfolio_nav"].is_null());

    // Backdated adjustment must refetch with `end = 2018-06-02` and handle dropped XLC cleanly.
    let calls_before_adj = market.weekly_calls.lock().unwrap().len();
    let mut adj_ov = IndexMap::new();
    adj_ov.insert("SPY".to_string(), -0.14);
    adj_ov.insert("VIX".to_string(), 0.0);
    adj_ov.insert("XLC".to_string(), 0.0);
    let adj = adjust_scenario_shocks(
        &deps,
        &gemini,
        &AdjustScenarioRequest {
            cache_key: key,
            overrides: Some(adj_ov),
            adjustment_text: None,
            benchmark: None,
        },
    )
    .await
    .unwrap();
    {
        let calls = market.weekly_calls.lock().unwrap();
        let adj_calls = &calls[calls_before_adj..];
        assert!(adj_calls.len() >= 2);
        assert!(adj_calls.iter().all(|c| c.end == Some(d(2018, 6, 2))));
    }
    assert_eq!(adj.adjustment_history.len(), 1);

    // Clear pre-2019 thin-factor simulation for live covariance test.
    market.thin_factors.lock().unwrap().clear();

    // Explicit-exposure shock completion skips portfolio beta fetch entirely.
    let mut anchors = IndexMap::new();
    anchors.insert("SPY".to_string(), -0.10);
    let mut exp = IndexMap::new();
    exp.insert("SPY".to_string(), 1.2);
    let comp = compute_shock_completion(&deps, &anchors, 4.0, Some(&exp), None, None)
        .await
        .unwrap();
    assert!((comp.anchored_pnl.unwrap() - (-0.12)).abs() < 1e-12);
}

#[tokio::test]
async fn second_pass_audit_vintage_anchors_macro_template_and_fallback_basis() {
    // 1. Pre-launch canonical factor (XLC) is dropped cleanly on backdated completion,
    //    while genuinely unknown factor keys still fail closed with Validation.
    let market = Arc::new(MockMarketProvider::new());
    let cache = Arc::new(InMemoryCache::new());
    let deps = make_deps(market.clone(), cache);
    market
        .thin_factors
        .lock()
        .unwrap()
        .insert("XLC".to_string());

    let mut vintage_anchors = IndexMap::new();
    vintage_anchors.insert("SPY".to_string(), -0.10);
    vintage_anchors.insert("XLC".to_string(), -0.12);
    let comp = compute_shock_completion(
        &deps,
        &vintage_anchors,
        4.0,
        None,
        None,
        Some(d(2018, 6, 1)),
    )
    .await
    .unwrap();
    assert!(comp.anchors.contains_key("SPY"));
    assert!(!comp.anchors.contains_key("XLC"));

    let mut bad_anchors = IndexMap::new();
    bad_anchors.insert("SPY".to_string(), -0.10);
    bad_anchors.insert("NOT_A_FACTOR".to_string(), -0.05);
    let err = compute_shock_completion(&deps, &bad_anchors, 4.0, None, None, Some(d(2018, 6, 1)))
        .await
        .unwrap_err();
    assert!(matches!(err, NamiError::Validation(_)));

    // 2. extract_macro_template uses explicit LLM factor_shocks directly (never
    //    overwritten by advisory shock_completion).
    let v15_payload = json!({
        "factor_shocks": [
            {"factor": "SPY", "shock": -0.10, "reasoning": "a"},
            {"factor": "XLK", "shock": -0.14, "reasoning": "b"},
            {"factor": "VIX", "shock": 0.0, "reasoning": "removed"}
        ],
        "shock_completion": {
            "completed_shocks": {"SPY": -0.10, "XLK": -0.13, "TNX": -0.004}
        },
        "selected_event_ids": ["covid-crash-2020"],
        "narrative": "Stress narrative"
    });
    let tpl = extract_macro_template(&v15_payload).unwrap();
    assert_eq!(tpl.shocks.len(), 2);
    assert!((tpl.shocks["XLK"] - (-0.14)).abs() < 1e-12);
    assert!(!tpl.shocks.contains_key("TNX"));

    // 3a. Direct relative-basis pricing eliminates SPY double-counting and
    //     zero-holes while preserving exact directional exposure reconciliation.
    market.thin_factors.lock().unwrap().clear();
    let portfolio = two_stock_portfolio(None);
    let (factor_returns, factor_history) = deps
        .warm_cache
        .get_factor_returns_with_history(deps.config.beta_lookback_weeks, deps.market.as_ref())
        .await
        .unwrap();
    let ticker_prices = deps
        .market
        .fetch_weekly_prices(
            &portfolio.market_tickers(),
            None,
            None,
            Some(deps.config.beta_lookback_weeks),
        )
        .await
        .unwrap();
    let ticker_returns = ticker_prices.pct_change_weekly();
    let model = fit_book_model_in_relative_basis(
        &portfolio,
        &deps.config,
        &factor_returns,
        &ticker_returns,
    )
    .unwrap();

    let mut sparse_abs = IndexMap::new();
    sparse_abs.insert("SPY".to_string(), -0.10);
    sparse_abs.insert("XLK".to_string(), -0.14);
    sparse_abs.insert("TNX".to_string(), 0.008);

    let direct = portfolio_pnl_direct_relative(
        &portfolio,
        &model.betas_rel,
        &model.basis,
        &sparse_abs,
        None,
        factor_history.as_ref(),
        None,
        0.0,
        4.0,
    )
    .unwrap();
    let dot_direct: f64 = sparse_abs
        .iter()
        .map(|(f, &s)| {
            direct
                .effective_anchor_exposures
                .get(f)
                .copied()
                .unwrap_or(0.0)
                * s
        })
        .sum();
    assert!(
        (direct.pnl.total_pnl - dot_direct).abs() < 1e-12,
        "direct total ({}) must equal exact sparse anchor exposure dot product ({})",
        direct.pnl.total_pnl,
        dot_direct
    );

    // 3b. For a full 28-factor vector, relative-basis pricing and betas_to_absolute
    //     pricing are algebraically identical to machine precision.
    let mut full_abs = IndexMap::new();
    for (idx, col) in factor_returns.columns.iter().enumerate() {
        let shock = if col == "SPY" {
            -0.10
        } else if col == "TNX" {
            0.008
        } else {
            -0.08 - 0.002 * (idx as f64)
        };
        full_abs.insert(col.clone(), shock);
    }
    let full_rel = model.basis.to_relative(&full_abs).unwrap();
    let pnl_rel = portfolio_pnl(&portfolio, &model.betas_rel, &full_rel, None, None).unwrap();
    let betas_abs = model.basis.betas_to_absolute(&model.betas_rel);
    let pnl_abs = portfolio_pnl(
        &portfolio,
        &betas_abs,
        &full_abs,
        None,
        factor_history.as_ref(),
    )
    .unwrap();
    assert!(
        (pnl_rel.total_pnl - pnl_abs.total_pnl).abs() < 1e-12,
        "full-vector absolute pricing ({}) must match relative-basis pricing ({})",
        pnl_abs.total_pnl,
        pnl_rel.total_pnl
    );
}

#[test]
fn deterministic_preset_cache_key_is_invariant_to_llm_model_and_thinking_config() {
    let cfg_a = Config {
        vertex_model_id: "gemini-model-a".to_string(),
        structured_thinking_level: Some("LOW".to_string()),
        selection_thinking_level: Some("MEDIUM".to_string()),
        ..Config::default()
    };

    let cfg_b = Config {
        vertex_model_id: "gemini-model-b".to_string(),
        structured_thinking_level: Some("HIGH".to_string()),
        selection_thinking_level: None,
        ..Config::default()
    };

    let mut holdings = IndexMap::new();
    holdings.insert("SPY".to_string(), 0.6);
    holdings.insert("TLT".to_string(), 0.4);
    let dt = Some(NaiveDate::from_ymd_opt(2026, 3, 20).unwrap());

    let k_a = compute_deterministic_preset_cache_key(
        "us_china_tariffs",
        "tech_growth",
        &holdings,
        &cfg_a,
        dt,
        None,
        SupportedLanguage::En,
    )
    .unwrap();
    let k_b = compute_deterministic_preset_cache_key(
        "us_china_tariffs",
        "tech_growth",
        &holdings,
        &cfg_b,
        dt,
        None,
        SupportedLanguage::En,
    )
    .unwrap();
    assert_eq!(k_a, k_b);
}

#[tokio::test]
async fn an_unreadable_saved_result_is_recomputed() {
    let cache = Arc::new(ConfigurableCache::new(true));
    let deps = make_deps(Arc::new(MockMarketProvider::new()), cache.clone());
    let transport = Arc::new(DispatchGeminiTransport::standard(
        vec![
            "covid-crash-2020".to_string(),
            "lehman-gfc-2008".to_string(),
        ],
        vec![("SPY", -0.14)],
    ));
    let gemini = GeminiService::new(transport.clone(), &deps.config);
    let req = base_req(two_stock_portfolio(None), "custom");
    let first = run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .unwrap();
    let key = compute_scenario_cache_key(
        &req.scenario_text,
        &req.portfolio_key,
        &req.portfolio.holdings,
        &deps.config,
        Some(first.market_date),
        None,
        None,
        SupportedLanguage::En,
    )
    .unwrap();
    let broken = json!({"written_by": "another build"});
    cache.put_json(&key, &broken).await.unwrap();
    deps.warm_cache.put_hot_scenario(&key, broken);
    let calls = transport.call_count();
    run_scenario(&deps, &gemini, &req, &NoopProgress)
        .await
        .expect("recomputed");
    assert!(transport.call_count() > calls);
}

#[tokio::test]
async fn a_failed_background_step_stops_the_run_before_the_next_paid_call() {
    let failed: AbortOnDrop<Result<u8>> = AbortOnDrop::new(tokio::spawn(async {
        Err(NamiError::Unavailable("no prices".to_string()))
    }));
    let working: AbortOnDrop<Result<u8>> = AbortOnDrop::new(tokio::spawn(async { Ok(7) }));
    tokio::time::sleep(StdDuration::from_millis(10)).await;
    assert!(matches!(
        failed.stop_if_failed("Test").await,
        Err(NamiError::Unavailable(_))
    ));
    let working = working.stop_if_failed("Test").await.unwrap();
    assert_eq!(working.join().await.unwrap().unwrap(), 7);
}

fn optimize_request(book: &Portfolio, benchmark: Option<&str>) -> OptimizePortfolioEngineRequest {
    OptimizePortfolioEngineRequest {
        portfolio: book.clone(),
        portfolio_key: "custom".to_string(),
        benchmark: benchmark.map(ToString::to_string),
        portfolio_nav: None,
        as_of_date: None,
        goal: OptimizationGoal::MinVolatility,
        book_mode: OptimizationBookMode::LongOnly,
        candidate_tickers: Vec::new(),
        max_weight: None,
        min_weight: None,
        max_gross_exposure: None,
        max_turnover: None,
        min_position_weight: 0.0,
        transaction_cost_bps: 0.0,
        risk_aversion: None,
        factor_bounds: IndexMap::new(),
        ticker_bounds: IndexMap::new(),
        locked_tickers: Vec::new(),
        excluded_tickers: Vec::new(),
        max_stress_loss: None,
        stress_scenario_keys: Vec::new(),
        custom_stress_shocks: None,
        views: Vec::new(),
        include_frontier: false,
    }
}

/// The snapshot that each free calculation names as its data source.
async fn named_snapshots(
    deps: &ScenarioEngineDeps,
    book: &Portfolio,
) -> [(&'static str, Option<String>); 6] {
    let profile = compute_book_profile(deps, book).await.unwrap();
    let replay = compute_events_replay(deps, book).await.unwrap();
    let pack = compute_stress_pack(deps, book, None).await.unwrap();
    let risk = compute_book_risk_analytics(deps, book, "USD", None, None, 1.0)
        .await
        .unwrap();
    let reverse = compute_book_reverse_stress(
        deps,
        book,
        "USD",
        None,
        None,
        Some(0.2),
        None,
        4.0,
        &[],
        None,
    )
    .await
    .unwrap();
    let optimized = optimize_portfolio(deps, &optimize_request(book, None), &NoopProgress)
        .await
        .unwrap();
    [
        ("profile", profile.run_manifest),
        ("events replay", replay.run_manifest),
        ("stress pack", pack.run_manifest),
        ("risk", risk.run_manifest),
        ("reverse stress", reverse.run_manifest),
        ("optimizer", optimized.run_manifest),
    ]
    .map(|(name, manifest)| (name, manifest.unwrap().curated_snapshot_as_of))
}

#[tokio::test]
async fn results_name_the_source_their_model_was_fitted_on() {
    let (deps, store) = make_deps_with_snapshot(Arc::new(MockMarketProvider::new())).await;
    let book = two_stock_portfolio(None);

    let healthy = break_snapshot_returns(&store);
    for (calculation, snapshot) in named_snapshots(&deps, &book).await {
        assert_eq!(snapshot, None, "{calculation} was calculated on live data");
    }

    repair_snapshot(&deps, &store, healthy);
    for (calculation, snapshot) in named_snapshots(&deps, &book).await {
        assert_eq!(
            snapshot,
            Some(snapshot_as_of()),
            "{calculation} was calculated on the snapshot"
        );
    }
}

#[tokio::test]
async fn a_model_fitted_on_live_data_gives_way_to_the_snapshot() {
    let market = Arc::new(MockMarketProvider::new());
    let (deps, store) = make_deps_with_snapshot(market.clone()).await;
    let book = two_stock_portfolio(None);
    let exposures = |deps: ScenarioEngineDeps| {
        let book = book.clone();
        async move {
            compute_book_profile(&deps, &book)
                .await
                .unwrap()
                .factor_exposures
        }
    };

    let healthy = break_snapshot_returns(&store);
    let live = exposures(deps.clone()).await;
    let fetches = market.weekly_calls.lock().unwrap().len();
    assert_eq!(exposures(deps.clone()).await, live);
    assert_eq!(
        market.weekly_calls.lock().unwrap().len(),
        fetches,
        "without the snapshot, the kept model saves the second fetch"
    );

    repair_snapshot(&deps, &store, healthy);
    let (fresh_deps, _) = make_deps_with_snapshot(Arc::new(MockMarketProvider::new())).await;
    let from_snapshot = exposures(fresh_deps).await;
    assert_ne!(from_snapshot, live);
    assert_eq!(exposures(deps).await, from_snapshot);
}

#[test]
fn a_live_result_does_not_inherit_the_snapshot_of_its_valuation() {
    let holdings = two_stock_portfolio(None).holdings;
    let valuation = build_engine_run_manifest(
        None,
        "2026-12-21",
        None,
        "USD",
        None,
        Some("2026-12-24".to_string()),
        &holdings,
    );

    let risk = build_engine_run_manifest(
        None,
        "2026-12-21",
        Some(&valuation),
        "USD",
        None,
        None,
        &holdings,
    );

    assert_eq!(risk.curated_snapshot_as_of, None);
}

#[tokio::test]
async fn kept_benchmark_betas_only_serve_the_factor_returns_they_were_fitted_on() {
    let new_deps = || {
        make_deps(
            Arc::new(MockMarketProvider::new()),
            Arc::new(InMemoryCache::new()),
        )
    };
    let deps = new_deps();
    let (live, _) = deps
        .warm_cache
        .get_factor_returns_with_history(deps.config.beta_lookback_weeks, deps.market.as_ref())
        .await
        .unwrap();
    let mut other = live.clone();
    for value in other.rows.iter_mut().flatten() {
        *value *= SNAPSHOT_RETURNS_SCALE;
    }

    let betas = |deps: ScenarioEngineDeps, returns: TimeSeriesMatrix| async move {
        let basis = fit_equity_relative_basis(&returns).unwrap();
        fit_benchmark_betas_for_horizon(
            &deps,
            Some("URTH"),
            latest_market_date(),
            false,
            None,
            &returns,
            &basis,
        )
        .await
        .unwrap()
        .rows
    };
    let on_live = betas(deps.clone(), live.clone()).await;
    let on_other = betas(deps.clone(), other.clone()).await;
    assert_ne!(on_other, on_live);
    assert_eq!(on_other, betas(new_deps(), other.clone()).await);

    let scenario = run_deterministic_preset_scenario(
        &deps,
        &RunDeterministicPresetRequest {
            sample_scenario_key: "ai_capex_unwind".to_string(),
            portfolio: two_stock_portfolio(None),
            portfolio_key: "custom".to_string(),
            market_date: None,
            position_quantities: None,
            portfolio_nav: None,
            reporting_currency: None,
            benchmark: None,
            language: SupportedLanguage::En,
            skip_cache: true,
        },
        &NoopProgress,
    )
    .await
    .unwrap();
    let benchmark_pnl = |deps: ScenarioEngineDeps, returns: TimeSeriesMatrix| {
        let scenario = scenario.clone();
        async move {
            benchmark_overlay(scenario, Some("EFA"), &deps, Some(&returns), None)
                .await
                .benchmark_pnl
                .unwrap()
                .total_pnl
        }
    };
    let on_live = benchmark_pnl(deps.clone(), live).await;
    let on_other = benchmark_pnl(deps, other.clone()).await;
    assert_ne!(on_other, on_live);
    assert_eq!(on_other, benchmark_pnl(new_deps(), other).await);
}

#[tokio::test]
async fn repeating_an_optimization_reports_the_same_tracking_error() {
    let deps = make_deps(
        Arc::new(MockMarketProvider::new()),
        Arc::new(InMemoryCache::new()),
    );
    let request = optimize_request(&two_stock_portfolio(None), Some("URTH"));

    let first = optimize_portfolio(&deps, &request, &NoopProgress)
        .await
        .unwrap();
    let second = optimize_portfolio(&deps, &request, &NoopProgress)
        .await
        .unwrap();

    assert!(first.current.tracking_error.is_some());
    assert_eq!(second.current.tracking_error, first.current.tracking_error);
}
