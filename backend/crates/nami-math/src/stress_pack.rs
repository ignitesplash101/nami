use std::collections::HashSet;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use nami_core::errors::{NamiError, Result};
use nami_core::events::HistoricalEvent;
use nami_core::matrix::{BetaMatrix, CovarianceMatrix, EventReturnsMatrix};
use nami_core::portfolio::Portfolio;
use nami_core::samples::{
    scenario_fallback_blend, scenario_fallback_events, scenario_fallback_tags, FallbackBlend,
    RECOVERY_EVENT_IDS,
};
use nami_core::schemas::{
    ImpliedFactorImpact, ShockCompletionResponse, StressPackDriver, StressPackHoldingImpact,
    StressPackResponse, StressPackScenarioRow, StressPackSummary,
};
use nami_core::universe::{factor_unit_for_column, FactorReturnUnit};

use crate::completion::{
    classify_plausibility, classify_plausibility_student_t, complete_shocks_at_horizon,
    conditional_shock_tensions, mahalanobis_distance, RelativeBasis, DEFAULT_STUDENT_T_NU,
};
use crate::envelope::linear_quantile;

/// Resolved shock vector for one curated scenario inside a Stress Pack run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StressScenarioSpec {
    pub key: String,
    pub name: String,
    pub text: String,
    pub source: String,
    pub shocks: IndexMap<String, f64>,
    pub analog_ids: Vec<String>,
    pub narrative_summary: Option<String>,
}

/// Zero-LLM shock vector for a curated scenario that has no cached macro shocks.
#[derive(Debug, Clone, PartialEq)]
pub struct FallbackShocks {
    pub source: &'static str,
    pub shocks: IndexMap<String, f64>,
    pub analog_ids: Vec<String>,
}

/// Build the zero-LLM shock vector for `scenario_key` from its past episodes.
pub fn scenario_fallback_shocks(
    matrix: &EventReturnsMatrix,
    events: &IndexMap<String, HistoricalEvent>,
    scenario_key: &str,
    basis: &RelativeBasis,
) -> FallbackShocks {
    let tags = match scenario_fallback_tags(scenario_key) {
        [] => &["volatility"],
        tags => tags,
    };
    let preferred_ids = scenario_fallback_events(scenario_key);
    let blend = scenario_fallback_blend(scenario_key);
    let (shocks, analog_ids) = match blend {
        FallbackBlend::FactorMedian => {
            empirical_shocks_for_tags(matrix, events, tags, preferred_ids)
        }
        FallbackBlend::EpisodeAverage => {
            let (analog_ids, rows) = select_episodes(matrix, events, tags, preferred_ids);
            (average_episode_shocks(matrix, &rows, basis), analog_ids)
        }
    };
    FallbackShocks {
        source: blend.source(),
        shocks,
        analog_ids,
    }
}

/// Average whole episodes. A factor without data in an episode counts there the way pricing
/// counts it: equity factors follow the market, all others do not move.
fn average_episode_shocks(
    matrix: &EventReturnsMatrix,
    episode_rows: &[usize],
    basis: &RelativeBasis,
) -> IndexMap<String, f64> {
    let Some(market_idx) = matrix.factors.iter().position(|f| f == &basis.market) else {
        return IndexMap::new();
    };
    let episodes: Vec<&Vec<f64>> = episode_rows
        .iter()
        .map(|&ri| &matrix.rows[ri])
        .filter(|row| row[market_idx].is_finite())
        .collect();
    if episodes.is_empty() {
        return IndexMap::new();
    }
    let n = episodes.len() as f64;
    let market_move = episodes.iter().map(|row| row[market_idx]).sum::<f64>() / n;

    let mut shocks = IndexMap::new();
    for (fi, factor) in matrix.factors.iter().enumerate() {
        let loading = basis.loadings.get(factor).copied().unwrap_or(0.0);
        let own_moves: Vec<f64> = episodes
            .iter()
            .filter(|row| row[fi].is_finite())
            .map(|row| row[fi] - loading * row[market_idx])
            .collect();
        if !own_moves.is_empty() {
            let own_move = own_moves.iter().sum::<f64>() / n;
            shocks.insert(factor.clone(), loading * market_move + own_move);
        }
    }
    shocks
}

/// Pick a scenario's past episodes: the curated IDs present in `matrix`, otherwise events
/// matching `tags` outside recoveries. Returns their IDs and `matrix` row indices.
fn select_episodes(
    matrix: &EventReturnsMatrix,
    events: &IndexMap<String, HistoricalEvent>,
    tags: &[&str],
    preferred_event_ids: &[&str],
) -> (Vec<String>, Vec<usize>) {
    let index_set: HashSet<&str> = matrix.event_ids.iter().map(String::as_str).collect();
    let mut matched_ids: Vec<String> = preferred_event_ids
        .iter()
        .filter(|&&eid| index_set.contains(eid))
        .map(|&eid| eid.to_string())
        .collect();

    if matched_ids.is_empty() {
        let tag_set: HashSet<&str> = tags.iter().copied().collect();
        let recovery_set: HashSet<&str> = RECOVERY_EVENT_IDS.iter().copied().collect();
        for eid in &matrix.event_ids {
            if recovery_set.contains(eid.as_str()) {
                continue;
            }
            if let Some(ev) = events.get(eid) {
                if ev.tags.iter().any(|t| tag_set.contains(t.as_str())) {
                    matched_ids.push(eid.clone());
                }
            }
        }
    }

    let row_indices: Vec<usize> = if matched_ids.is_empty() {
        (0..matrix.event_ids.len()).collect()
    } else {
        matched_ids
            .iter()
            .filter_map(|id| matrix.event_ids.iter().position(|e| e == id))
            .collect()
    };
    (matched_ids, row_indices)
}

/// Derive median realized factor shocks across acute stress episodes.
///
/// Prefers explicit curated event IDs when present in `matrix`; otherwise falls back to
/// events matching `tags` while excluding recovery/rally episodes (`RECOVERY_EVENT_IDS`).
pub fn empirical_shocks_for_tags(
    matrix: &EventReturnsMatrix,
    events: &IndexMap<String, HistoricalEvent>,
    tags: &[&str],
    preferred_event_ids: &[&str],
) -> (IndexMap<String, f64>, Vec<String>) {
    let (matched_ids, row_indices) = select_episodes(matrix, events, tags, preferred_event_ids);

    let total_rows = row_indices.len();
    let spy_idx = matrix.factors.iter().position(|f| f == "SPY");
    let spy_median = spy_idx.and_then(|si| {
        let mut spy_vals: Vec<f64> = row_indices
            .iter()
            .map(|&ri| matrix.rows[ri][si])
            .filter(|v| v.is_finite())
            .collect();
        if spy_vals.is_empty() {
            return None;
        }
        spy_vals.sort_by(|a, b| a.total_cmp(b));
        linear_quantile(&spy_vals, 0.5)
    });

    let mut shocks = IndexMap::new();
    for (fi, factor) in matrix.factors.iter().enumerate() {
        let mut vals: Vec<f64> = row_indices
            .iter()
            .map(|&ri| matrix.rows[ri][fi])
            .filter(|v| v.is_finite())
            .collect();
        if vals.is_empty() {
            continue;
        }
        // Avoid mixing pre-launch missing rows with post-launch episodes into a
        // Frankenstein median (e.g., 1/3 style ETF coverage paired with a 3/3
        // SPY crash median creates artificial relative alpha in RelativeBasis).
        if total_rows >= 2 && vals.len() * 2 <= total_rows {
            continue;
        }
        vals.sort_by(|a, b| a.total_cmp(b));
        if let Some(med) = linear_quantile(&vals, 0.5) {
            if !med.is_finite() {
                continue;
            }
            // If an equity factor only covers a partial subset of crash episodes
            // and flips positive while the full-panel SPY median is deeply negative,
            // omit it so RelativeBasis tracks the market cleanly without phantom alpha.
            if total_rows >= 2
                && vals.len() < total_rows
                && factor != "SPY"
                && factor_unit_for_column(factor) == FactorReturnUnit::SimpleReturn
                && spy_median.is_some_and(|sm| sm < -0.05)
                && med > 0.0
            {
                continue;
            }
            shocks.insert(factor.clone(), med);
        }
    }

    (shocks, matched_ids)
}

/// Complete a partial shock vector via conditional Gaussian expectation and score joint
/// plausibility + precision-matrix leave-one-out tensions.
pub fn complete_and_score_shocks(
    anchors: &IndexMap<String, f64>,
    cov: &CovarianceMatrix,
    shrinkage_delta: f64,
    horizon_weeks: f64,
    exposures: Option<&IndexMap<String, f64>>,
) -> Result<ShockCompletionResponse> {
    if !horizon_weeks.is_finite() || horizon_weeks <= 0.0 || horizon_weeks > 156.0 {
        return Err(NamiError::Validation(format!(
            "horizon_weeks must be finite and within (0, 156]; got {horizon_weeks}"
        )));
    }

    let mut clean_anchors = IndexMap::new();
    for (factor, &val) in anchors {
        if !val.is_finite() {
            return Err(NamiError::Validation(format!(
                "Non-finite shock for factor '{factor}'"
            )));
        }
        match factor_unit_for_column(factor) {
            FactorReturnUnit::YieldChange => {
                if val.abs() > 0.25 {
                    return Err(NamiError::Validation(format!(
                        "Shock for '{factor}' ({:+.0} bps) exceeds ±2,500 bps sanity bound",
                        val * 10_000.0
                    )));
                }
            }
            FactorReturnUnit::SimpleReturn | FactorReturnUnit::LogReturn => {
                if val.abs() > 5.0 {
                    return Err(NamiError::Validation(format!(
                        "Shock for '{factor}' ({val:.2}) exceeds ±500% sanity bound"
                    )));
                }
            }
        }
        if val.abs() > 1e-12 {
            clean_anchors.insert(factor.clone(), val);
        }
    }

    if clean_anchors.is_empty() {
        return Err(NamiError::Validation(
            "Provide at least one non-zero anchor factor shock to complete.".to_string(),
        ));
    }

    let completion = complete_shocks_at_horizon(cov, &clean_anchors, horizon_weeks)?;
    let distance = mahalanobis_distance(cov, &clean_anchors, horizon_weeks)?;
    let (chi2_tail_prob, _) = classify_plausibility(distance, clean_anchors.len());
    let (student_t_tail_prob, band) =
        classify_plausibility_student_t(distance, clean_anchors.len(), DEFAULT_STUDENT_T_NU);
    let tensions = conditional_shock_tensions(cov, &clean_anchors, horizon_weeks)?;
    let tensioned_shocks = tensions
        .into_iter()
        .filter(|t| t.conditional_z.abs() >= 1.5)
        .take(6)
        .collect();

    let mut anchored_pnl = None;
    let mut completed_pnl = None;
    let mut completion_delta = None;
    let mut top_implied_impacts = Vec::new();

    if let Some(exp) = exposures {
        let a_pnl: f64 = clean_anchors
            .iter()
            .map(|(f, &s)| exp.get(f).copied().unwrap_or(0.0) * s)
            .sum();
        let c_pnl: f64 = completion
            .shocks
            .iter()
            .map(|(f, &s)| exp.get(f).copied().unwrap_or(0.0) * s)
            .sum();
        anchored_pnl = Some(a_pnl);
        completed_pnl = Some(c_pnl);
        completion_delta = Some(c_pnl - a_pnl);

        let mut impacts: Vec<ImpliedFactorImpact> = completion
            .implied
            .iter()
            .filter_map(|(f, &shock)| {
                let exposure = exp.get(f).copied().unwrap_or(0.0);
                let pnl_impact = exposure * shock;
                if pnl_impact.abs() > 1e-6 {
                    Some(ImpliedFactorImpact {
                        factor: f.clone(),
                        implied_shock: shock,
                        exposure,
                        pnl_impact,
                    })
                } else {
                    None
                }
            })
            .collect();
        impacts.sort_by(|a, b| b.pnl_impact.abs().total_cmp(&a.pnl_impact.abs()));
        impacts.truncate(8);
        top_implied_impacts = impacts;
    }

    Ok(ShockCompletionResponse {
        anchors: clean_anchors.clone(),
        completed_shocks: completion.shocks,
        implied_shocks: completion.implied,
        horizon_weeks,
        mahalanobis_distance: distance,
        dof: clean_anchors.len(),
        chi2_tail_prob,
        student_t_tail_prob: Some(student_t_tail_prob),
        tail_model: Some("student_t_5".to_string()),
        plausibility_band: band,
        shrinkage_delta,
        anchored_pnl,
        completed_pnl,
        completion_delta,
        top_implied_impacts,
        tensioned_shocks,
    })
}

/// Score a portfolio across all curated stress scenarios using one beta matrix
/// (optionally mapping each scenario's shock vector into a market-orthogonal `RelativeBasis`).
pub fn score_stress_pack_in_basis(
    portfolio: &Portfolio,
    betas: &BetaMatrix,
    basis: Option<&RelativeBasis>,
    scenarios: &[StressScenarioSpec],
    as_of: &str,
    benchmark_ticker: Option<&str>,
    benchmark_betas: Option<&BetaMatrix>,
) -> StressPackResponse {
    let exposures_map = betas.portfolio_exposures(&portfolio.holdings);
    let factor_cols = &betas.factors;
    let exp_vec: Vec<f64> = factor_cols
        .iter()
        .map(|f| exposures_map.get(f).copied().unwrap_or(0.0))
        .collect();
    let w_vec: Vec<f64> = betas
        .tickers
        .iter()
        .map(|t| portfolio.holdings.get(t).copied().unwrap_or(0.0))
        .collect();

    let bench_vec: Option<Vec<f64>> = benchmark_betas.and_then(|bb| {
        if bb.rows.is_empty() {
            return None;
        }
        let aligned: Vec<f64> = factor_cols
            .iter()
            .map(|f| {
                bb.factor_index(f)
                    .map(|fi| bb.rows[0][fi])
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0)
            })
            .collect();
        Some(aligned)
    });

    let mut rows = Vec::with_capacity(scenarios.len());
    let mut factor_worst_loss: IndexMap<String, f64> = IndexMap::new();
    let mut ticker_worst_loss: IndexMap<String, f64> = IndexMap::new();

    for spec in scenarios {
        let priced_map = if let Some(b) = basis {
            if spec.shocks.contains_key(&b.market) || b.loadings.is_empty() {
                b.to_relative(&spec.shocks)
                    .unwrap_or_else(|_| spec.shocks.clone())
            } else {
                spec.shocks.clone()
            }
        } else {
            spec.shocks.clone()
        };

        let shock_vec: Vec<f64> = factor_cols
            .iter()
            .map(|col| priced_map.get(col).copied().unwrap_or(0.0))
            .collect();

        let factor_contribs: Vec<f64> = exp_vec
            .iter()
            .zip(shock_vec.iter())
            .map(|(e, s)| e * s)
            .collect();
        let total_pnl: f64 = factor_contribs.iter().sum();

        // Map relative-basis contributions back onto absolute factor shocks so each
        // driver chip pairs its displayed absolute shock with its matching absolute
        // P&L contribution (exact identity: sum(display_contribs) == total_pnl).
        let mut display_contribs = factor_contribs.clone();
        if let Some(b) = basis {
            if spec.shocks.contains_key(&b.market) && !b.loadings.is_empty() {
                let m_shock = spec.shocks.get(&b.market).copied().unwrap_or(0.0);
                if let Some(m_idx) = factor_cols.iter().position(|c| c == &b.market) {
                    let mut spy_adjust = 0.0;
                    for (i, col) in factor_cols.iter().enumerate() {
                        if let Some(&gamma) = b.loadings.get(col) {
                            if let Some(&abs_s) = spec.shocks.get(col) {
                                display_contribs[i] = exp_vec[i] * abs_s;
                                spy_adjust += exp_vec[i] * gamma * m_shock;
                            }
                        }
                    }
                    display_contribs[m_idx] -= spy_adjust;
                }
            }
        }

        let per_ticker_pnl: Vec<f64> = betas
            .rows
            .iter()
            .enumerate()
            .map(|(ti, row)| {
                let ret: f64 = row.iter().zip(shock_vec.iter()).map(|(b, s)| b * s).sum();
                w_vec[ti] * ret
            })
            .collect();

        let mut top_drivers: Vec<StressPackDriver> = (0..factor_cols.len())
            .filter(|&i| display_contribs[i].abs() > 1e-6)
            .map(|i| StressPackDriver {
                factor: factor_cols[i].clone(),
                shock: spec
                    .shocks
                    .get(&factor_cols[i])
                    .copied()
                    .unwrap_or(shock_vec[i]),
                pnl: display_contribs[i],
            })
            .collect();
        top_drivers.sort_by(|a, b| b.pnl.abs().total_cmp(&a.pnl.abs()));
        top_drivers.truncate(4);

        let mut top_holdings: Vec<StressPackHoldingImpact> = (0..betas.tickers.len())
            .filter(|&i| per_ticker_pnl[i].abs() > 1e-6)
            .map(|i| StressPackHoldingImpact {
                ticker: betas.tickers[i].clone(),
                weight: w_vec[i],
                pnl: per_ticker_pnl[i],
            })
            .collect();
        top_holdings.sort_by(|a, b| a.pnl.total_cmp(&b.pnl));
        top_holdings.truncate(4);

        for (i, col) in factor_cols.iter().enumerate() {
            let c_val = display_contribs[i];
            let current = factor_worst_loss.get(col).copied().unwrap_or(0.0);
            if c_val < current {
                factor_worst_loss.insert(col.clone(), c_val);
            }
        }
        for (i, tk) in betas.tickers.iter().enumerate() {
            let t_val = per_ticker_pnl[i];
            let current = ticker_worst_loss.get(tk).copied().unwrap_or(0.0);
            if t_val < current {
                ticker_worst_loss.insert(tk.clone(), t_val);
            }
        }

        let (bench_pnl, active_return) = match &bench_vec {
            Some(bv) => {
                let bp: f64 = bv.iter().zip(shock_vec.iter()).map(|(b, s)| b * s).sum();
                (Some(bp), Some(total_pnl - bp))
            }
            None => (None, None),
        };

        let n_factors_shocked = spec
            .shocks
            .values()
            .filter(|&&s| s.is_finite() && s.abs() > 1e-12)
            .count();

        rows.push(StressPackScenarioRow {
            key: spec.key.clone(),
            name: spec.name.clone(),
            text: spec.text.clone(),
            source: spec.source.clone(),
            total_pnl,
            benchmark_pnl: bench_pnl,
            active_return,
            n_factors_shocked,
            analog_ids: spec.analog_ids.clone(),
            narrative_summary: spec.narrative_summary.clone(),
            top_drivers,
            top_holdings,
        });
    }

    rows.sort_by(|a, b| a.total_pnl.total_cmp(&b.total_pnl));

    let worst_row = rows.first();
    let best_row = rows.last();

    let most_fragile_factor = factor_worst_loss
        .iter()
        .min_by(|a, b| a.1.total_cmp(b.1))
        .map(|(k, _)| k.clone());
    let most_fragile_ticker = ticker_worst_loss
        .iter()
        .min_by(|a, b| a.1.total_cmp(b.1))
        .map(|(k, _)| k.clone());

    let avg_pnl = if rows.is_empty() {
        0.0
    } else {
        rows.iter().map(|r| r.total_pnl).sum::<f64>() / rows.len() as f64
    };
    let n_cached_macro = rows
        .iter()
        .filter(|r| r.source == "cached_macro_shocks")
        .count();
    let n_historical_average = rows
        .iter()
        .filter(|r| r.source == FallbackBlend::EpisodeAverage.source())
        .count();
    let n_historical_median = rows
        .iter()
        .filter(|r| r.source == FallbackBlend::FactorMedian.source())
        .count();

    StressPackResponse {
        portfolio_name: portfolio.name.clone(),
        as_of: as_of.to_string(),
        n_factors: factor_cols.len(),
        benchmark_ticker: if bench_vec.is_some() {
            benchmark_ticker.map(str::to_string)
        } else {
            None
        },
        summary: StressPackSummary {
            worst_scenario_key: worst_row.map(|r| r.key.clone()),
            worst_scenario_name: worst_row.map(|r| r.name.clone()),
            worst_pnl: worst_row.map(|r| r.total_pnl),
            best_scenario_key: best_row.map(|r| r.key.clone()),
            best_scenario_name: best_row.map(|r| r.name.clone()),
            best_pnl: best_row.map(|r| r.total_pnl),
            avg_pnl,
            most_fragile_factor,
            most_fragile_ticker,
            n_cached_macro,
            n_historical_median,
            n_historical_average,
        },
        scenarios: rows,
        run_manifest: None,
    }
}

/// Score a portfolio across all curated stress scenarios using one beta matrix.
pub fn score_stress_pack(
    portfolio: &Portfolio,
    betas: &BetaMatrix,
    scenarios: &[StressScenarioSpec],
    as_of: &str,
    benchmark_ticker: Option<&str>,
    benchmark_betas: Option<&BetaMatrix>,
) -> StressPackResponse {
    score_stress_pack_in_basis(
        portfolio,
        betas,
        None,
        scenarios,
        as_of,
        benchmark_ticker,
        benchmark_betas,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nami_core::events::load_events;
    use nami_core::samples::SAMPLE_SCENARIOS;

    #[test]
    fn empirical_shocks_excludes_recovery_events_on_tag_fallback() {
        let events = load_events().unwrap();
        let matrix = EventReturnsMatrix {
            event_ids: vec![
                "covid-crash-2020".into(),
                "covid-liquidity-2020".into(),
                "vaccine-rotation-2020".into(),
            ],
            factors: vec!["SPY".into()],
            rows: vec![vec![-0.34], vec![0.50], vec![0.12]],
        };
        let (shocks, used) = empirical_shocks_for_tags(&matrix, events, &["pandemic"], &[]);
        assert_eq!(used, vec!["covid-crash-2020"]);
        assert!((shocks["SPY"] - (-0.34)).abs() < 1e-12);
    }

    const EPISODE_FACTORS: [&str; 13] = [
        "SPY", "ACWI", "EFA", "XLK", "XLY", "XLP", "XLU", "MTUM", "QUAL", "VLUE", "VIX", "TNX",
        "DXY",
    ];

    /// Realized moves over each episode's window. Funds that had not launched are `NAN`.
    fn episode_row(event_id: &str) -> Vec<f64> {
        const NAN: f64 = f64::NAN;
        match event_id {
            "ai-capex-shock-2025" => vec![
                -0.0118, -0.0060, 0.0048, -0.0271, -0.0193, 0.0186, -0.0170, 0.0083, -0.0065,
                -0.0146, 0.1078, -0.0014, 0.0056,
            ],
            "dotcom-crash-2000" => vec![
                -0.0127, NAN, NAN, -0.2301, 0.1073, 0.2186, 0.0838, NAN, NAN, NAN, 0.1972, 0.0006,
                0.0508,
            ],
            "inflation-ukraine-2022" => vec![
                -0.2044, -0.2038, -0.1934, -0.2725, -0.3438, -0.0525, 0.0041, -0.2480, -0.2255,
                -0.1740, 0.5478, 0.0134, 0.0884,
            ],
            other => panic!("add the realized moves for '{other}' to this fixture"),
        }
    }

    fn ai_selloff_matrix() -> EventReturnsMatrix {
        let ids = scenario_fallback_events("ai_capex_unwind");
        EventReturnsMatrix {
            event_ids: ids.iter().map(|id| id.to_string()).collect(),
            factors: EPISODE_FACTORS.iter().map(|f| f.to_string()).collect(),
            rows: ids.iter().map(|id| episode_row(id)).collect(),
        }
    }

    fn equity_basis() -> RelativeBasis {
        let loadings = [
            ("ACWI", 0.93),
            ("EFA", 0.76),
            ("XLK", 1.56),
            ("XLY", 1.05),
            ("XLP", 0.22),
            ("XLU", 0.26),
            ("MTUM", 1.33),
            ("QUAL", 0.91),
            ("VLUE", 0.95),
        ];
        RelativeBasis {
            market: "SPY".into(),
            loadings: loadings.iter().map(|(f, b)| (f.to_string(), *b)).collect(),
        }
    }

    /// Relative-basis betas shaped like a technology-growth, a broad and a defensive book.
    const BOOK_BETAS: [(&str, [f64; 13]); 3] = [
        (
            "technology",
            [
                1.552, 0.005, -0.034, 0.088, 0.086, -0.031, -0.007, -0.080, -0.016, -0.168, 0.001,
                0.164, -0.066,
            ],
        ),
        (
            "broad",
            [
                1.05, 0.10, 0.05, 0.05, 0.02, 0.03, 0.02, 0.03, 0.06, 0.02, 0.0, 0.02, -0.03,
            ],
        ),
        (
            "defensive",
            [
                0.45, 0.02, 0.01, -0.12, -0.02, 0.35, 0.15, -0.03, 0.12, 0.03, 0.0, -0.20, 0.02,
            ],
        ),
    ];

    fn spec(key: &str, shocks: IndexMap<String, f64>) -> StressScenarioSpec {
        StressScenarioSpec {
            key: key.into(),
            name: key.into(),
            text: String::new(),
            source: "historical_median".into(),
            shocks,
            analog_ids: vec![],
            narrative_summary: None,
        }
    }

    #[test]
    fn ai_selloff_loss_is_the_average_of_the_losses_in_its_own_episodes() {
        let matrix = ai_selloff_matrix();
        let basis = equity_basis();
        let fallback =
            scenario_fallback_shocks(&matrix, load_events().unwrap(), "ai_capex_unwind", &basis);

        assert_eq!(fallback.source, "historical_average");
        assert_eq!(fallback.analog_ids, matrix.event_ids);

        let mut specs = vec![spec("scenario", fallback.shocks)];
        for (id, row) in matrix.event_ids.iter().zip(&matrix.rows) {
            let moves = matrix.factors.iter().cloned().zip(row.iter().copied());
            specs.push(spec(id, moves.filter(|(_, v)| v.is_finite()).collect()));
        }

        for (book, betas) in BOOK_BETAS {
            let mut holdings = IndexMap::new();
            holdings.insert("BOOK".to_string(), 1.0);
            let portfolio = Portfolio::new(book, "test", holdings, None).unwrap();
            let betas = BetaMatrix {
                tickers: vec!["BOOK".into()],
                factors: matrix.factors.clone(),
                rows: vec![betas.to_vec()],
            };
            let pack = score_stress_pack_in_basis(
                &portfolio,
                &betas,
                Some(&basis),
                &specs,
                "2026-12-21",
                None,
                None,
            );
            let (scenario, episodes): (Vec<_>, Vec<_>) =
                pack.scenarios.iter().partition(|r| r.key == "scenario");
            let scenario = scenario[0].total_pnl;
            let episodes: Vec<f64> = episodes.iter().map(|r| r.total_pnl).collect();
            let average = episodes.iter().sum::<f64>() / episodes.len() as f64;
            assert!(
                (scenario - average).abs() < 1e-12,
                "{book} book: scenario {scenario:.4} is not the average of {episodes:.4?}"
            );
        }
    }

    #[test]
    fn every_ai_selloff_episode_has_technology_leading_and_defensives_holding_up() {
        let matrix = ai_selloff_matrix();
        let col = |factor: &str| matrix.factors.iter().position(|f| f == factor).unwrap();
        for (id, row) in matrix.event_ids.iter().zip(&matrix.rows) {
            let market = row[col("SPY")];
            let defensives = (row[col("XLP")] + row[col("XLU")]) / 2.0;
            assert!(market < 0.0, "{id}: the market did not fall");
            assert!(row[col("XLK")] < market, "{id}: technology did not lead");
            assert!(defensives > market, "{id}: defensives did not hold up");
        }
    }

    #[test]
    fn other_scenarios_keep_the_per_factor_median() {
        let events = load_events().unwrap();
        for sc in SAMPLE_SCENARIOS
            .iter()
            .filter(|s| s.key != "ai_capex_unwind")
        {
            let ids = scenario_fallback_events(sc.key);
            let matrix = EventReturnsMatrix {
                event_ids: ids.iter().map(|id| id.to_string()).collect(),
                factors: vec!["SPY".into(), "XLK".into()],
                rows: (0..ids.len())
                    .map(|i| vec![-0.02 * (i * i + 1) as f64, -0.05 * (i + 1) as f64])
                    .collect(),
            };
            let fallback = scenario_fallback_shocks(&matrix, events, sc.key, &equity_basis());
            let (median, analog_ids) = empirical_shocks_for_tags(&matrix, events, &[], ids);
            assert_eq!(fallback.source, "historical_median", "{}", sc.key);
            assert_eq!(fallback.shocks, median, "{}", sc.key);
            assert_eq!(fallback.analog_ids, analog_ids, "{}", sc.key);
        }
    }

    #[test]
    fn complete_and_score_shocks_validates_and_exposes_tensions() {
        let cov = CovarianceMatrix {
            factors: vec!["SPY".into(), "XLK".into(), "TLT".into()],
            data: vec![
                vec![0.0004, 0.00036, -0.0002],
                vec![0.00036, 0.0004, -0.00018],
                vec![-0.0002, -0.00018, 0.0004],
            ],
        };
        let mut anchors = IndexMap::new();
        anchors.insert("SPY".into(), -0.10);
        let mut exposures = IndexMap::new();
        exposures.insert("SPY".into(), 0.6);
        exposures.insert("XLK".into(), 0.5);
        exposures.insert("TLT".into(), -0.2);

        let res = complete_and_score_shocks(&anchors, &cov, 0.12, 4.0, Some(&exposures)).unwrap();
        assert!((res.completed_shocks["SPY"] - (-0.10)).abs() < 1e-12);
        assert!(res.implied_shocks["XLK"] < -0.05);
        assert!(res.implied_shocks["TLT"] > 0.02);
        assert!((res.anchored_pnl.unwrap() - (-0.06)).abs() < 1e-12);
        assert!(res.completed_pnl.unwrap() < res.anchored_pnl.unwrap());
        assert!(!res.top_implied_impacts.is_empty());

        // Opposing moves across all 3 anchored factors expose precision-matrix tensions
        let mut tense = IndexMap::new();
        tense.insert("SPY".into(), -0.12);
        tense.insert("XLK".into(), 0.05);
        tense.insert("TLT".into(), 0.04);
        let res_tense = complete_and_score_shocks(&tense, &cov, 0.12, 4.0, None).unwrap();
        assert!(res_tense.implied_shocks.is_empty());
        assert!(res_tense.tensioned_shocks.len() >= 2);
        assert!(res_tense.tensioned_shocks[0].conditional_z.abs() >= 1.5);

        // Empty anchors / out-of-bounds rejected
        assert!(complete_and_score_shocks(&IndexMap::new(), &cov, 0.1, 4.0, None).is_err());
        let mut huge = IndexMap::new();
        huge.insert("SPY".into(), 6.0);
        assert!(complete_and_score_shocks(&huge, &cov, 0.1, 4.0, None).is_err());
    }

    #[test]
    fn score_stress_pack_sorts_worst_first_with_benchmark_and_fragility() {
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".into(), 0.6);
        holdings.insert("MSFT".into(), 0.4);
        let portfolio = Portfolio::new("Tech", "test", holdings, Some("URTH".into())).unwrap();
        let betas = BetaMatrix {
            tickers: vec!["AAPL".into(), "MSFT".into()],
            factors: vec!["SPY".into(), "XLK".into(), "GLD".into()],
            rows: vec![vec![1.1, 0.8, -0.1], vec![1.0, 0.7, 0.0]],
        };
        let bench_betas = BetaMatrix {
            tickers: vec!["URTH".into()],
            factors: vec!["SPY".into(), "XLK".into(), "GLD".into()],
            rows: vec![vec![1.0, 0.2, 0.0]],
        };

        let mut s_mild = IndexMap::new();
        s_mild.insert("SPY".into(), -0.05);
        let mut s_harsh = IndexMap::new();
        s_harsh.insert("SPY".into(), -0.10);
        s_harsh.insert("XLK".into(), -0.20);

        let scenarios = vec![
            StressScenarioSpec {
                key: "mild".into(),
                name: "Mild".into(),
                text: "t".into(),
                source: "historical_median".into(),
                shocks: s_mild,
                analog_ids: vec![],
                narrative_summary: None,
            },
            StressScenarioSpec {
                key: "harsh".into(),
                name: "Harsh".into(),
                text: "t".into(),
                source: "cached_macro_shocks".into(),
                shocks: s_harsh,
                analog_ids: vec!["covid-crash-2020".into()],
                narrative_summary: Some("Severe tech selloff.".into()),
            },
        ];

        let resp = score_stress_pack(
            &portfolio,
            &betas,
            &scenarios,
            "2026-12-09",
            Some("URTH"),
            Some(&bench_betas),
        );
        assert_eq!(resp.scenarios[0].key, "harsh");
        assert_eq!(resp.scenarios[1].key, "mild");
        assert_eq!(resp.benchmark_ticker.as_deref(), Some("URTH"));
        assert!(resp.scenarios[0].active_return.unwrap() < 0.0);
        assert_eq!(resp.summary.worst_scenario_key.as_deref(), Some("harsh"));
        assert_eq!(resp.summary.best_scenario_key.as_deref(), Some("mild"));
        assert_eq!(resp.summary.most_fragile_factor.as_deref(), Some("XLK"));
        assert_eq!(resp.summary.most_fragile_ticker.as_deref(), Some("AAPL"));
        assert_eq!(resp.summary.n_cached_macro, 1);
        assert_eq!(resp.summary.n_historical_median, 1);
    }

    #[test]
    fn complete_and_score_shocks_enforces_yield_bps_sanity_bound() {
        let cov = CovarianceMatrix {
            factors: vec!["SPY".into(), "TNX".into()],
            data: vec![vec![0.0004, 0.00002], vec![0.00002, 0.000004]],
        };

        // +100 bps (+0.01) is realistic and accepted.
        let mut ok_anchors = IndexMap::new();
        ok_anchors.insert("TNX".into(), 0.01);
        let ok = complete_and_score_shocks(&ok_anchors, &cov, 0.1, 4.0, None).unwrap();
        assert!((ok.anchors["TNX"] - 0.01).abs() < 1e-12);

        // +5,000 bps (+0.50, e.g. accidental legacy %-of-yield shock) exceeds ±2,500 bps bound.
        let mut bad_anchors = IndexMap::new();
        bad_anchors.insert("TNX".into(), 0.50);
        let err = complete_and_score_shocks(&bad_anchors, &cov, 0.1, 4.0, None).unwrap_err();
        assert!(
            err.to_string().contains("2,500 bps"),
            "unexpected err: {err}"
        );
    }

    #[test]
    fn empirical_shocks_drops_sparse_pre_launch_factors_and_drivers_match_absolute_signs() {
        let events = load_events().unwrap();
        // 3 banking events: SPY & EWJ covered in 3/3; QUAL only covered in 1/3 (2023)
        let matrix = EventReturnsMatrix {
            event_ids: vec![
                "lehman-gfc-2008".into(),
                "euro-crisis-2010".into(),
                "svb-banking-2023".into(),
            ],
            factors: vec!["SPY".into(), "EWJ".into(), "QUAL".into()],
            rows: vec![
                vec![-0.30, -0.20, f64::NAN],
                vec![-0.14, -0.12, f64::NAN],
                vec![-0.03, -0.04, 0.03],
            ],
        };
        let (shocks, _) = empirical_shocks_for_tags(
            &matrix,
            events,
            &["banking"],
            &["lehman-gfc-2008", "euro-crisis-2010", "svb-banking-2023"],
        );
        assert!(shocks.contains_key("SPY"));
        assert!(shocks.contains_key("EWJ"));
        assert!(
            !shocks.contains_key("QUAL"),
            "1/3 sparse pre-launch ETF must be omitted from median vector"
        );

        // Score a Japan-heavy book in RelativeBasis: EWJ -17% must pair with NEGATIVE P&L,
        // NOT positive relative outperformance!
        let mut holdings = IndexMap::new();
        holdings.insert("7203.T".into(), 1.0);
        let portfolio = Portfolio::new("Japan", "test", holdings, None).unwrap();
        let betas_rel = BetaMatrix {
            tickers: vec!["7203.T".into()],
            factors: vec!["SPY".into(), "EWJ".into()],
            rows: vec![vec![0.75, 0.85]],
        };
        let mut loadings = IndexMap::new();
        loadings.insert("EWJ".into(), 0.72);
        let basis = RelativeBasis {
            market: "SPY".into(),
            loadings,
        };
        let mut sc_shocks = IndexMap::new();
        sc_shocks.insert("SPY".into(), -0.34);
        sc_shocks.insert("EWJ".into(), -0.17);
        let resp = score_stress_pack_in_basis(
            &portfolio,
            &betas_rel,
            Some(&basis),
            &[StressScenarioSpec {
                key: "covid".into(),
                name: "COVID".into(),
                text: "crash".into(),
                source: "historical_median".into(),
                shocks: sc_shocks,
                analog_ids: vec![],
                narrative_summary: None,
            }],
            "2026-12-11",
            None,
            None,
        );
        let row = &resp.scenarios[0];
        let ewj = row.top_drivers.iter().find(|d| d.factor == "EWJ").unwrap();
        assert!((ewj.shock - (-0.17)).abs() < 1e-12);
        assert!(
            ewj.pnl < 0.0,
            "EWJ -17% must produce negative absolute P&L on long Japan book; got {}",
            ewj.pnl
        );
        let driver_sum: f64 = row.top_drivers.iter().map(|d| d.pnl).sum();
        assert!((driver_sum - row.total_pnl).abs() < 1e-12);
    }
}
