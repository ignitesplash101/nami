use indexmap::IndexMap;

use nami_core::errors::{NamiError, Result};
use nami_core::matrix::{BetaMatrix, TickerRegressionStats, TimeSeriesMatrix};
use nami_core::portfolio::Portfolio;
use nami_core::schemas::{FactorShock, PortfolioPnL, SeverityLadder};
use nami_core::universe::factor_group_map;

use crate::attribution::{
    conditional_shapley_attribution, conditional_shapley_attribution_explicit,
    grouped_attribution_from_full, naive_attribution, DEFAULT_MIN_BACKGROUND_ROWS,
};
use crate::validation::MIN_ENVELOPE_COUNT_FOR_BAND_CHECK;

/// Per-ticker expected return given a factor shock vector.
///
/// Missing factors default to `0.0`. Unknown keys not in `betas.factors` return an error.
pub fn apply_shocks(
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
) -> Result<IndexMap<String, f64>> {
    let mut unknown: Vec<String> = shocks
        .keys()
        .filter(|k| betas.factor_index(k).is_none())
        .cloned()
        .collect();
    if !unknown.is_empty() {
        unknown.sort();
        return Err(NamiError::Validation(format!(
            "Unknown factors in shock dict: {unknown:?}. Valid factors: {:?}",
            betas.factors
        )));
    }

    let shock_vec: Vec<f64> = betas
        .factors
        .iter()
        .map(|f| shocks.get(f).copied().unwrap_or(0.0))
        .collect();

    let mut out = IndexMap::with_capacity(betas.tickers.len());
    for (ti, ticker) in betas.tickers.iter().enumerate() {
        let expected: f64 = betas.rows[ti]
            .iter()
            .zip(shock_vec.iter())
            .map(|(b, s)| b * s)
            .sum();
        out.insert(ticker.clone(), expected);
    }
    Ok(out)
}

/// Expected portfolio P&L under factor + optional periphery shocks, plus all 4 attribution variants.
pub fn portfolio_pnl(
    portfolio: &Portfolio,
    betas: &BetaMatrix,
    shocks: &IndexMap<String, f64>,
    periphery_shocks: Option<&IndexMap<String, f64>>,
    factor_returns_history: Option<&TimeSeriesMatrix>,
) -> Result<PortfolioPnL> {
    let mut missing: Vec<String> = portfolio
        .tickers()
        .into_iter()
        .filter(|t| betas.ticker_index(t).is_none())
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(NamiError::Internal(format!(
            "Beta matrix is missing rows for these portfolio tickers: {missing:?}"
        )));
    }

    let empty_periphery = IndexMap::new();
    let periphery = periphery_shocks.unwrap_or(&empty_periphery);
    let mut unknown_periphery: Vec<String> = periphery
        .keys()
        .filter(|t| !portfolio.holdings.contains_key(*t))
        .cloned()
        .collect();
    if !unknown_periphery.is_empty() {
        unknown_periphery.sort();
        return Err(NamiError::Validation(format!(
            "Periphery shocks for tickers not in portfolio: {unknown_periphery:?}"
        )));
    }

    let factor_returns_per_ticker = apply_shocks(betas, shocks)?;

    let mut by_ticker_factor = IndexMap::with_capacity(portfolio.holdings.len());
    let mut by_ticker_periphery = IndexMap::with_capacity(portfolio.holdings.len());
    let mut by_ticker_total = IndexMap::with_capacity(portfolio.holdings.len());
    let mut total_pnl = 0.0_f64;

    for (ticker, &weight) in &portfolio.holdings {
        let f_ret = factor_returns_per_ticker
            .get(ticker)
            .copied()
            .unwrap_or(0.0);
        let p_ret = periphery.get(ticker).copied().unwrap_or(0.0);
        let f_contrib = weight * f_ret;
        let p_contrib = weight * p_ret;
        let t_contrib = f_contrib + p_contrib;
        by_ticker_factor.insert(ticker.clone(), f_contrib);
        by_ticker_periphery.insert(ticker.clone(), p_contrib);
        by_ticker_total.insert(ticker.clone(), t_contrib);
        total_pnl += t_contrib;
    }

    let by_factor_naive = naive_attribution(betas, shocks, &portfolio.holdings);

    let mut by_factor_conditional_shapley = None;
    let mut by_factor_conditional_shapley_explicit = None;
    let mut by_factor_conditional_shapley_grouped = None;

    if let Some(history) = factor_returns_history {
        let group_map = factor_group_map();
        if let Ok(full) = conditional_shapley_attribution(
            betas,
            shocks,
            &portfolio.holdings,
            history,
            DEFAULT_MIN_BACKGROUND_ROWS,
        ) {
            by_factor_conditional_shapley_grouped = grouped_attribution_from_full(
                &full,
                betas,
                shocks,
                &portfolio.holdings,
                &group_map,
            )
            .ok();
            by_factor_conditional_shapley = Some(full);
        }
        by_factor_conditional_shapley_explicit = conditional_shapley_attribution_explicit(
            betas,
            shocks,
            &portfolio.holdings,
            history,
            DEFAULT_MIN_BACKGROUND_ROWS,
        )
        .ok();
    }

    Ok(PortfolioPnL {
        total_pnl,
        by_factor_naive,
        by_factor_conditional_shapley,
        by_factor_conditional_shapley_explicit,
        by_factor_conditional_shapley_grouped,
        by_ticker_factor,
        by_ticker_periphery,
        by_ticker_total,
    })
}

/// Factor-only portfolio P&L if a historical event's realized factor returns replayed.
///
/// `None` / non-finite returns contribute `0.0` and are excluded from `n_factors_covered`;
/// factor keys absent from `betas.factors` are ignored.
pub fn analog_replay_pnl(
    portfolio: &Portfolio,
    betas: &BetaMatrix,
    event_factor_returns: &IndexMap<String, Option<f64>>,
) -> (f64, usize) {
    let mut shocks = IndexMap::new();
    for (factor, maybe_val) in event_factor_returns {
        if betas.factor_index(factor).is_some() {
            if let Some(val) = maybe_val {
                if val.is_finite() {
                    shocks.insert(factor.clone(), *val);
                }
            }
        }
    }
    let covered = shocks.len();
    let per_ticker = apply_shocks(betas, &shocks).expect("filtered shocks are valid");
    let mut total = 0.0_f64;
    for (ticker, ret) in per_ticker {
        if let Some(&weight) = portfolio.holdings.get(&ticker) {
            total += weight * ret;
        }
    }
    (total, covered)
}

/// Return `(weekly_portfolio_idio_vol, episode_1sigma_band)` under cross-name and
/// cross-week independence. Names without a stats entry (such as `CASH`) contribute `0.0`.
pub fn portfolio_idio_band(
    stats: &IndexMap<String, TickerRegressionStats>,
    holdings: &IndexMap<String, f64>,
    horizon_weeks: f64,
) -> (f64, f64) {
    let mut variance = 0.0_f64;
    for (ticker, &weight) in holdings {
        if let Some(s) = stats.get(ticker) {
            variance += (weight * s.idio_vol_weekly).powi(2);
        }
    }
    let weekly = variance.sqrt();
    let band = weekly * horizon_weeks.max(0.0).sqrt();
    (weekly, band)
}

/// Envelope-constrained worst / base / best P&L vertex over the per-factor `[p10, p90]` box.
///
/// Banded factors (`count >= 3` with finite `p10`/`p90`) are pushed to whichever band edge
/// is adverse/favorable for this book's exposure `E_f = sum_t w_t * beta_{t,f}`. Low-evidence
/// factors are held at their proposed values; removed (`0.0`) shocks contribute nothing;
/// `periphery_total` rides along unchanged.
pub fn compute_severity_ladder(
    portfolio: &Portfolio,
    betas: &BetaMatrix,
    factor_shocks: &[FactorShock],
    factor_envelope: &IndexMap<String, IndexMap<String, f64>>,
    periphery_total: f64,
) -> SeverityLadder {
    let exposures = betas.portfolio_exposures(&portfolio.holdings);

    let mut worst = periphery_total;
    let mut base = periphery_total;
    let mut best = periphery_total;
    let mut n_banded = 0usize;
    let mut n_held = 0usize;

    for fs in factor_shocks {
        if fs.shock == 0.0 {
            continue;
        }
        let Some(&exposure) = exposures.get(&fs.factor) else {
            continue;
        };
        let base_contrib = exposure * fs.shock;
        base += base_contrib;

        let env = factor_envelope.get(&fs.factor);
        let count = env.and_then(|e| e.get("count").copied());
        let p10 = env.and_then(|e| e.get("p10").copied());
        let p90 = env.and_then(|e| e.get("p90").copied());

        let banded = matches!(
            (count, p10, p90),
            (Some(c), Some(lo), Some(hi))
                if c.is_finite()
                    && c >= MIN_ENVELOPE_COUNT_FOR_BAND_CHECK as f64
                    && lo.is_finite()
                    && hi.is_finite()
        );

        if banded {
            let lo = exposure * p10.unwrap();
            let hi = exposure * p90.unwrap();
            worst += lo.min(hi);
            best += lo.max(hi);
            n_banded += 1;
        } else {
            worst += base_contrib;
            best += base_contrib;
            n_held += 1;
        }
    }

    SeverityLadder {
        worst_pnl: worst,
        base_pnl: base,
        best_pnl: best,
        n_banded,
        n_held,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_shocks_and_portfolio_pnl_linearity_with_periphery() {
        let betas = BetaMatrix {
            tickers: vec!["AAPL".into(), "MSFT".into()],
            factors: vec!["SPY".into(), "VIX".into()],
            rows: vec![vec![1.0, 0.0], vec![0.0, 1.0]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".into(), 0.6);
        holdings.insert("MSFT".into(), 0.4);
        let portfolio = Portfolio::new("x", "x", holdings, None).unwrap();

        let mut shocks = IndexMap::new();
        shocks.insert("SPY".into(), -0.10);
        shocks.insert("VIX".into(), 0.50);
        let mut periphery = IndexMap::new();
        periphery.insert("AAPL".into(), -0.15);

        let pnl = portfolio_pnl(&portfolio, &betas, &shocks, Some(&periphery), None).unwrap();
        assert!((pnl.total_pnl - 0.05).abs() < 1e-12);
        assert!((pnl.by_ticker_total["AAPL"] - (-0.15)).abs() < 1e-12);
        assert!((pnl.by_ticker_total["MSFT"] - 0.20).abs() < 1e-12);
        assert!((pnl.by_ticker_periphery["AAPL"] - (-0.09)).abs() < 1e-12);
        assert_eq!(pnl.by_ticker_periphery["MSFT"], 0.0);

        let naive_sum: f64 = pnl.by_factor_naive.values().sum();
        let periph_sum: f64 = pnl.by_ticker_periphery.values().sum();
        assert!((naive_sum + periph_sum - pnl.total_pnl).abs() < 1e-12);
    }

    #[test]
    fn analog_replay_and_idio_band_handle_missing_and_cash() {
        let betas = BetaMatrix {
            tickers: vec!["AAPL".into(), "CASH".into()],
            factors: vec!["SPY".into(), "VIX".into()],
            rows: vec![vec![1.0, 0.5], vec![0.0, 0.0]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".into(), 0.6);
        holdings.insert("CASH".into(), 0.4);
        let portfolio = Portfolio::new("x", "x", holdings.clone(), None).unwrap();

        let mut ev = IndexMap::new();
        ev.insert("SPY".into(), Some(-0.25));
        ev.insert("VIX".into(), None);
        ev.insert("XLC".into(), Some(0.50)); // ignored (not in betas)

        let (pnl, covered) = analog_replay_pnl(&portfolio, &betas, &ev);
        assert!((pnl - (-0.15)).abs() < 1e-12);
        assert_eq!(covered, 1);

        let mut stats = IndexMap::new();
        stats.insert(
            "AAPL".into(),
            TickerRegressionStats {
                r2: 0.9,
                n_obs: 100,
                idio_vol_weekly: 0.02,
                r2_adj: None,
                p_eff: None,
                beta_se: None,
            },
        );
        let (weekly, band) = portfolio_idio_band(&stats, &holdings, 4.0);
        assert!((weekly - 0.012).abs() < 1e-12);
        assert!((band - 0.024).abs() < 1e-12);
    }

    #[test]
    fn severity_ladder_handles_negative_exposure_and_low_evidence() {
        // Negative exposure on VIX flips which of p10/p90 is adverse vs favorable!
        let betas = BetaMatrix {
            tickers: vec!["AAPL".into()],
            factors: vec!["SPY".into(), "VIX".into(), "XLC".into()],
            rows: vec![vec![1.0, -0.1, 0.5]],
        };
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".into(), 1.0);
        let portfolio = Portfolio::new("x", "x", holdings, None).unwrap();

        let shocks = vec![
            FactorShock {
                factor: "SPY".into(),
                shock: -0.10,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "VIX".into(),
                shock: 0.40,
                reasoning: "x".into(),
            },
            FactorShock {
                factor: "XLC".into(),
                shock: -0.06,
                reasoning: "low count".into(),
            },
            FactorShock {
                factor: "XLK".into(),
                shock: 0.0,
                reasoning: "removed".into(),
            },
        ];

        let mut env = IndexMap::new();
        let mut spy = IndexMap::new();
        spy.insert("p10".into(), -0.20);
        spy.insert("p90".into(), -0.02);
        spy.insert("count".into(), 4.0);
        env.insert("SPY".into(), spy);

        let mut vix = IndexMap::new();
        vix.insert("p10".into(), 0.10);
        vix.insert("p90".into(), 0.80);
        vix.insert("count".into(), 4.0);
        env.insert("VIX".into(), vix);

        let mut xlc = IndexMap::new();
        xlc.insert("p10".into(), -0.15);
        xlc.insert("p90".into(), 0.0);
        xlc.insert("count".into(), 2.0);
        env.insert("XLC".into(), xlc);

        let ladder = compute_severity_ladder(&portfolio, &betas, &shocks, &env, -0.01);
        assert_eq!(ladder.n_banded, 2);
        assert_eq!(ladder.n_held, 1);
        // base = -0.01 + (-0.10) + (-0.04) + (-0.03) = -0.18
        // worst = -0.01 + (-0.20) + (-0.08) + (-0.03) = -0.32
        // best  = -0.01 + (-0.02) + (-0.01) + (-0.03) = -0.07
        assert!((ladder.base_pnl - (-0.18)).abs() < 1e-12);
        assert!((ladder.worst_pnl - (-0.32)).abs() < 1e-12);
        assert!((ladder.best_pnl - (-0.07)).abs() < 1e-12);
        assert!(ladder.worst_pnl <= ladder.base_pnl && ladder.base_pnl <= ladder.best_pnl);
    }
}
