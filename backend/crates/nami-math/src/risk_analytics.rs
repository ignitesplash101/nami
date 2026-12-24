//! Portfolio risk decomposition, clustered correlation matrices, VaR / Expected Shortfall,
//! concentration & overlap analysis, and closed-form Mahalanobis reverse stress testing.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use nalgebra::{DMatrix, DVector};

use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, CovarianceMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::portfolio::CASH_TICKER;
use nami_core::universe::factor_by_name;
use nami_core::wealth::{
    ConcentrationSummary, CorrelationMatrixPayload, OverlappingExposureEntry,
    PortfolioValuationResponse, ReverseStressResponse, RiskAnalyticsResponse, RiskVsCapitalPoint,
    VarExpectedShortfall,
};

use crate::completion::{
    classify_plausibility_student_t, scale_covariance_for_horizon, RelativeBasis,
    DEFAULT_STUDENT_T_NU,
};
use crate::linalg::{build_t_matrix, symmetrize_psd};

const WEEKS_PER_YEAR: f64 = 52.0;
const MIN_EIG_FLOOR: f64 = 1e-10;
const MIN_TICKER_IDIO_WEEKLY: f64 = 1e-4;

pub struct RiskAnalyticsInput<'a> {
    pub scope_label: &'a str,
    pub reporting_currency: &'a str,
    pub as_of_date: &'a str,
    pub holdings: &'a IndexMap<String, f64>,
    pub betas_rel: &'a BetaMatrix,
    pub basis: &'a RelativeBasis,
    pub cov_1w_abs: &'a CovarianceMatrix,
    pub stats: &'a IndexMap<String, TickerRegressionStats>,
    pub factor_returns_weekly: Option<&'a TimeSeriesMatrix>,
    pub valuation: Option<&'a PortfolioValuationResponse>,
    pub var_horizon_weeks: f64,
}

fn align_factor_cov_1w(factors: &[String], cov_1w_abs: &CovarianceMatrix) -> DMatrix<f64> {
    let k = factors.len();
    let idx_map: HashMap<&str, usize> = cov_1w_abs
        .factors
        .iter()
        .enumerate()
        .map(|(i, f)| (f.as_str(), i))
        .collect();
    let mut cov_abs = DMatrix::<f64>::zeros(k, k);
    for (i, fi) in factors.iter().enumerate() {
        if let Some(&ci) = idx_map.get(fi.as_str()) {
            for (j, fj) in factors.iter().enumerate() {
                if let Some(&cj) = idx_map.get(fj.as_str()) {
                    let v = cov_1w_abs.data[ci][cj];
                    cov_abs[(i, j)] = if v.is_finite() { v } else { 0.0 };
                }
            }
        }
    }
    symmetrize_psd(&cov_abs, MIN_EIG_FLOOR)
}

/// Deterministic average-linkage hierarchical clustering ordering for a correlation matrix.
fn hierarchical_cluster_order(tickers: &[String], corr: &[Vec<f64>]) -> Vec<String> {
    let n = tickers.len();
    if n <= 2 {
        return tickers.to_vec();
    }
    let mut clusters: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();

    let dist = |i: usize, j: usize| -> f64 {
        let r = corr[i][j].clamp(-1.0, 1.0);
        (0.5 * (1.0 - r)).max(0.0).sqrt()
    };

    while clusters.len() > 1 {
        let mut best_pair = (0_usize, 1_usize);
        let mut best_d = f64::INFINITY;
        for a in 0..clusters.len() {
            for b in (a + 1)..clusters.len() {
                let mut sum = 0.0;
                let mut cnt = 0.0;
                for &i in &clusters[a] {
                    for &j in &clusters[b] {
                        sum += dist(i, j);
                        cnt += 1.0;
                    }
                }
                let avg = if cnt > 0.0 { sum / cnt } else { 1.0 };
                if avg < best_d {
                    best_d = avg;
                    best_pair = (a, b);
                }
            }
        }
        let (a, b) = best_pair;
        let right = clusters.remove(b);
        clusters[a].extend(right);
    }

    clusters
        .into_iter()
        .next()
        .unwrap_or_default()
        .into_iter()
        .map(|i| tickers[i].clone())
        .collect()
}

/// Compute comprehensive portfolio risk decomposition, correlation clustering, VaR/ES,
/// concentration metrics, and multi-account overlap detection.
pub fn compute_risk_analytics(input: &RiskAnalyticsInput<'_>) -> Result<RiskAnalyticsResponse> {
    let tickers: Vec<String> = input
        .holdings
        .iter()
        .filter(|(_, &w)| w.is_finite() && w.abs() > 1e-9)
        .map(|(t, _)| t.clone())
        .collect();
    let n = tickers.len();
    if n == 0 {
        return Err(NamiError::Validation(
            "Risk analytics requires at least one non-zero holding.".to_string(),
        ));
    }

    let factors = &input.betas_rel.factors;
    let k = factors.len();
    let w = DVector::from_fn(n, |i, _| input.holdings[&tickers[i]]);
    let is_cash: Vec<bool> = tickers.iter().map(|t| t == CASH_TICKER).collect();

    let mut b_rel = DMatrix::<f64>::zeros(k, n);
    let mut specific_var_1w = DVector::<f64>::zeros(n);
    for (j, ticker) in tickers.iter().enumerate() {
        if is_cash[j] {
            continue;
        }
        if let Some(row_idx) = input.betas_rel.ticker_index(ticker) {
            for f in 0..k {
                let b = input.betas_rel.rows[row_idx][f];
                b_rel[(f, j)] = if b.is_finite() { b } else { 0.0 };
            }
        }
        let idio_w = input
            .stats
            .get(ticker)
            .map(|s| s.idio_vol_weekly)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.025)
            .max(MIN_TICKER_IDIO_WEEKLY);
        specific_var_1w[j] = idio_w * idio_w;
    }

    let t_mat = build_t_matrix(factors, input.basis);
    let b_abs = t_mat.transpose() * &b_rel;
    let cov_abs_1w = align_factor_cov_1w(factors, input.cov_1w_abs);
    let cov_rel_1w = symmetrize_psd(&(&t_mat * &cov_abs_1w * t_mat.transpose()), MIN_EIG_FLOOR);
    let sigma_f_rel_ann = &cov_rel_1w * WEEKS_PER_YEAR;
    let sigma_fac_ann = b_rel.transpose() * &sigma_f_rel_ann * &b_rel;
    let specific_var_ann = &specific_var_1w * WEEKS_PER_YEAR;
    let sigma_ann = (&sigma_fac_ann + sigma_fac_ann.transpose()) * 0.5
        + DMatrix::from_diagonal(&specific_var_ann);

    let fac_var = w.dot(&(&sigma_fac_ann * &w)).max(0.0);
    let spec_var = w.dot(&(specific_var_ann.component_mul(&w))).max(0.0);
    let total_var = (fac_var + spec_var).max(0.0);
    let total_vol = total_var.sqrt();
    let factor_vol = fac_var.sqrt();
    let specific_vol = spec_var.sqrt();
    let systematic_share = if total_var > 1e-12 {
        (fac_var / total_var).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let idio_share = (1.0 - systematic_share).clamp(0.0, 1.0);

    // Euler MCTR / CCTR & Diversification Ratio.
    let sigma_w = &sigma_ann * &w;
    let mut weighted_standalone_vol = 0.0_f64;
    let mut risk_shares = vec![0.0_f64; n];
    let mut mctrs = vec![0.0_f64; n];
    let mut cctrs = vec![0.0_f64; n];
    for i in 0..n {
        let asset_vol = sigma_ann[(i, i)].max(0.0).sqrt();
        weighted_standalone_vol += w[i].abs() * asset_vol;
        if total_vol > 1e-10 {
            let mctr = sigma_w[i] / total_vol;
            let cctr = w[i] * mctr;
            mctrs[i] = mctr;
            cctrs[i] = cctr;
            risk_shares[i] = cctr / total_vol;
        }
    }
    let diversification_ratio = if total_vol > 1e-10 {
        (weighted_standalone_vol / total_vol).max(1.0)
    } else {
        1.0
    };

    // Absolute-unit portfolio factor exposures & factor risk group decomposition.
    let port_exp_abs = &b_abs * &w;
    let port_exp_rel = &b_rel * &w;
    let mut factor_exposures = IndexMap::with_capacity(k);
    let mut factor_risk_by_group: IndexMap<String, f64> = IndexMap::new();
    let cov_f_exp = &sigma_f_rel_ann * &port_exp_rel;
    for (fi, fname) in factors.iter().enumerate() {
        factor_exposures.insert(fname.clone(), port_exp_abs[fi]);
        let group_name = factor_by_name(fname)
            .map(|fd| fd.group.to_string())
            .unwrap_or_else(|| "other".to_string());
        let contrib_share = if total_var > 1e-12 {
            (port_exp_rel[fi] * cov_f_exp[fi]) / total_var
        } else {
            0.0
        };
        *factor_risk_by_group.entry(group_name).or_insert(0.0) += contrib_share;
    }

    // Build risk-vs-capital points. When an actual valuation is supplied, preserve distinct
    // instrument identities even when multiple positions map to the same analytical risk proxy
    // (splitting the proxy's Euler CCTR proportionally to each instrument's mapped proxy capital).
    let nav_reporting = input.valuation.map(|v| v.nav);
    let modeled_reporting = input.valuation.map(|v| v.modeled_capital());
    let mut risk_vs_capital: Vec<RiskVsCapitalPoint> = Vec::with_capacity(n);

    if let Some(val) = input.valuation {
        // Resolve proxy weights directly from structured `risk_proxy_weights` when present,
        // falling back to parsing legacy `risk_proxy_summary` ("Proxy (A 73% + B 27%)") only
        // for persisted pre-Phase-82 valuations that omit structured weights.
        let parse_proxy_weights = |p: &nami_core::wealth::ValuedPosition| -> Vec<(String, f64)> {
            if !p.risk_proxy_weights.is_empty() {
                let structured: Vec<(String, f64)> = p
                    .risk_proxy_weights
                    .iter()
                    .filter(|(_, w)| w.is_finite() && **w > 0.0)
                    .map(|(k, w)| (k.trim().to_ascii_uppercase(), *w))
                    .collect();
                if !structured.is_empty() {
                    return structured;
                }
            }
            let tk = p.ticker.trim().to_ascii_uppercase();
            if p.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::DirectModeled {
                if p.asset_class.is_cash_like() {
                    return vec![("CASH".to_string(), 1.0)];
                }
                return vec![(tk, 1.0)];
            }
            if p.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::ProxyModeled {
                if let Some(summary) = p.risk_proxy_summary.as_deref() {
                    if let (Some(l), Some(r)) = (summary.find('('), summary.rfind(')')) {
                        let inner = &summary[l + 1..r];
                        let body = inner.split(';').next().unwrap_or(inner);
                        let mut out = Vec::new();
                        for part in body.split('+') {
                            let toks: Vec<&str> = part.split_whitespace().collect();
                            if toks.len() >= 2 {
                                let ptk = toks[0].trim().to_ascii_uppercase();
                                let pct_str = toks[1].trim().trim_end_matches('%');
                                if let Ok(pct) = pct_str.parse::<f64>() {
                                    if pct.is_finite() && pct > 0.0 {
                                        out.push((ptk, pct / 100.0));
                                    }
                                }
                            }
                        }
                        if !out.is_empty() {
                            return out;
                        }
                    }
                }
            }
            Vec::new()
        };

        let proxy_idx_by_tk: HashMap<String, usize> = tickers
            .iter()
            .enumerate()
            .map(|(idx, t)| (t.to_ascii_uppercase(), idx))
            .collect();

        // Accumulate total mapped capital per proxy ticker so we can apportion proxy CCTR exactly.
        let mut total_mapped_mv_by_proxy: HashMap<String, f64> = HashMap::new();
        struct InstAgg {
            ticker: String,
            label: String,
            mtm: f64,
            sector: Option<String>,
            owner: Option<String>,
            accounts: Vec<String>,
            tags: Vec<String>,
            proxy_mv: HashMap<String, f64>,
            pricing_status: Option<nami_core::wealth::PricingStatus>,
            risk_coverage_status: Option<nami_core::wealth::RiskCoverageStatus>,
            risk_proxy_summary: Option<String>,
        }
        let mut by_inst: IndexMap<String, InstAgg> = IndexMap::new();
        for p in &val.positions {
            if p.is_liability {
                continue;
            }
            let Some(mv) = p.reporting_market_value else {
                continue;
            };
            if !mv.is_finite() || mv.abs() <= 1e-12 {
                continue;
            }
            let inst_key = p
                .instrument_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| p.ticker.trim().to_ascii_uppercase());
            let entry = by_inst.entry(inst_key).or_insert_with(|| InstAgg {
                ticker: p.ticker.trim().to_ascii_uppercase(),
                label: p.instrument_name.clone(),
                mtm: 0.0,
                sector: p.sector.clone(),
                owner: p.owner_label.clone(),
                accounts: Vec::new(),
                tags: Vec::new(),
                proxy_mv: HashMap::new(),
                pricing_status: Some(p.pricing_status),
                risk_coverage_status: Some(p.risk_coverage_status),
                risk_proxy_summary: p.risk_proxy_summary.clone(),
            });
            entry.mtm += mv;
            if let Some(acct) = p
                .account
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !entry.accounts.iter().any(|a| a == acct) {
                    entry.accounts.push(acct.to_string());
                }
            }
            // Preserve the most cautious pricing/coverage flag across lots of the same instrument.
            if p.pricing_status == nami_core::wealth::PricingStatus::Missing
                || p.pricing_status == nami_core::wealth::PricingStatus::Stale
            {
                entry.pricing_status = Some(p.pricing_status);
            }
            if p.risk_coverage_status == nami_core::wealth::RiskCoverageStatus::ProxyModeled {
                entry.risk_coverage_status = Some(p.risk_coverage_status);
                if entry.risk_proxy_summary.is_none() {
                    entry.risk_proxy_summary = p.risk_proxy_summary.clone();
                }
            }
            for t in &p.tags {
                if !entry.tags.contains(t) {
                    entry.tags.push(t.clone());
                }
            }
            for (ptk, frac) in parse_proxy_weights(p) {
                if proxy_idx_by_tk.contains_key(&ptk) {
                    let mapped = mv * frac;
                    *entry.proxy_mv.entry(ptk.clone()).or_insert(0.0) += mapped;
                    *total_mapped_mv_by_proxy.entry(ptk).or_insert(0.0) += mapped;
                }
            }
        }

        let gross_denom = val.gross_assets.max(1e-12);
        let mut mapped_proxies_covered: HashSet<String> = HashSet::new();
        for (_, agg) in &by_inst {
            if agg.proxy_mv.is_empty() {
                continue;
            }
            let mut rc_share = 0.0_f64;
            let mut cctr_sum = 0.0_f64;
            let mut mctr_weighted = 0.0_f64;
            let mut mapped_abs_sum = 0.0_f64;
            for (ptk, &pmv) in &agg.proxy_mv {
                if let Some(&idx) = proxy_idx_by_tk.get(ptk) {
                    let denom = total_mapped_mv_by_proxy.get(ptk).copied().unwrap_or(0.0);
                    let frac_of_proxy = if denom.abs() > 1e-12 {
                        pmv / denom
                    } else {
                        0.0
                    };
                    rc_share += risk_shares[idx] * frac_of_proxy;
                    cctr_sum += cctrs[idx] * frac_of_proxy;
                    mctr_weighted += mctrs[idx] * pmv.abs();
                    mapped_abs_sum += pmv.abs();
                    mapped_proxies_covered.insert(ptk.clone());
                }
            }
            let wt = agg.mtm / gross_denom;
            let mctr_eff = if mapped_abs_sum > 1e-12 {
                mctr_weighted / mapped_abs_sum
            } else {
                0.0
            };
            let ratio = if wt.abs() > 1e-6 {
                rc_share / wt.abs()
            } else {
                0.0
            };
            risk_vs_capital.push(RiskVsCapitalPoint {
                ticker: agg.ticker.clone(),
                label: agg.label.clone(),
                weight: wt,
                risk_contribution_share: rc_share,
                marginal_risk: mctr_eff,
                component_risk: cctr_sum,
                risk_to_capital_ratio: ratio,
                mtm_reporting: Some(agg.mtm),
                sector: agg.sector.clone(),
                owner: agg.owner.clone(),
                account: if agg.accounts.is_empty() {
                    None
                } else {
                    Some(agg.accounts.join(", "))
                },
                tags: agg.tags.clone(),
                pricing_status: agg.pricing_status,
                risk_coverage_status: agg.risk_coverage_status,
                risk_proxy_summary: agg.risk_proxy_summary.clone(),
            });
        }
        // Any remaining risk-book proxy tickers not attributed back to valuation positions
        // (e.g. synthetic or custom proxy allocations) remain represented cleanly.
        for i in 0..n {
            let key = tickers[i].to_ascii_uppercase();
            if mapped_proxies_covered.contains(&key) {
                continue;
            }
            let ratio = if w[i].abs() > 1e-6 {
                risk_shares[i] / w[i].abs()
            } else {
                0.0
            };
            risk_vs_capital.push(RiskVsCapitalPoint {
                ticker: tickers[i].clone(),
                label: tickers[i].clone(),
                weight: w[i],
                risk_contribution_share: risk_shares[i],
                marginal_risk: mctrs[i],
                component_risk: cctrs[i],
                risk_to_capital_ratio: ratio,
                mtm_reporting: modeled_reporting.map(|nav| nav * w[i]),
                sector: None,
                owner: None,
                account: None,
                tags: Vec::new(),
                pricing_status: None,
                risk_coverage_status: None,
                risk_proxy_summary: None,
            });
        }
    } else {
        for i in 0..n {
            let tk = &tickers[i];
            let ratio = if w[i].abs() > 1e-6 {
                risk_shares[i] / w[i].abs()
            } else {
                0.0
            };
            risk_vs_capital.push(RiskVsCapitalPoint {
                ticker: tk.clone(),
                label: tk.clone(),
                weight: w[i],
                risk_contribution_share: risk_shares[i],
                marginal_risk: mctrs[i],
                component_risk: cctrs[i],
                risk_to_capital_ratio: ratio,
                mtm_reporting: None,
                sector: None,
                owner: None,
                account: None,
                tags: Vec::new(),
                pricing_status: None,
                risk_coverage_status: None,
                risk_proxy_summary: None,
            });
        }
    }
    risk_vs_capital.sort_by(|a, b| {
        b.risk_contribution_share
            .abs()
            .total_cmp(&a.risk_contribution_share.abs())
    });

    // Correlation matrix + hierarchical clustering (exclude zero-vol CASH from correlation).
    let non_cash_idx: Vec<usize> = (0..n)
        .filter(|&i| !is_cash[i] && sigma_ann[(i, i)] > 1e-12)
        .collect();
    let corr_tickers: Vec<String> = non_cash_idx.iter().map(|&i| tickers[i].clone()).collect();
    let m = corr_tickers.len();
    let mut corr_mat = vec![vec![0.0_f64; m]; m];
    let mut pair_sum = 0.0_f64;
    let mut pair_cnt = 0_usize;
    for a in 0..m {
        let ia = non_cash_idx[a];
        let va = sigma_ann[(ia, ia)].sqrt();
        for b in 0..m {
            let ib = non_cash_idx[b];
            let vb = sigma_ann[(ib, ib)].sqrt();
            let r = if a == b {
                1.0
            } else if va > 1e-12 && vb > 1e-12 {
                (sigma_ann[(ia, ib)] / (va * vb)).clamp(-1.0, 1.0)
            } else {
                0.0
            };
            corr_mat[a][b] = r;
            if a < b {
                pair_sum += r;
                pair_cnt += 1;
            }
        }
    }
    let cluster_order = hierarchical_cluster_order(&corr_tickers, &corr_mat);
    let avg_pairwise_correlation = if pair_cnt > 0 {
        pair_sum / (pair_cnt as f64)
    } else {
        0.0
    };

    // Concentration metrics.
    let mut abs_weights: Vec<f64> = w.iter().map(|x| x.abs()).collect();
    let gross_w: f64 = abs_weights.iter().sum::<f64>().max(1e-12);
    for aw in &mut abs_weights {
        *aw /= gross_w;
    }
    abs_weights.sort_by(|a, b| b.total_cmp(a));
    let top_1_weight = abs_weights.first().copied().unwrap_or(0.0);
    let top_5_weight: f64 = abs_weights.iter().take(5).sum();
    let top_10_weight: f64 = abs_weights.iter().take(10).sum();
    let hhi_weights: f64 = abs_weights.iter().map(|x| x * x).sum();
    let effective_n_weights = if hhi_weights > 1e-12 {
        1.0 / hhi_weights
    } else {
        0.0
    };
    let rc_abs_sum: f64 = risk_shares.iter().map(|x| x.abs()).sum();
    let hhi_risk: f64 = if rc_abs_sum > 1e-12 {
        risk_shares
            .iter()
            .map(|x| (x.abs() / rc_abs_sum).powi(2))
            .sum()
    } else {
        0.0
    };
    let effective_n_risk = if hhi_risk > 1e-12 {
        1.0 / hhi_risk
    } else {
        0.0
    };

    let largest_sector = input
        .valuation
        .and_then(|v| v.by_sector.first())
        .map(|b| (b.label.clone(), b.weight));
    let largest_currency = input
        .valuation
        .and_then(|v| v.by_currency.first())
        .map(|b| (b.label.clone(), b.weight));
    let largest_theme = input
        .valuation
        .and_then(|v| v.by_tag_overlapping.first())
        .map(|b| (b.label.clone(), b.weight));

    // Historical VaR & Expected Shortfall (95% & 99%) scaled to horizon_weeks.
    let h_weeks = input.var_horizon_weeks.clamp(1.0, 52.0);
    let var_es = compute_var_es(
        &port_exp_abs,
        factors,
        total_vol,
        h_weeks,
        input.factor_returns_weekly,
        modeled_reporting,
    );

    // Overlapping exposure across multiple portfolios / accounts.
    let mut overlapping_exposures = Vec::new();
    if let Some(val) = input.valuation {
        let mut by_tk: IndexMap<String, (Vec<String>, Vec<String>, f64, f64)> = IndexMap::new();
        for p in &val.positions {
            let tk = p.ticker.trim().to_ascii_uppercase();
            if tk.is_empty() || tk.starts_with("CASH") {
                continue;
            }
            let e = by_tk
                .entry(tk)
                .or_insert_with(|| (Vec::new(), Vec::new(), 0.0, 0.0));
            let acct = p
                .account
                .clone()
                .unwrap_or_else(|| p.portfolio_name.clone());
            if !e.0.contains(&acct) {
                e.0.push(acct);
            }
            if !e.1.contains(&p.portfolio_name) {
                e.1.push(p.portfolio_name.clone());
            }
            e.2 += p.weight_nav.unwrap_or(0.0);
            e.3 += p.reporting_market_value.unwrap_or(0.0);
        }
        for (tk, (accounts, portfolios, total_w, total_mtm)) in by_tk {
            if accounts.len() > 1 || portfolios.len() > 1 {
                overlapping_exposures.push(OverlappingExposureEntry {
                    ticker: tk.clone(),
                    note: format!(
                        "{tk} is held across {} account(s) / {} portfolio(s) for combined weight {:.1}%.",
                        accounts.len(),
                        portfolios.len(),
                        total_w * 100.0
                    ),
                    accounts,
                    portfolios,
                    total_weight: total_w,
                    total_mtm_reporting: Some(total_mtm),
                });
            }
        }
        overlapping_exposures.sort_by(|a, b| b.total_weight.abs().total_cmp(&a.total_weight.abs()));
    }

    let mut model_notes = vec![
        "Structural covariance built from ridge-rel-v4 tiered market-orthogonal betas and Ledoit-Wolf shrunk 3Y weekly factor covariance.".to_string(),
        format!(
            "Systematic factors explain {:.1}% of total portfolio variance; idiosyncratic risk accounts for {:.1}%.",
            systematic_share * 100.0,
            idio_share * 100.0
        ),
    ];
    if let Some(val) = input.valuation {
        if val.coverage.unmodeled_weight > 0.01 {
            model_notes.push(format!(
                "{:.1}% of portfolio NAV is currently unmodeled in the equity/macro factor engine (included in MTM NAV, excluded from factor variance).",
                val.coverage.unmodeled_weight * 100.0
            ));
        }
    }

    Ok(RiskAnalyticsResponse {
        scope_label: input.scope_label.to_string(),
        reporting_currency: input.reporting_currency.to_string(),
        as_of_date: input.as_of_date.to_string(),
        nav_reporting,
        annualized_vol: total_vol,
        factor_vol,
        specific_vol,
        systematic_variance_share: systematic_share,
        idiosyncratic_variance_share: idio_share,
        diversification_ratio,
        factor_exposures,
        factor_risk_by_group,
        risk_vs_capital,
        correlation: CorrelationMatrixPayload {
            tickers: corr_tickers,
            matrix: corr_mat,
            cluster_order,
            avg_pairwise_correlation,
        },
        concentration: ConcentrationSummary {
            top_1_weight,
            top_5_weight,
            top_10_weight,
            effective_n_weights,
            effective_n_risk,
            hhi_weights,
            largest_sector,
            largest_currency,
            largest_theme,
        },
        var_es,
        overlapping_exposures,
        liquidity: input.valuation.map(|v| v.liquidity.clone()),
        coverage: input
            .valuation
            .map(|v| v.coverage.clone())
            .unwrap_or_default(),
        model_notes,
        valuation_unresolved: input.valuation.is_some_and(|v| v.valuation_unresolved),
        aggregation_conflicts: input
            .valuation
            .map(|v| v.aggregation_conflicts.clone())
            .unwrap_or_default(),
        run_manifest: None,
    })
}

fn compute_var_es(
    port_exp_abs: &DVector<f64>,
    factors: &[String],
    annualized_vol: f64,
    horizon_weeks: f64,
    factor_returns_weekly: Option<&TimeSeriesMatrix>,
    nav_reporting: Option<f64>,
) -> VarExpectedShortfall {
    let scale = (horizon_weeks / WEEKS_PER_YEAR).sqrt();
    let sigma_h = annualized_vol * scale;

    // Empirical historical simulation on weekly factor returns when available.
    if let Some(fr) = factor_returns_weekly {
        let mut col_indices: Vec<(usize, f64)> = Vec::new();
        for (fi, fname) in factors.iter().enumerate() {
            if let Some(ci) = fr.col_index(fname) {
                let e = port_exp_abs[fi];
                if e.is_finite() && e.abs() > 1e-12 {
                    col_indices.push((ci, e));
                }
            }
        }
        let mut weekly_rets: Vec<f64> = Vec::with_capacity(fr.n_rows());
        for row in &fr.rows {
            let mut r = 0.0;
            let mut valid = true;
            for &(ci, e) in &col_indices {
                let v = row[ci];
                if v.is_finite() {
                    r += e * v;
                } else {
                    valid = false;
                    break;
                }
            }
            if valid {
                weekly_rets.push(r * horizon_weeks.sqrt());
            }
        }
        if weekly_rets.len() >= 20 {
            let n = weekly_rets.len();
            // Compute empirical systematic variance so we can incorporate idiosyncratic
            // dispersion (`sigma_h^2 - sigma_sys_h^2`) rather than understating single-name risk.
            let mean_r = weekly_rets.iter().sum::<f64>() / (n as f64);
            let var_sys_h = if n > 1 {
                weekly_rets
                    .iter()
                    .map(|r| (r - mean_r).powi(2))
                    .sum::<f64>()
                    / ((n - 1) as f64)
            } else {
                0.0
            };
            let var_total_h = sigma_h * sigma_h;
            let var_idio_h = (var_total_h - var_sys_h).max(0.0);
            let idio_sigma_h = var_idio_h.sqrt();

            weekly_rets.sort_by(|a, b| a.total_cmp(b));
            let k95 = ((0.05 * n as f64).ceil() as usize).clamp(1, n);
            let k99 = ((0.01 * n as f64).ceil() as usize).clamp(1, n);
            let idx95 = k95 - 1;
            let idx99 = k99 - 1;
            let sys_var_95 = (-weekly_rets[idx95]).max(0.0);
            let sys_es_95 =
                (-weekly_rets[..k95].iter().sum::<f64>() / (k95 as f64)).max(sys_var_95);
            let sys_var_99 = (-weekly_rets[idx99]).max(0.0);
            let sys_es_99 =
                (-weekly_rets[..k99].iter().sum::<f64>() / (k99 as f64)).max(sys_var_99);

            // Quadrature combination of empirical systematic tail and independent Student-t5
            // idiosyncratic tail (matches factor-only when idio_sigma_h == 0, never understates).
            let var_95 = sys_var_95.hypot(1.561 * idio_sigma_h).min(0.99);
            let es_95 = sys_es_95.hypot(2.240 * idio_sigma_h).max(var_95).min(0.99);
            let var_99 = sys_var_99.hypot(2.607 * idio_sigma_h).max(var_95).min(0.99);
            let es_99 = sys_es_99.hypot(3.450 * idio_sigma_h).max(var_99).min(0.99);
            return VarExpectedShortfall {
                horizon_weeks,
                var_95_pct: var_95,
                es_95_pct: es_95,
                var_99_pct: var_99,
                es_99_pct: es_99,
                var_95_reporting: nav_reporting.map(|nav| nav * var_95),
                es_95_reporting: nav_reporting.map(|nav| nav * es_95),
                var_99_reporting: nav_reporting.map(|nav| nav * var_99),
                es_99_reporting: nav_reporting.map(|nav| nav * es_99),
                sample_weeks: n,
            };
        }
    }

    // Student-t5 standardized quantiles (unit variance, heavier tails than Normal).
    // For t_5 normalized to unit variance (scale sqrt(3/5)): VaR95 ≈ 1.56, ES95 ≈ 2.24, VaR99 ≈ 2.61, ES99 ≈ 3.45.
    let var_95 = (1.561 * sigma_h).min(0.99);
    let es_95 = (2.240 * sigma_h).min(0.99);
    let var_99 = (2.607 * sigma_h).min(0.99);
    let es_99 = (3.450 * sigma_h).min(0.99);
    VarExpectedShortfall {
        horizon_weeks,
        var_95_pct: var_95,
        es_95_pct: es_95,
        var_99_pct: var_99,
        es_99_pct: es_99,
        var_95_reporting: nav_reporting.map(|nav| nav * var_95),
        es_95_reporting: nav_reporting.map(|nav| nav * es_95),
        var_99_reporting: nav_reporting.map(|nav| nav * var_99),
        es_99_reporting: nav_reporting.map(|nav| nav * es_99),
        sample_weeks: 0,
    }
}

/// Closed-form minimum-Mahalanobis-norm reverse stress test:
/// finds the most historically plausible multi-factor shock vector `s*` that produces the
/// target portfolio loss `L` at `horizon_weeks`.
#[allow(clippy::too_many_arguments)]
pub fn compute_reverse_stress(
    scope_label: &str,
    reporting_currency: &str,
    nav_reporting: Option<f64>,
    liquid_assets_reporting: Option<f64>,
    factor_exposures_abs: &IndexMap<String, f64>,
    cov_1w_abs: &CovarianceMatrix,
    target_loss_pct: Option<f64>,
    target_loss_reporting: Option<f64>,
    horizon_weeks: f64,
    allowed_factors: &[String],
) -> Result<ReverseStressResponse> {
    let loss_pct = if let Some(pct) = target_loss_pct.filter(|v| v.is_finite() && v.abs() > 1e-6) {
        -pct.abs().clamp(0.005, 0.95)
    } else if let (Some(amt), Some(nav)) = (
        target_loss_reporting.filter(|v| v.is_finite() && v.abs() > 1e-6),
        nav_reporting.filter(|v| v.is_finite() && *v > 1e-6),
    ) {
        -(amt.abs() / nav).clamp(0.005, 0.95)
    } else {
        return Err(NamiError::Validation(
            "Provide target_loss_pct (e.g. -0.15) or target_loss_reporting with a priced portfolio NAV.".to_string(),
        ));
    };

    let allowed_upper: Vec<String> = allowed_factors
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();

    let h_weeks = horizon_weeks.clamp(1.0, 156.0);
    let cov_h = scale_covariance_for_horizon(cov_1w_abs, h_weeks)?;

    let active_factors: Vec<String> = cov_h
        .factors
        .iter()
        .filter(|f| {
            allowed_upper.is_empty() || allowed_upper.iter().any(|a| a == &f.to_ascii_uppercase())
        })
        .cloned()
        .collect();
    if active_factors.is_empty() {
        return Err(NamiError::Validation(
            "No eligible factors matched allowed_factors for reverse stress test.".to_string(),
        ));
    }

    let k = active_factors.len();
    let cov_mat = align_factor_cov_1w(&active_factors, &cov_h);
    let e = DVector::from_fn(k, |i, _| {
        factor_exposures_abs
            .get(&active_factors[i])
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
    });

    let sigma_e = &cov_mat * &e;
    let quad = e.dot(&sigma_e);
    if quad <= 1e-12 {
        return Err(NamiError::Validation(
            "Portfolio has near-zero systematic factor sensitivity in the selected factor set; reverse stress test cannot hit the target loss via systematic shocks alone.".to_string(),
        ));
    }

    // s* = (L / (e^T Sigma e)) * Sigma * e
    // Since s* is the unique rank-1 minimum-Mahalanobis projection along Sigma*e,
    // its Mahalanobis norm d_maha = |L| / sqrt(e^T Sigma e) is a 1-D standardized
    // portfolio shock (dof = 1, NOT k_eff — passing k_eff ~ 28 makes 4-5 sigma wipeouts
    // look "typical" against F(28, 5)).
    let s_star = &sigma_e * (loss_pct / quad);
    let achieved_loss_pct = e.dot(&s_star);
    let d_maha = loss_pct.abs() / quad.sqrt();
    let (_tail_p, plausibility_band) =
        classify_plausibility_student_t(d_maha, 1, DEFAULT_STUDENT_T_NU);
    let plausibility_label = format!("{plausibility_band:?}").to_ascii_lowercase();

    let mut factor_shocks = IndexMap::with_capacity(k);
    let mut factor_pnl_contributions = IndexMap::with_capacity(k);
    let mut drivers: Vec<(String, f64)> = Vec::with_capacity(k);
    for (i, fname) in active_factors.iter().enumerate() {
        let shock = s_star[i];
        let contrib = e[i] * shock;
        factor_shocks.insert(fname.clone(), shock);
        factor_pnl_contributions.insert(fname.clone(), contrib);
        if contrib.abs() > 1e-5 {
            drivers.push((fname.clone(), contrib));
        }
    }
    drivers.sort_by(|a, b| a.1.total_cmp(&b.1)); // most negative losses first
    let top_drivers: Vec<(String, f64)> = drivers.into_iter().take(6).collect();

    let achieved_loss_reporting = nav_reporting.map(|nav| nav * achieved_loss_pct);
    let target_loss_rep = nav_reporting.map(|nav| nav * loss_pct);
    let remaining_liquid_assets = match (liquid_assets_reporting, achieved_loss_reporting) {
        (Some(liq), Some(loss)) => Some((liq + loss).max(0.0)),
        _ => None,
    };

    let driver_summary = top_drivers
        .iter()
        .take(3)
        .map(|(f, c)| format!("{f} ({:+.1}%)", c * 100.0))
        .collect::<Vec<_>>()
        .join(", ");
    let explanation = format!(
        "Minimum-Mahalanobis shock over {:.0}W reaching {:+.1}% portfolio loss (d_M = {:.2}, {}). Primary drivers: {}.",
        h_weeks,
        achieved_loss_pct * 100.0,
        d_maha,
        plausibility_label,
        if driver_summary.is_empty() {
            "broad factor drawdown".to_string()
        } else {
            driver_summary
        }
    );

    Ok(ReverseStressResponse {
        scope_label: scope_label.to_string(),
        reporting_currency: reporting_currency.to_string(),
        nav_reporting,
        target_loss_pct: loss_pct,
        target_loss_reporting: target_loss_rep,
        achieved_loss_pct,
        achieved_loss_reporting,
        horizon_weeks: h_weeks,
        mahalanobis_distance: d_maha,
        plausibility_label,
        factor_shocks,
        factor_pnl_contributions,
        top_drivers,
        remaining_liquid_assets,
        explanation,
        run_manifest: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_analytics_euler_contributions_sum_to_one_and_reverse_stress_hits_exact_target() {
        let factors = vec!["SPY".to_string(), "XLK".to_string(), "TLT".to_string()];
        let betas = BetaMatrix {
            tickers: vec!["NVDA".to_string(), "JNJ".to_string()],
            factors: factors.clone(),
            rows: vec![vec![1.5, 0.9, -0.2], vec![0.6, -0.1, 0.2]],
        };
        let basis = RelativeBasis {
            market: "SPY".to_string(),
            loadings: IndexMap::new(),
        };
        let cov = CovarianceMatrix {
            factors: factors.clone(),
            data: vec![
                vec![0.0004, 0.0003, -0.0001],
                vec![0.0003, 0.0006, -0.00005],
                vec![-0.0001, -0.00005, 0.0002],
            ],
        };
        let mut stats = IndexMap::new();
        stats.insert(
            "NVDA".to_string(),
            TickerRegressionStats {
                r2: 0.65,
                r2_adj: Some(0.62),
                p_eff: Some(4.0),
                idio_vol_weekly: 0.04,
                n_obs: 156,
                beta_se: None,
            },
        );
        stats.insert(
            "JNJ".to_string(),
            TickerRegressionStats {
                r2: 0.55,
                r2_adj: Some(0.52),
                p_eff: Some(4.0),
                idio_vol_weekly: 0.015,
                n_obs: 156,
                beta_se: None,
            },
        );
        let mut holdings = IndexMap::new();
        holdings.insert("NVDA".to_string(), 0.5);
        holdings.insert("JNJ".to_string(), 0.5);

        let res = compute_risk_analytics(&RiskAnalyticsInput {
            scope_label: "Synthetic",
            reporting_currency: "USD",
            as_of_date: "2026-12-12",
            holdings: &holdings,
            betas_rel: &betas,
            basis: &basis,
            cov_1w_abs: &cov,
            stats: &stats,
            factor_returns_weekly: None,
            valuation: None,
            var_horizon_weeks: 4.0,
        })
        .unwrap();

        // Euler risk shares MUST sum to 1.0000!
        let rc_sum: f64 = res
            .risk_vs_capital
            .iter()
            .map(|p| p.risk_contribution_share)
            .sum();
        assert!((rc_sum - 1.0).abs() < 1e-6, "Euler RC sum = {rc_sum}");
        // NVDA (50% weight) should contribute > 70% of risk -> risk_to_capital_ratio > 1.4
        let nvda = res
            .risk_vs_capital
            .iter()
            .find(|p| p.ticker == "NVDA")
            .unwrap();
        assert!(nvda.risk_to_capital_ratio > 1.4);
        assert!(res.diversification_ratio >= 1.0);
        assert!(res.var_es.es_95_pct >= res.var_es.var_95_pct);

        // Reverse stress test MUST hit -15.0% target loss EXACTLY!
        let rev = compute_reverse_stress(
            "Synthetic",
            "USD",
            Some(100_000.0),
            Some(80_000.0),
            &res.factor_exposures,
            &cov,
            Some(-0.15),
            None,
            4.0,
            &[],
        )
        .unwrap();
        assert!((rev.achieved_loss_pct - (-0.15)).abs() < 1e-9);
        assert!((rev.achieved_loss_reporting.unwrap() - (-15_000.0)).abs() < 1e-5);
        assert!((rev.remaining_liquid_assets.unwrap() - 65_000.0).abs() < 1e-5);
        assert!(rev.mahalanobis_distance > 0.0);
        // 1-D rank-1 projection uses dof=1 so a ~4+ sigma wipeout is never misclassified "typical".
        let wipeout = compute_reverse_stress(
            "Synthetic",
            "USD",
            Some(100_000.0),
            Some(80_000.0),
            &res.factor_exposures,
            &cov,
            Some(-0.45),
            None,
            4.0,
            &[],
        )
        .unwrap();
        assert!(wipeout.mahalanobis_distance > 3.5);
        assert_ne!(
            wipeout.plausibility_label, "typical",
            "4+ sigma reverse-stress wipeout must not be labeled typical"
        );
    }
}
