use std::collections::HashSet;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use nami_core::errors::{NamiError, Result};
use nami_core::events::HistoricalEvent;
use nami_core::matrix::{BetaMatrix, CovarianceMatrix, EventReturnsMatrix};
use nami_core::portfolio::Portfolio;
use nami_core::samples::RECOVERY_EVENT_IDS;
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
    let n_historical_median = rows
        .iter()
        .filter(|r| r.source == "historical_median")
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
