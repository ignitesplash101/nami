use indexmap::IndexMap;

use nami_core::matrix::{FactorEnvelope, TimeSeriesMatrix};
use nami_core::schemas::{
    AnalogReplay, EvidenceValue, FactorShock, PeripheryShock, PlausibilityBand, PortfolioPnL,
    RegressionQuality, RiskDiagnostic, RiskDiagnosticKind, RiskDiagnosticSeverity,
};
use nami_core::universe::factor_by_name;

use crate::completion::{
    classify_plausibility, conditional_shock_tensions, mahalanobis_distance, shrunk_covariance,
};

pub const MIN_MATERIAL_SHOCK: f64 = 0.01;
pub const MIN_VOL_SCALED_THRESHOLD: f64 = 0.001;
pub const MIN_HISTORY_ROWS_FOR_VOL: usize = 20;
pub const MIN_HISTORY_ROWS_FOR_COVARIANCE: usize = 52;
pub const MIN_COVARIANCE_TENSION_Z: f64 = 2.5;
pub const SEVERE_COVARIANCE_TENSION_Z: f64 = 3.5;
pub const DEFAULT_COHERENCE_HORIZON_WEEKS: f64 = 4.0;

pub const ACWI_US_WEIGHT: f64 = 0.64;
pub const ACWI_DM_EX_US_WEIGHT: f64 = 0.25;
pub const ACWI_EM_WEIGHT: f64 = 0.11;

pub const MIN_MATERIAL_ENVELOPE_MEAN: f64 = 0.01;
pub const MIN_CROSS_CREDIT: f64 = 0.0025;
pub const POS_CORR_THRESHOLD: f64 = 0.75;
pub const NEG_CORR_THRESHOLD: f64 = -0.55;
pub const MAX_PAIR_DIAGNOSTICS: usize = 6;
pub const MAX_CROSS_CREDIT_DIAGNOSTICS: usize = 6;

pub const LOW_R2_THRESHOLD: f64 = 0.30;
pub const MAX_LOW_R2_DIAGNOSTICS: usize = 6;

pub const PERIPHERY_ADVISORY_ABS: f64 = 0.35;

pub const MIN_OBS_PER_EFFECTIVE_PARAM: f64 = 3.0;
pub const MAX_LOW_DOF_DIAGNOSTICS: usize = 6;

pub const SCENARIO_VS_REPLAY_TOLERANCE: f64 = 0.005;

fn display_factor(factor: &str) -> String {
    match factor_by_name(factor) {
        Some(meta) => format!("{} ({factor})", meta.display_name),
        None => factor.to_string(),
    }
}

fn sign_i8(v: f64) -> i8 {
    if v > 0.0 {
        1
    } else if v < 0.0 {
        -1
    } else {
        0
    }
}

fn round_decimals(v: f64, places: i32) -> f64 {
    let scale = 10_f64.powi(places);
    let r = (v * scale).round_ties_even() / scale;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn fmt_signed_pct(v: f64) -> String {
    format!("{:+.1}%", v * 100.0)
}

fn fmt_pct(v: f64) -> String {
    format!("{:.1}%", v * 100.0)
}

fn low_vol_threshold(factor: &str) -> f64 {
    match factor {
        "SHY" => 0.002,
        _ => MIN_MATERIAL_SHOCK,
    }
}

fn material_threshold(factor: &str, factor_returns_history: Option<&TimeSeriesMatrix>) -> f64 {
    let base = low_vol_threshold(factor);
    if let Some(hist) = factor_returns_history {
        if let Some(vals) = hist.col_values(factor) {
            let valid: Vec<f64> = vals.into_iter().filter(|v| v.is_finite()).collect();
            if valid.len() >= MIN_HISTORY_ROWS_FOR_VOL {
                let n = valid.len() as f64;
                let mean = valid.iter().sum::<f64>() / n;
                let var = valid.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
                let sigma = var.sqrt();
                if sigma.is_finite() && sigma > 0.0 {
                    return base.min(MIN_VOL_SCALED_THRESHOLD.max(sigma));
                }
            }
        }
    }
    base
}

fn pairwise_pearson(xs: &[f64], ys: &[f64]) -> Option<f64> {
    let mut pairs_x = Vec::new();
    let mut pairs_y = Vec::new();
    for (&x, &y) in xs.iter().zip(ys.iter()) {
        if x.is_finite() && y.is_finite() {
            pairs_x.push(x);
            pairs_y.push(y);
        }
    }
    let n = pairs_x.len();
    if n < 2 {
        return None;
    }
    let mean_x = pairs_x.iter().sum::<f64>() / n as f64;
    let mean_y = pairs_y.iter().sum::<f64>() / n as f64;
    let mut cov = 0.0_f64;
    let mut var_x = 0.0_f64;
    let mut var_y = 0.0_f64;
    for (&x, &y) in pairs_x.iter().zip(pairs_y.iter()) {
        let dx = x - mean_x;
        let dy = y - mean_y;
        cov += dx * dy;
        var_x += dx * dx;
        var_y += dy * dy;
    }
    if !(var_x > 0.0 && var_y > 0.0) {
        return None;
    }
    let rho = cov / (var_x * var_y).sqrt();
    if rho.is_finite() {
        Some(rho)
    } else {
        None
    }
}

/// Deterministic, warning-only risk diagnostics across all 12 checks in canonical emission order.
#[allow(clippy::too_many_arguments)]
pub fn generate_risk_diagnostics(
    factor_shocks: &[FactorShock],
    envelope: &FactorEnvelope,
    factor_returns_history: Option<&TimeSeriesMatrix>,
    portfolio_pnl: &PortfolioPnL,
    portfolio_holdings: Option<&IndexMap<String, f64>>,
    periphery_shocks: Option<&[PeripheryShock]>,
    regression_quality: Option<&RegressionQuality>,
    analog_replay: Option<&AnalogReplay>,
    horizon_weeks: Option<f64>,
) -> Vec<RiskDiagnostic> {
    let mut explicit_nonzero: IndexMap<String, f64> = IndexMap::new();
    let mut material: IndexMap<String, f64> = IndexMap::new();

    for fs in factor_shocks {
        if !fs.shock.is_finite() {
            continue;
        }
        if fs.shock != 0.0 {
            explicit_nonzero.insert(fs.factor.clone(), fs.shock);
        }
        if fs.shock.abs() >= material_threshold(&fs.factor, factor_returns_history) {
            material.insert(fs.factor.clone(), fs.shock);
        }
    }

    let mut diagnostics = Vec::new();
    diagnostics.extend(envelope_direction_conflicts(&material, envelope));
    diagnostics.extend(band_coverage(&material, envelope));
    diagnostics.extend(index_consistency(&explicit_nonzero));
    diagnostics.extend(covariance_tension(
        &explicit_nonzero,
        factor_returns_history,
        horizon_weeks,
    ));
    diagnostics.extend(correlation_conflicts(&material, factor_returns_history));
    diagnostics.extend(conditional_cross_credit(&explicit_nonzero, portfolio_pnl));
    diagnostics.extend(scenario_vs_replay(portfolio_pnl, analog_replay));
    diagnostics.extend(low_regression_r2(regression_quality));
    diagnostics.extend(low_regression_dof(regression_quality));
    diagnostics.extend(position_loss_floor(portfolio_pnl, portfolio_holdings));
    diagnostics.extend(periphery_magnitude(periphery_shocks));
    diagnostics.extend(periphery_dominance(portfolio_pnl));
    diagnostics
}

fn envelope_direction_conflicts(
    material: &IndexMap<String, f64>,
    envelope: &FactorEnvelope,
) -> Vec<RiskDiagnostic> {
    let mut out = Vec::new();
    for (factor, &shock) in material {
        let Some(row) = envelope.get(factor) else {
            continue;
        };
        let Some(mean_val) = row.mean else {
            continue;
        };
        if !mean_val.is_finite() || row.count < 3 || mean_val.abs() < MIN_MATERIAL_ENVELOPE_MEAN {
            continue;
        }
        if sign_i8(shock) == sign_i8(mean_val) {
            continue;
        }
        let mut evidence = IndexMap::new();
        evidence.insert("shock".to_string(), EvidenceValue::Float(shock));
        evidence.insert("envelope_mean".to_string(), EvidenceValue::Float(mean_val));
        evidence.insert(
            "analog_count".to_string(),
            EvidenceValue::Int(row.count as i64),
        );
        out.push(RiskDiagnostic {
            kind: RiskDiagnosticKind::EnvelopeDirectionConflict,
            severity: RiskDiagnosticSeverity::Warning,
            message: format!(
                "{} shock direction differs from the selected analog envelope mean; review whether the narrative explains the divergence.",
                display_factor(factor)
            ),
            factors: vec![factor.clone()],
            evidence,
        });
    }
    out
}

fn band_coverage(
    material: &IndexMap<String, f64>,
    envelope: &FactorEnvelope,
) -> Vec<RiskDiagnostic> {
    if material.is_empty() {
        return Vec::new();
    }
    let mut unbanded = Vec::new();
    for factor in material.keys() {
        let banded = envelope.get(factor).is_some_and(|row| {
            row.count >= 3
                && row.p10.is_some_and(f64::is_finite)
                && row.p90.is_some_and(f64::is_finite)
        });
        if !banded {
            unbanded.push(factor.clone());
        }
    }
    if unbanded.is_empty() {
        return Vec::new();
    }
    unbanded.sort();
    let n_material = material.len();
    let n_unbanded = unbanded.len();
    let names = unbanded
        .iter()
        .map(|f| display_factor(f))
        .collect::<Vec<_>>()
        .join(", ");

    let mut evidence = IndexMap::new();
    evidence.insert(
        "unbanded".to_string(),
        EvidenceValue::Int(n_unbanded as i64),
    );
    evidence.insert(
        "material".to_string(),
        EvidenceValue::Int(n_material as i64),
    );

    vec![RiskDiagnostic {
        kind: RiskDiagnosticKind::BandCoverage,
        severity: if n_unbanded * 2 > n_material {
            RiskDiagnosticSeverity::Warning
        } else {
            RiskDiagnosticSeverity::Info
        },
        message: format!(
            "{n_unbanded} of {n_material} material factor shocks lie outside any enforced evidence band (envelope count < 3): {names}. Their magnitudes are LLM judgment, not analog-anchored."
        ),
        factors: unbanded,
        evidence,
    }]
}

fn index_consistency(explicit_nonzero: &IndexMap<String, f64>) -> Vec<RiskDiagnostic> {
    let (Some(&s_acwi), Some(&s_spy), Some(&s_efa)) = (
        explicit_nonzero.get("ACWI"),
        explicit_nonzero.get("SPY"),
        explicit_nonzero.get("EFA"),
    ) else {
        return Vec::new();
    };

    let implied_em =
        (s_acwi - ACWI_US_WEIGHT * s_spy - ACWI_DM_EX_US_WEIGHT * s_efa) / ACWI_EM_WEIGHT;
    let selloff_leak = s_spy <= -0.05 && s_efa <= -0.03 && implied_em >= 0.01;
    let rally_leak = s_spy >= 0.05 && s_efa >= 0.03 && implied_em <= -0.01;
    if !(selloff_leak || rally_leak) {
        return Vec::new();
    }

    let mut evidence = IndexMap::new();
    evidence.insert("acwi_shock".to_string(), EvidenceValue::Float(s_acwi));
    evidence.insert("spy_shock".to_string(), EvidenceValue::Float(s_spy));
    evidence.insert("efa_shock".to_string(), EvidenceValue::Float(s_efa));
    evidence.insert(
        "implied_em".to_string(),
        EvidenceValue::Float(round_decimals(implied_em, 4)),
    );

    vec![RiskDiagnostic {
        kind: RiskDiagnosticKind::IndexConsistency,
        severity: RiskDiagnosticSeverity::Warning,
        message: format!(
            "Global equities (ACWI {}) is out of line with US large-cap (SPY {}) and DM ex-US (EFA {}): given ACWI's ~64/25/11 US/DM-ex-US/EM weights, those shocks imply emerging markets moving {} against the global direction.",
            fmt_signed_pct(s_acwi),
            fmt_signed_pct(s_spy),
            fmt_signed_pct(s_efa),
            fmt_signed_pct(implied_em)
        ),
        factors: vec!["ACWI".to_string(), "SPY".to_string(), "EFA".to_string()],
        evidence,
    }]
}

fn covariance_tension(
    explicit_nonzero: &IndexMap<String, f64>,
    factor_returns_history: Option<&TimeSeriesMatrix>,
    horizon_weeks: Option<f64>,
) -> Vec<RiskDiagnostic> {
    let Some(hist) = factor_returns_history else {
        return Vec::new();
    };
    if explicit_nonzero.len() < 3 {
        return Vec::new();
    }
    let available: Vec<String> = explicit_nonzero
        .keys()
        .filter(|f| hist.col_index(f).is_some())
        .cloned()
        .collect();
    if available.len() < 3 {
        return Vec::new();
    }
    let sub = hist.select_columns(&available, false).dropna_any_rows();
    if sub.n_rows() < MIN_HISTORY_ROWS_FOR_COVARIANCE {
        return Vec::new();
    }

    let h = horizon_weeks
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(DEFAULT_COHERENCE_HORIZON_WEEKS);

    let mut moves = IndexMap::with_capacity(available.len());
    for f in &available {
        moves.insert(f.clone(), explicit_nonzero[f]);
    }

    let Ok((cov, _delta)) = shrunk_covariance(&sub) else {
        return Vec::new();
    };
    let Ok(distance) = mahalanobis_distance(&cov, &moves, h) else {
        return Vec::new();
    };
    let (tail_prob, band) = classify_plausibility(distance, moves.len());
    let Ok(tensions) = conditional_shock_tensions(&cov, &moves, h) else {
        return Vec::new();
    };

    let Some(top) = tensions.first() else {
        return Vec::new();
    };

    let joint_off_manifold = matches!(band, PlausibilityBand::Extreme | PlausibilityBand::Tail)
        && top.conditional_z.abs() >= MIN_COVARIANCE_TENSION_Z;
    let severe_local_conflict = top.conditional_z.abs() >= SEVERE_COVARIANCE_TENSION_Z;
    if !(joint_off_manifold || severe_local_conflict) {
        return Vec::new();
    }

    let mut flagged_factors: Vec<String> = tensions
        .iter()
        .filter(|t| t.conditional_z.abs() >= 2.0)
        .take(3)
        .map(|t| t.factor.clone())
        .collect();
    if flagged_factors.is_empty() {
        flagged_factors.push(top.factor.clone());
    }

    let mut evidence = IndexMap::new();
    evidence.insert(
        "mahalanobis_d".to_string(),
        EvidenceValue::Float(round_decimals(distance, 2)),
    );
    evidence.insert("dof".to_string(), EvidenceValue::Int(moves.len() as i64));
    evidence.insert(
        "horizon_weeks".to_string(),
        EvidenceValue::Float(round_decimals(h, 1)),
    );
    evidence.insert(
        "max_cond_z".to_string(),
        EvidenceValue::Float(round_decimals(top.conditional_z, 2)),
    );
    evidence.insert(
        "proposed_shock".to_string(),
        EvidenceValue::Float(top.proposed_shock),
    );
    evidence.insert(
        "implied_shock".to_string(),
        EvidenceValue::Float(top.conditional_expected),
    );
    evidence.insert(
        "chi2_tail_prob".to_string(),
        EvidenceValue::Float(tail_prob),
    );

    vec![RiskDiagnostic {
        kind: RiskDiagnosticKind::CovarianceTension,
        severity: RiskDiagnosticSeverity::Warning,
        message: format!(
            "Shock vector sits far off the 3y Ledoit–Wolf covariance manifold (d = {distance:.1}, dof = {}, {h:.1}w horizon); largest conditional tension on {} ({} proposed vs {} covariance-implied, z = {:+.1}σ). Review whether opposing moves across correlated ETFs are intentional.",
            moves.len(),
            display_factor(&top.factor),
            fmt_signed_pct(top.proposed_shock),
            fmt_signed_pct(top.conditional_expected),
            top.conditional_z
        ),
        factors: flagged_factors,
        evidence,
    }]
}

fn correlation_conflicts(
    material: &IndexMap<String, f64>,
    factor_returns_history: Option<&TimeSeriesMatrix>,
) -> Vec<RiskDiagnostic> {
    let Some(hist) = factor_returns_history else {
        return Vec::new();
    };
    if material.len() < 2 {
        return Vec::new();
    }

    let available: Vec<String> = material
        .keys()
        .filter(|f| hist.col_index(f).is_some())
        .cloned()
        .collect();
    if available.len() < 2 {
        return Vec::new();
    }

    let cols: Vec<Vec<f64>> = available
        .iter()
        .map(|f| hist.col_values(f).unwrap_or_default())
        .collect();

    let mut found: Vec<(f64, RiskDiagnostic)> = Vec::new();
    for i in 0..available.len() {
        for j in (i + 1)..available.len() {
            let Some(rho) = pairwise_pearson(&cols[i], &cols[j]) else {
                continue;
            };
            let left = &available[i];
            let right = &available[j];
            let s_left = sign_i8(material[left]);
            let s_right = sign_i8(material[right]);
            let same_sign = s_left == s_right;
            let opposite_sign = s_left == -s_right;

            let issue = if rho >= POS_CORR_THRESHOLD && opposite_sign {
                Some("highly positively correlated factors have opposite-signed explicit shocks")
            } else if rho <= NEG_CORR_THRESHOLD && same_sign {
                Some("historically negatively correlated factors have same-signed explicit shocks")
            } else {
                None
            };

            if let Some(issue_text) = issue {
                let mut evidence = IndexMap::new();
                evidence.insert("correlation".to_string(), EvidenceValue::Float(rho));
                found.push((
                    rho.abs(),
                    RiskDiagnostic {
                        kind: RiskDiagnosticKind::CorrelationConflict,
                        severity: RiskDiagnosticSeverity::Warning,
                        message: format!(
                            "{} and {}: {issue_text}; review whether the scenario narrative supports this rotation.",
                            display_factor(left),
                            display_factor(right)
                        ),
                        factors: vec![left.clone(), right.clone()],
                        evidence,
                    },
                ));
            }
        }
    }

    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found
        .into_iter()
        .take(MAX_PAIR_DIAGNOSTICS)
        .map(|(_, d)| d)
        .collect()
}

fn conditional_cross_credit(
    explicit_nonzero: &IndexMap<String, f64>,
    portfolio_pnl: &PortfolioPnL,
) -> Vec<RiskDiagnostic> {
    let Some(ref full) = portfolio_pnl.by_factor_conditional_shapley else {
        return Vec::new();
    };
    if full.is_empty() {
        return Vec::new();
    }

    let mut rows: Vec<(&String, f64)> = full
        .iter()
        .filter(|&(factor, &contrib)| {
            !explicit_nonzero.contains_key(factor) && contrib.abs() >= MIN_CROSS_CREDIT
        })
        .map(|(f, &c)| (f, c))
        .collect();
    rows.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));

    rows.into_iter()
        .take(MAX_CROSS_CREDIT_DIAGNOSTICS)
        .map(|(factor, contrib)| {
            let mut evidence = IndexMap::new();
            evidence.insert(
                "conditional_contribution".to_string(),
                EvidenceValue::Float(contrib),
            );
            RiskDiagnostic {
                kind: RiskDiagnosticKind::ConditionalCrossCredit,
                severity: RiskDiagnosticSeverity::Info,
                message: format!(
                    "{} receives full-conditional correlation credit despite no explicit scenario shock; do not read it as a causal driver.",
                    display_factor(factor)
                ),
                factors: vec![factor.clone()],
                evidence,
            }
        })
        .collect()
}

fn scenario_vs_replay(
    portfolio_pnl: &PortfolioPnL,
    analog_replay: Option<&AnalogReplay>,
) -> Vec<RiskDiagnostic> {
    let Some(replay) = analog_replay else {
        return Vec::new();
    };
    if replay.per_event.is_empty() {
        return Vec::new();
    }
    let total = portfolio_pnl.total_pnl;
    let lo = replay.min_pnl;
    let hi = replay.max_pnl;
    if total >= lo - SCENARIO_VS_REPLAY_TOLERANCE && total <= hi + SCENARIO_VS_REPLAY_TOLERANCE {
        return Vec::new();
    }

    let direction = if total > hi { "milder" } else { "harsher" };
    let message = if direction == "milder" {
        format!(
            "Scenario total P&L {} is milder than every selected analog replayed on this book ({} to {}). The proposed shocks sit below the scenario's own evidence base — consider whether the analogs or the magnitudes are the right read.",
            fmt_signed_pct(total),
            fmt_signed_pct(lo),
            fmt_signed_pct(hi)
        )
    } else {
        format!(
            "Scenario total P&L {} is harsher than every selected analog replayed on this book ({} to {}). Review whether the narrative justifies beyond-analog severity.",
            fmt_signed_pct(total),
            fmt_signed_pct(lo),
            fmt_signed_pct(hi)
        )
    };

    let mut evidence = IndexMap::new();
    evidence.insert(
        "scenario_total_pnl".to_string(),
        EvidenceValue::Float(total),
    );
    evidence.insert("replay_min_pnl".to_string(), EvidenceValue::Float(lo));
    evidence.insert("replay_max_pnl".to_string(), EvidenceValue::Float(hi));
    evidence.insert(
        "direction".to_string(),
        EvidenceValue::Str(direction.to_string()),
    );

    vec![RiskDiagnostic {
        kind: RiskDiagnosticKind::ScenarioVsReplay,
        severity: RiskDiagnosticSeverity::Warning,
        message,
        factors: Vec::new(),
        evidence,
    }]
}

fn low_regression_r2(regression_quality: Option<&RegressionQuality>) -> Vec<RiskDiagnostic> {
    let Some(rq) = regression_quality else {
        return Vec::new();
    };
    let mut rows: Vec<(&String, f64, usize)> = rq
        .by_ticker
        .iter()
        .filter(|(_, q)| q.r2 < LOW_R2_THRESHOLD)
        .map(|(t, q)| (t, q.r2, q.n_obs))
        .collect();
    rows.sort_by(|a, b| a.1.total_cmp(&b.1));

    rows.into_iter()
        .take(MAX_LOW_R2_DIAGNOSTICS)
        .map(|(ticker, r2, n_obs)| {
            let mut evidence = IndexMap::new();
            evidence.insert("ticker".to_string(), EvidenceValue::Str(ticker.clone()));
            evidence.insert("r2".to_string(), EvidenceValue::Float(r2));
            evidence.insert("n_obs".to_string(), EvidenceValue::Int(n_obs as i64));
            RiskDiagnostic {
                kind: RiskDiagnosticKind::LowRegressionR2,
                severity: RiskDiagnosticSeverity::Warning,
                message: format!(
                    "Factor model explains little of {ticker}'s weekly variance (R² = {r2:.2}, n = {n_obs}); factor-implied P&L likely understates this name's scenario risk."
                ),
                factors: Vec::new(),
                evidence,
            }
        })
        .collect()
}

fn low_regression_dof(regression_quality: Option<&RegressionQuality>) -> Vec<RiskDiagnostic> {
    let Some(rq) = regression_quality else {
        return Vec::new();
    };
    let mut flagged: Vec<(f64, &String, usize, f64)> = Vec::new();
    for (ticker, q) in &rq.by_ticker {
        let Some(p_eff) = q.p_eff else {
            continue;
        };
        if p_eff <= 0.0 {
            continue;
        }
        let obs_per_param = (q.n_obs as f64 - 1.0) / (p_eff + 1.0);
        if obs_per_param < MIN_OBS_PER_EFFECTIVE_PARAM {
            flagged.push((obs_per_param, ticker, q.n_obs, p_eff));
        }
    }
    flagged.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)));

    flagged
        .into_iter()
        .take(MAX_LOW_DOF_DIAGNOSTICS)
        .map(|(obs_per_param, ticker, n_obs, p_eff)| {
            let mut evidence = IndexMap::new();
            evidence.insert("ticker".to_string(), EvidenceValue::Str(ticker.clone()));
            evidence.insert("n_obs".to_string(), EvidenceValue::Int(n_obs as i64));
            evidence.insert(
                "p_eff".to_string(),
                EvidenceValue::Float(round_decimals(p_eff, 2)),
            );
            evidence.insert(
                "obs_per_param".to_string(),
                EvidenceValue::Float(round_decimals(obs_per_param, 2)),
            );
            RiskDiagnostic {
                kind: RiskDiagnosticKind::LowRegressionDof,
                severity: RiskDiagnosticSeverity::Warning,
                message: format!(
                    "{ticker} has {obs_per_param:.1} observations per effective parameter (n={n_obs}, p_eff={p_eff:.1}) — its betas are weakly determined; treat its factor-implied P&L and attribution as low-confidence."
                ),
                factors: Vec::new(),
                evidence,
            }
        })
        .collect()
}

fn position_loss_floor(
    portfolio_pnl: &PortfolioPnL,
    portfolio_holdings: Option<&IndexMap<String, f64>>,
) -> Vec<RiskDiagnostic> {
    let Some(holdings) = portfolio_holdings else {
        return Vec::new();
    };
    if holdings.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for (ticker, &contribution) in &portfolio_pnl.by_ticker_total {
        let weight = holdings.get(ticker).copied().unwrap_or(0.0);
        if weight <= 0.0 {
            continue;
        }
        let modeled_return = contribution / weight;
        if modeled_return >= -1.0 {
            continue;
        }
        let mut evidence = IndexMap::new();
        evidence.insert("ticker".to_string(), EvidenceValue::Str(ticker.clone()));
        evidence.insert(
            "modeled_return".to_string(),
            EvidenceValue::Float(modeled_return),
        );
        evidence.insert("weight".to_string(), EvidenceValue::Float(weight));
        out.push(RiskDiagnostic {
            kind: RiskDiagnosticKind::PositionLossExceeds100Pct,
            severity: RiskDiagnosticSeverity::Warning,
            message: format!(
                "{ticker}'s modeled scenario return is {} — the linear factor model has no floor at -100%, so treat this as the position being wiped out. Shocks are never clamped.",
                fmt_pct(modeled_return)
            ),
            factors: Vec::new(),
            evidence,
        });
    }
    out
}

fn periphery_magnitude(periphery_shocks: Option<&[PeripheryShock]>) -> Vec<RiskDiagnostic> {
    let Some(shocks) = periphery_shocks else {
        return Vec::new();
    };
    shocks
        .iter()
        .filter(|ps| ps.shock.is_finite() && ps.shock.abs() > PERIPHERY_ADVISORY_ABS)
        .map(|ps| {
            let mut evidence = IndexMap::new();
            evidence.insert("ticker".to_string(), EvidenceValue::Str(ps.ticker.clone()));
            evidence.insert("shock".to_string(), EvidenceValue::Float(ps.shock));
            RiskDiagnostic {
                kind: RiskDiagnosticKind::PeripheryMagnitude,
                severity: RiskDiagnosticSeverity::Warning,
                message: format!(
                    "Periphery shock on {} is {} — a large single-episode idiosyncratic move; review whether the narrative supports name-specific stress of this size.",
                    ps.ticker,
                    fmt_signed_pct(ps.shock)
                ),
                factors: Vec::new(),
                evidence,
            }
        })
        .collect()
}

fn periphery_dominance(portfolio_pnl: &PortfolioPnL) -> Vec<RiskDiagnostic> {
    let mut out = Vec::new();
    for (ticker, &periphery) in &portfolio_pnl.by_ticker_periphery {
        let factor = portfolio_pnl
            .by_ticker_factor
            .get(ticker)
            .copied()
            .unwrap_or(0.0);
        if periphery.abs() < MIN_CROSS_CREDIT || periphery.abs() <= factor.abs() {
            continue;
        }
        let mut evidence = IndexMap::new();
        evidence.insert("ticker".to_string(), EvidenceValue::Str(ticker.clone()));
        evidence.insert(
            "periphery_contribution".to_string(),
            EvidenceValue::Float(periphery),
        );
        evidence.insert(
            "factor_contribution".to_string(),
            EvidenceValue::Float(factor),
        );
        out.push(RiskDiagnostic {
            kind: RiskDiagnosticKind::PeripheryDominance,
            severity: RiskDiagnosticSeverity::Info,
            message: format!(
                "The name-specific (periphery) shock, not the factor model, drives {ticker}'s modeled P&L; the factor attribution views do not explain this name's result."
            ),
            factors: Vec::new(),
            evidence,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, NaiveDate};
    use nami_core::matrix::EnvelopeRow;
    use nami_core::schemas::{AnalogReplayEntry, TickerRegressionQuality};
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    fn std_normal(rng: &mut StdRng) -> f64 {
        let u1: f64 = rng.gen::<f64>().clamp(1e-12, 1.0 - 1e-12);
        let u2: f64 = rng.gen::<f64>();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    fn base_pnl() -> PortfolioPnL {
        let mut naive = IndexMap::new();
        naive.insert("SPY".into(), -0.08);
        naive.insert("ACWI".into(), 0.0);
        naive.insert("VIX".into(), 0.02);

        let mut cond = IndexMap::new();
        cond.insert("SPY".into(), -0.05);
        cond.insert("ACWI".into(), 0.015);
        cond.insert("VIX".into(), -0.065);

        let mut tf = IndexMap::new();
        tf.insert("AAPL".into(), -0.08);
        let mut tp = IndexMap::new();
        tp.insert("AAPL".into(), -0.02);
        let mut tt = IndexMap::new();
        tt.insert("AAPL".into(), -0.10);

        PortfolioPnL {
            total_pnl: -0.10,
            by_factor_naive: naive.clone(),
            by_factor_conditional_shapley: Some(cond),
            by_factor_conditional_shapley_explicit: Some(naive.clone()),
            by_factor_conditional_shapley_grouped: Some(naive),
            by_ticker_factor: tf,
            by_ticker_periphery: tp,
            by_ticker_total: tt,
        }
    }

    #[test]
    fn explicit_shy_shock_is_material_and_never_cross_credit() {
        let mut cond = IndexMap::new();
        cond.insert("SPY".into(), -0.0974);
        cond.insert("SHY".into(), -0.0026);
        let pnl = PortfolioPnL {
            total_pnl: -0.10,
            by_factor_naive: cond.clone(),
            by_factor_conditional_shapley: Some(cond.clone()),
            by_factor_conditional_shapley_explicit: Some(cond.clone()),
            by_factor_conditional_shapley_grouped: Some(cond),
            by_ticker_factor: IndexMap::from([("AAPL".into(), -0.10)]),
            by_ticker_periphery: IndexMap::from([("AAPL".into(), 0.0)]),
            by_ticker_total: IndexMap::from([("AAPL".into(), -0.10)]),
        };
        let mut env = FactorEnvelope::new();
        env.insert(
            "SPY".into(),
            EnvelopeRow {
                mean: Some(-0.10),
                p10: Some(-0.20),
                p90: Some(-0.01),
                count: 3,
            },
        );
        env.insert(
            "SHY".into(),
            EnvelopeRow {
                mean: Some(0.0013),
                p10: Some(0.0013),
                p90: Some(0.0013),
                count: 1,
            },
        );
        let shocks = vec![
            FactorShock {
                factor: "SPY".into(),
                shock: -0.11,
                reasoning: "selloff".into(),
            },
            FactorShock {
                factor: "SHY".into(),
                shock: 0.004,
                reasoning: "flight".into(),
            },
        ];

        let diags =
            generate_risk_diagnostics(&shocks, &env, None, &pnl, None, None, None, None, None);
        assert!(!diags
            .iter()
            .any(|d| d.kind == RiskDiagnosticKind::ConditionalCrossCredit));
        let cov: Vec<_> = diags
            .iter()
            .filter(|d| d.kind == RiskDiagnosticKind::BandCoverage)
            .collect();
        assert_eq!(cov.len(), 1);
        assert_eq!(cov[0].factors, vec!["SHY"]);
        assert_eq!(cov[0].evidence["material"], EvidenceValue::Int(2));
        assert_eq!(cov[0].evidence["unbanded"], EvidenceValue::Int(1));
    }

    #[test]
    fn index_consistency_and_covariance_tension_fire_on_incoherent_vectors() {
        let mut rng = StdRng::seed_from_u64(17);
        let n = 120;
        let start = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
        let dates: Vec<NaiveDate> = (0..n).map(|i| start + Duration::weeks(i as i64)).collect();
        let mut rows = Vec::with_capacity(n);
        for _ in 0..n {
            let mkt = std_normal(&mut rng) * 0.02;
            rows.push(vec![
                mkt,
                0.72 * mkt + std_normal(&mut rng) * 0.005,
                1.25 * mkt + std_normal(&mut rng) * 0.008,
                1.0 * mkt + std_normal(&mut rng) * 0.005,
            ]);
        }
        let hist = TimeSeriesMatrix {
            dates,
            columns: vec!["SPY".into(), "USMV".into(), "XLK".into(), "QUAL".into()],
            rows,
        };

        let shocks = vec![
            FactorShock {
                factor: "SPY".into(),
                shock: -0.11,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "EFA".into(),
                shock: -0.065,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "ACWI".into(),
                shock: -0.085,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "XLK".into(),
                shock: -0.21,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "QUAL".into(),
                shock: -0.11,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "USMV".into(),
                shock: 0.03,
                reasoning: "x".into(),
            },
        ];

        let diags = generate_risk_diagnostics(
            &shocks,
            &FactorEnvelope::new(),
            Some(&hist),
            &base_pnl(),
            None,
            None,
            None,
            None,
            Some(6.0),
        );
        assert!(diags
            .iter()
            .any(|d| d.kind == RiskDiagnosticKind::IndexConsistency));
        let cov_t: Vec<_> = diags
            .iter()
            .filter(|d| d.kind == RiskDiagnosticKind::CovarianceTension)
            .collect();
        assert_eq!(cov_t.len(), 1);
        assert!(cov_t[0].factors.contains(&"USMV".to_string()));
    }

    #[test]
    fn all_remaining_diagnostic_kinds_emit_in_exact_order() {
        // Trigger envelope_direction_conflict, band_coverage, correlation_conflict,
        // conditional_cross_credit, scenario_vs_replay, low_regression_r2, low_regression_dof,
        // position_loss_exceeds_100pct, periphery_magnitude, periphery_dominance.
        let mut env = FactorEnvelope::new();
        env.insert(
            "SPY".into(),
            EnvelopeRow {
                mean: Some(-0.04),
                p10: Some(-0.10),
                p90: Some(0.02),
                count: 4,
            },
        );
        env.insert(
            "XLE".into(),
            EnvelopeRow {
                mean: Some(-0.04),
                p10: Some(-0.10),
                p90: Some(0.02),
                count: 1,
            },
        );
        let hist = TimeSeriesMatrix {
            dates: vec![
                NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
                NaiveDate::from_ymd_opt(2024, 1, 8).unwrap(),
                NaiveDate::from_ymd_opt(2024, 1, 15).unwrap(),
            ],
            columns: vec!["SPY".into(), "XLE".into()],
            rows: vec![vec![-0.02, -0.018], vec![0.01, 0.012], vec![0.03, 0.028]],
        };
        let shocks = vec![
            FactorShock {
                factor: "SPY".into(),
                shock: 0.03,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "XLE".into(),
                shock: -0.04,
                reasoning: "x".into(),
            },
        ];
        let mut pnl = base_pnl();
        pnl.total_pnl = -0.60;
        pnl.by_ticker_factor.insert("AAPL".into(), -0.10);
        pnl.by_ticker_periphery.insert("AAPL".into(), -0.50);
        pnl.by_ticker_total.insert("AAPL".into(), -0.60);

        let holdings = IndexMap::from([("AAPL".into(), 0.5)]);
        let periph = vec![PeripheryShock {
            ticker: "AAPL".into(),
            shock: -0.45,
            reasoning: "x".into(),
        }];
        let rq = RegressionQuality {
            estimator: "ridge-std-v2".into(),
            lookback_weeks: 156,
            alpha: 0.1,
            min_obs: 40,
            by_ticker: IndexMap::from([(
                "AAPL".into(),
                TickerRegressionQuality {
                    r2: 0.20,
                    n_obs: 40,
                    idio_vol_weekly: 0.05,
                    r2_adj: Some(0.05),
                    p_eff: Some(22.0),
                },
            )]),
        };
        let replay = AnalogReplay {
            per_event: vec![AnalogReplayEntry {
                event_id: "e1".into(),
                replay_pnl: -0.25,
                n_factors_covered: 20,
                n_factors_total: 26,
            }],
            min_pnl: -0.25,
            median_pnl: -0.25,
            max_pnl: -0.25,
        };

        let diags = generate_risk_diagnostics(
            &shocks,
            &env,
            Some(&hist),
            &pnl,
            Some(&holdings),
            Some(&periph),
            Some(&rq),
            Some(&replay),
            None,
        );
        let kinds: Vec<RiskDiagnosticKind> = diags.iter().map(|d| d.kind).collect();
        assert_eq!(
            kinds,
            vec![
                RiskDiagnosticKind::EnvelopeDirectionConflict,
                RiskDiagnosticKind::BandCoverage,
                RiskDiagnosticKind::CorrelationConflict,
                RiskDiagnosticKind::ConditionalCrossCredit, // VIX
                RiskDiagnosticKind::ConditionalCrossCredit, // ACWI
                RiskDiagnosticKind::ScenarioVsReplay,
                RiskDiagnosticKind::LowRegressionR2,
                RiskDiagnosticKind::LowRegressionDof,
                RiskDiagnosticKind::PositionLossExceeds100Pct,
                RiskDiagnosticKind::PeripheryMagnitude,
                RiskDiagnosticKind::PeripheryDominance,
            ]
        );
    }
}
