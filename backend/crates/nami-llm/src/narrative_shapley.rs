//! Fixed-context narrative-Shapley attribution: decomposes a scenario into
//! `N ∈ [2, 4]` self-contained sub-narratives and computes the exact Shapley
//! value of each under `v(S) := total_pnl(run_scenario(" ".join(S)))`.
//!
//! Each subset pins the source scenario's `selected_event_ids` and uses the
//! analog-only narrative path (no Google Search re-grounding), eliminating
//! analog-selection and live-news drift across subsets.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::NaiveDate;
use futures_util::future::join_all;
use indexmap::IndexMap;
use tokio::sync::Semaphore;

use nami_core::errors::{NamiError, Result};
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{NarrativeContribution, NarrativeShapleyResult, ScenarioResult};
use nami_core::traits::{NoopProgress, ProgressSink};

use crate::decomposition::{decompose_scenario, DEFAULT_DECOMPOSITION_TTL_HOURS};
use crate::gemini_client::GeminiService;
use crate::scenario::{run_scenario, RunScenarioRequest, ScenarioEngineDeps};

fn factorial_f64(k: usize) -> f64 {
    (1..=k).map(|x| x as f64).product()
}

/// Pure exact Shapley calculation over a precomputed payoff map `mask -> v(S)`.
///
/// Expects `2 <= sub_narratives.len() <= 4` and a payoff entry for every
/// non-empty bitmask in `1..(1 << N)`. Empty-subset payoff `v(∅)` defaults to `0.0`.
pub fn compute_shapley_from_payoffs(
    sub_narratives: Vec<String>,
    subset_pnls: &HashMap<usize, f64>,
) -> Result<NarrativeShapleyResult> {
    let n = sub_narratives.len();
    if !(2..=4).contains(&n) {
        return Err(NamiError::Unavailable(format!(
            "Narrative Shapley requires 2-4 sub-narratives; got {n}: {sub_narratives:?}"
        )));
    }

    let total_subsets = 1usize << n;
    let mut payoffs = vec![0.0_f64; total_subsets];
    payoffs[0] = subset_pnls.get(&0).copied().unwrap_or(0.0);
    for (mask, slot) in payoffs.iter_mut().enumerate().skip(1) {
        let Some(&pnl) = subset_pnls.get(&mask) else {
            return Err(NamiError::Internal(format!(
                "Missing subset payoff for bitmask {mask:0n$b}"
            )));
        };
        *slot = pnl;
    }

    let full_pnl = payoffs[total_subsets - 1];
    let n_fact = factorial_f64(n);
    let mut phis = Vec::with_capacity(n);

    for i in 0..n {
        let bit = 1usize << i;
        let mut phi = 0.0_f64;
        for s_mask in 0..total_subsets {
            if (s_mask & bit) != 0 {
                continue;
            }
            let s = s_mask.count_ones() as usize;
            let w = factorial_f64(s) * factorial_f64(n - s - 1) / n_fact;
            phi += w * (payoffs[s_mask | bit] - payoffs[s_mask]);
        }
        phis.push(phi);
    }

    // Normalize relative contributions by `max(|full_pnl|, sum_i |phi_i|)` so offsetting
    // themes whose net P&L is near zero never blow up to +/-4000% (identical to `phi / |full_pnl|`
    // whenever all themes share the same sign).
    let sum_abs_phi: f64 = phis.iter().map(|v| v.abs()).sum();
    let denom = full_pnl.abs().max(sum_abs_phi);
    let mut contributions = Vec::with_capacity(n);
    for (i, (text, phi)) in sub_narratives.iter().zip(phis).enumerate() {
        let relative = if denom > 0.0 { phi / denom } else { 0.0 };
        contributions.push(NarrativeContribution {
            narrative_index: i,
            narrative_text: text.clone(),
            shapley_value: phi,
            relative_contribution: relative,
        });
    }

    let mut ordered_pnls = IndexMap::with_capacity(total_subsets);
    for (mask, &pnl) in payoffs.iter().enumerate() {
        ordered_pnls.insert(format!("{mask:0n$b}"), pnl);
    }

    Ok(NarrativeShapleyResult {
        sub_narratives,
        contributions,
        subset_pnls: ordered_pnls,
        total_pnl: full_pnl,
        n_subsets_evaluated: total_subsets,
        headline_gap: None,
    })
}

/// Run all `2^N - 1` non-empty sub-narrative subsets with bounded concurrency,
/// compute exact Shapley values, and return a clone of `original_result` with
/// `narrative_shapley` attached.
pub async fn compute_narrative_shapley(
    deps: &ScenarioEngineDeps,
    gemini: &GeminiService,
    original_result: &ScenarioResult,
    market_date: NaiveDate,
    progress: &dyn ProgressSink,
    sub_narratives_override: Option<Vec<String>>,
) -> Result<ScenarioResult> {
    // Identical requests share one paid fan-out: the second finds every subset already cached.
    let flight_key = format!(
        "decompose_{}",
        nami_core::hashing::sha256_hex_16(&format!(
            "{}|{}|{:?}|{}|{market_date}|{sub_narratives_override:?}",
            original_result.scenario_text,
            original_result.portfolio_key,
            original_result.portfolio_holdings,
            original_result.language.as_str(),
        ))
    );
    let _in_flight = deps.single_flight.acquire(&flight_key).await;

    let sub_narratives = match sub_narratives_override {
        Some(subs) => subs,
        None => {
            decompose_scenario(
                &original_result.scenario_text,
                gemini,
                deps.decomposition_cache.as_ref(),
                market_date,
                &original_result.portfolio_key,
                &deps.config.vertex_model_id,
                original_result.language.as_str(),
                DEFAULT_DECOMPOSITION_TTL_HOURS,
            )
            .await?
        }
    };

    let n = sub_narratives.len();
    if !(2..=4).contains(&n) {
        return Err(NamiError::Unavailable(format!(
            "Narrative Shapley requires 2-4 sub-narratives; got {n}: {sub_narratives:?}"
        )));
    }

    let portfolio = Portfolio::new(
        original_result.portfolio_name.clone(),
        "reconstructed for narrative decomposition",
        original_result.portfolio_holdings.clone(),
        None,
    )?;

    let total_subsets = 1usize << n;
    let non_empty_count = total_subsets - 1;
    let max_workers = deps
        .config
        .narrative_shapley_max_workers
        .clamp(1, non_empty_count);

    let pinned_ids: Option<Vec<String>> = if original_result.selected_event_ids.is_empty() {
        None
    } else {
        Some(original_result.selected_event_ids.clone())
    };

    let mut subset_pnls: HashMap<usize, f64> = HashMap::with_capacity(total_subsets);
    subset_pnls.insert(0, 0.0);

    let language = original_result.language;
    let semaphore = Arc::new(Semaphore::new(max_workers));
    let completed = Arc::new(AtomicUsize::new(0));

    let futures = (1..total_subsets).map(|mask| {
        let sem = Arc::clone(&semaphore);
        let done_counter = Arc::clone(&completed);
        let subset_text = (0..n)
            .filter(|&i| (mask & (1usize << i)) != 0)
            .map(|i| sub_narratives[i].as_str())
            .collect::<Vec<_>>()
            .join(" ");

        let req = RunScenarioRequest {
            scenario_text: subset_text,
            portfolio: portfolio.clone(),
            portfolio_key: "custom".to_string(),
            market_date: Some(market_date),
            position_quantities: None,
            portfolio_nav: None,
            reporting_currency: None,
            benchmark: None,
            pinned_event_ids: pinned_ids.clone(),
            language,
            skip_cache: false,
        };

        async move {
            let _permit = sem.acquire_owned().await.map_err(|e| {
                NamiError::Internal(format!("Narrative Shapley semaphore closed: {e}"))
            })?;
            let sub_res = run_scenario(deps, gemini, &req, &NoopProgress).await?;
            let done = done_counter.fetch_add(1, Ordering::AcqRel) + 1;
            progress.subset(done, non_empty_count);
            Ok::<(usize, f64), NamiError>((mask, sub_res.portfolio_pnl.total_pnl))
        }
    });

    for item in join_all(futures).await {
        let (mask, pnl) = item?;
        subset_pnls.insert(mask, pnl);
    }

    let mut nsr = compute_shapley_from_payoffs(sub_narratives, &subset_pnls)?;
    nsr.headline_gap = Some(nsr.total_pnl - original_result.portfolio_pnl.total_pnl);
    let mut augmented = original_result.clone();
    augmented.narrative_shapley = Some(nsr);
    Ok(augmented)
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::{json, Value};

    use nami_core::schemas::{
        AnalogSelection, Citation, FactorShock, NarrativeMode, PeripheryShock, PortfolioPnL,
        SupportedLanguage,
    };
    use nami_core::traits::GenerateContentResponse;
    use nami_data::InMemoryCache;

    use crate::scenario::test_support::{
        make_deps, two_stock_portfolio, DispatchGeminiTransport, MockMarketProvider,
        RecordingProgress,
    };

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn base_result() -> ScenarioResult {
        let portfolio = two_stock_portfolio(None);
        let mut by_factor = IndexMap::new();
        by_factor.insert("SPY".to_string(), -0.05);
        let mut by_ticker_factor = IndexMap::new();
        by_ticker_factor.insert("AAPL".to_string(), -0.03);
        by_ticker_factor.insert("MSFT".to_string(), -0.02);
        let mut by_ticker_periph = IndexMap::new();
        by_ticker_periph.insert("AAPL".to_string(), 0.0);
        by_ticker_periph.insert("MSFT".to_string(), 0.0);

        ScenarioResult {
            scenario_text: "Rates spike and tech multiples compress".to_string(),
            market_date: d(2026, 5, 25),
            portfolio_key: "custom".to_string(),
            portfolio_name: portfolio.name,
            portfolio_holdings: portfolio.holdings,
            analogs_selected: vec![
                AnalogSelection {
                    event_id: "covid-crash-2020".to_string(),
                    why_relevant: "stress".to_string(),
                },
                AnalogSelection {
                    event_id: "lehman-gfc-2008".to_string(),
                    why_relevant: "credit".to_string(),
                },
            ],
            factor_shocks: vec![FactorShock {
                factor: "SPY".to_string(),
                shock: -0.05,
                reasoning: "r".to_string(),
            }],
            periphery_shocks: vec![PeripheryShock {
                ticker: "AAPL".to_string(),
                shock: 0.0,
                reasoning: "r".to_string(),
            }],
            narrative: "Combined narrative.".to_string(),
            citations: vec![Citation {
                url: "https://example.org".to_string(),
                title: Some("Example".to_string()),
                snippet: None,
                grounding_metadata: None,
            }],
            factor_envelope: IndexMap::new(),
            portfolio_pnl: PortfolioPnL {
                total_pnl: -0.05,
                by_factor_naive: by_factor,
                by_factor_conditional_shapley: None,
                by_factor_conditional_shapley_explicit: None,
                by_factor_conditional_shapley_grouped: None,
                by_ticker_factor: by_ticker_factor.clone(),
                by_ticker_periphery: by_ticker_periph,
                by_ticker_total: by_ticker_factor,
            },
            narrative_shapley: None,
            adjustment_history: Vec::new(),
            risk_diagnostics: Vec::new(),
            regression_quality: None,
            analog_event_returns: None,
            analog_replay: None,
            pnl_uncertainty: None,
            severity_ladder: None,
            requested_as_of_date: Some(d(2026, 5, 25)),
            narrative_mode: NarrativeMode::Grounded,
            selected_event_ids: vec![
                "covid-crash-2020".to_string(),
                "lehman-gfc-2008".to_string(),
            ],
            portfolio_nav: None,
            reporting_currency: None,
            position_quantities: None,
            position_values: None,
            mark_prices: None,
            price_date_by_ticker: None,
            fx_rates: None,
            fx_date_by_currency: None,
            benchmark_ticker: None,
            benchmark_pnl: None,
            active_return: None,
            language: SupportedLanguage::En,
            shock_completion: None,
        }
    }

    #[test]
    fn pure_shapley_satisfies_efficiency_symmetry_and_bitmask_keys() {
        // N = 3 non-additive game matching Python `test_narrative_shapley_efficiency_with_mocked_runner`.
        let subs = vec!["A.".to_string(), "B.".to_string(), "C.".to_string()];
        let mut payoffs = HashMap::new();
        payoffs.insert(0, 0.0);
        payoffs.insert(1, -0.01);
        payoffs.insert(2, -0.02);
        payoffs.insert(3, -0.04);
        payoffs.insert(4, -0.03);
        payoffs.insert(5, -0.05);
        payoffs.insert(6, -0.06);
        payoffs.insert(7, -0.10);

        let nsr = compute_shapley_from_payoffs(subs, &payoffs).unwrap();
        assert_eq!(nsr.n_subsets_evaluated, 8);
        assert!((nsr.total_pnl - (-0.10)).abs() < 1e-12);
        let sum_phi: f64 = nsr.contributions.iter().map(|c| c.shapley_value).sum();
        assert!((sum_phi - (-0.10)).abs() < 1e-12);

        let keys: Vec<&str> = nsr.subset_pnls.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["000", "001", "010", "011", "100", "101", "110", "111"]
        );
        assert_eq!(nsr.subset_pnls["000"], 0.0);
        assert_eq!(nsr.subset_pnls["111"], -0.10);

        // N = 2 symmetry game.
        let sym_subs = vec!["X.".to_string(), "Y.".to_string()];
        let mut sym_payoffs = HashMap::new();
        sym_payoffs.insert(1, -0.03);
        sym_payoffs.insert(2, -0.03);
        sym_payoffs.insert(3, -0.05);
        let sym = compute_shapley_from_payoffs(sym_subs, &sym_payoffs).unwrap();
        assert!((sym.contributions[0].shapley_value - (-0.025)).abs() < 1e-12);
        assert!((sym.contributions[1].shapley_value - (-0.025)).abs() < 1e-12);
        assert!((sym.contributions[0].relative_contribution - (-0.5)).abs() < 1e-12);
        let sym_keys: Vec<&str> = sym.subset_pnls.keys().map(String::as_str).collect();
        assert_eq!(sym_keys, vec!["00", "01", "10", "11"]);

        // Offsetting themes (net near zero): relative_contribution stays bounded in [-1, 1].
        let off_subs = vec!["Tailwind.".to_string(), "Headwind.".to_string()];
        let mut off_payoffs = HashMap::new();
        off_payoffs.insert(1, 0.10);
        off_payoffs.insert(2, -0.099);
        off_payoffs.insert(3, 0.001);
        let off = compute_shapley_from_payoffs(off_subs, &off_payoffs).unwrap();
        for c in &off.contributions {
            assert!(
                c.relative_contribution.abs() <= 1.0 + 1e-12,
                "unbounded relative_contribution: {}",
                c.relative_contribution
            );
        }
    }

    #[tokio::test]
    async fn end_to_end_narrative_shapley_pins_analogs_reports_progress_and_preserves_efficiency() {
        let market = Arc::new(MockMarketProvider::new());
        let cache = Arc::new(InMemoryCache::new());
        let deps = make_deps(market, cache);

        // Dynamic transport: distinguishes sub-narratives by text so each subset gets a distinct shock.
        let transport = Arc::new(DispatchGeminiTransport::new(|req| {
            assert!(
                !req.use_google_search,
                "pinned narrative-Shapley subsets must use analog_only (no Google Search)"
            );
            if req.response_schema.is_none() {
                // Analog-grounded narrative: echo snippet of user message so extraction knows which subset ran.
                let has_rates = req.user_message.contains("Rates spike");
                let has_tech = req.user_message.contains("Tech sells off");
                let text = format!("Subset narrative rates={has_rates} tech={has_tech}");
                return Ok(GenerateContentResponse {
                    text: Some(text),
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
                panic!(
                    "select_analogs must NOT be called when source selected_event_ids are pinned"
                );
            }
            if props.contains_key("sub_narratives") {
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "sub_narratives": ["Rates spike.", "Tech sells off."]
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }
            if props.contains_key("factor_shocks") {
                let has_rates = req.user_message.contains("rates=true");
                let has_tech = req.user_message.contains("tech=true");
                let spy_shock = match (has_rates, has_tech) {
                    (true, false) => -0.06,
                    (false, true) => -0.10,
                    (true, true) => -0.18, // non-additive interaction
                    (false, false) => 0.0,
                };
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "factor_shocks": [
                                {"factor": "SPY", "shock": spy_shock, "reasoning": "subset shock"}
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
        let gemini = GeminiService::new(transport.clone(), &deps.config);
        let original = base_result();
        let progress = RecordingProgress::default();

        // Exercise full decompose -> 3 subsets -> Shapley pipeline (no override).
        let augmented =
            compute_narrative_shapley(&deps, &gemini, &original, d(2026, 5, 25), &progress, None)
                .await
                .unwrap();

        let nsr = augmented.narrative_shapley.as_ref().unwrap();
        assert_eq!(nsr.sub_narratives, vec!["Rates spike.", "Tech sells off."]);
        assert_eq!(nsr.n_subsets_evaluated, 4);
        assert_eq!(nsr.contributions.len(), 2);
        let keys: Vec<&str> = nsr.subset_pnls.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["00", "01", "10", "11"]);
        assert_eq!(nsr.subset_pnls["00"], 0.0);

        // Efficiency axiom: phi_0 + phi_1 == v({0, 1}) == total_pnl.
        let sum_phi: f64 = nsr.contributions.iter().map(|c| c.shapley_value).sum();
        assert!((sum_phi - nsr.total_pnl).abs() < 1e-12);
        assert!((nsr.total_pnl - nsr.subset_pnls["11"]).abs() < 1e-12);
        // Tech (-0.10) has larger magnitude contribution than Rates (-0.06).
        assert!(
            nsr.contributions[1].shapley_value.abs() > nsr.contributions[0].shapley_value.abs()
        );

        // Progress callbacks: (1, 3), (2, 3), (3, 3).
        assert_eq!(
            *progress.subsets.lock().unwrap(),
            vec![(1, 3), (2, 3), (3, 3)]
        );
        // 1 decomposition call + 3 subsets * (analog_grounded_narrative + extract_structured_shocks) = 7 calls.
        assert_eq!(transport.call_count(), 7);
        // Original fields preserved unchanged.
        assert_eq!(augmented.narrative, original.narrative);
        assert_eq!(augmented.citations, original.citations);
    }

    #[tokio::test]
    async fn narrative_shapley_rejects_out_of_range_sub_narrative_counts() {
        let market = Arc::new(MockMarketProvider::new());
        let deps = make_deps(market, Arc::new(InMemoryCache::new()));
        let transport = Arc::new(DispatchGeminiTransport::standard(vec![], vec![]));
        let gemini = GeminiService::new(transport, &deps.config);
        let original = base_result();

        let err1 = compute_narrative_shapley(
            &deps,
            &gemini,
            &original,
            d(2026, 5, 25),
            &NoopProgress,
            Some(vec!["only one".to_string()]),
        )
        .await
        .unwrap_err();
        assert!(matches!(err1, NamiError::Unavailable(_)));
        assert!(err1.to_string().contains("2-4"));

        let err5 = compute_narrative_shapley(
            &deps,
            &gemini,
            &original,
            d(2026, 5, 25),
            &NoopProgress,
            Some(vec![
                "a".into(),
                "b".into(),
                "c".into(),
                "d".into(),
                "e".into(),
            ]),
        )
        .await
        .unwrap_err();
        assert!(matches!(err5, NamiError::Unavailable(_)));
        assert!(err5.to_string().contains("2-4"));
    }

    #[test]
    fn compute_narrative_shapley_future_is_natively_send() {
        fn assert_send<T: Send>(_: &T) {}

        let market = Arc::new(MockMarketProvider::new());
        let deps = make_deps(market, Arc::new(InMemoryCache::new()));
        let transport = Arc::new(DispatchGeminiTransport::standard(vec![], vec![]));
        let gemini = GeminiService::new(transport, &deps.config);
        let original = base_result();

        let fut = compute_narrative_shapley(
            &deps,
            &gemini,
            &original,
            d(2026, 5, 25),
            &NoopProgress,
            None,
        );
        assert_send(&fut);
    }

    #[test]
    fn compute_narrative_shapley_is_tokio_spawnable() {
        fn assert_spawnable<F: std::future::Future + Send + 'static>(_: F) {}

        let market = Arc::new(MockMarketProvider::new());
        let deps = make_deps(market, Arc::new(InMemoryCache::new()));
        let transport = Arc::new(DispatchGeminiTransport::standard(vec![], vec![]));
        let gemini = GeminiService::new(transport, &deps.config);
        let original = base_result();

        assert_spawnable(async move {
            let _ = compute_narrative_shapley(
                &deps,
                &gemini,
                &original,
                d(2026, 5, 25),
                &NoopProgress,
                None,
            )
            .await;
        });
    }
}
