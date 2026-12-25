//! Transaction-aware portfolio performance, XIRR/MWR, TWR, drawdown, and attribution engine.
//!
//! Never fabricates historical performance when transaction or historical NAV records are
//! absent: sets `data_basis` explicitly (`actual_transactions`, `snapshot_reconstructed`, or
//! `insufficient_history`) and returns `None` for metrics that require unavailable history.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::Datelike;
use chrono::NaiveDate;
use indexmap::IndexMap;
use nami_core::wealth::{
    MonthlyReturnCell, NavHistoryPoint, PerformanceAnalyticsResponse, PerformanceAttributionRow,
    PortfolioValuationResponse, TransactionKind, TransactionRecord,
};

#[derive(Debug, Clone)]
pub struct PerformanceInput<'a> {
    pub scope_label: &'a str,
    pub reporting_currency: &'a str,
    pub as_of_date: NaiveDate,
    pub current_valuation: Option<&'a PortfolioValuationResponse>,
    pub transactions: &'a [TransactionRecord],
    /// Historical dated NAV observations already converted into `reporting_currency`.
    pub nav_observations: &'a [(NaiveDate, f64)],
    /// `usd_per_unit` map for converting transaction amounts into `reporting_currency`.
    pub usd_per_unit: &'a HashMap<String, f64>,
    /// Optional dated benchmark price/index series for relative return, TE, and IR.
    pub benchmark_series: Option<&'a [(NaiveDate, f64)]>,
}

/// Reporting-currency value of one unit of the transaction's currency, or `None` when a
/// rate is missing.
fn reporting_rate(
    tx: &TransactionRecord,
    reporting: &str,
    usd_per_unit: &HashMap<String, f64>,
) -> Option<f64> {
    let from = tx.currency.trim().to_ascii_uppercase();
    let to = reporting.trim().to_ascii_uppercase();
    if from == to {
        return Some(1.0);
    }
    let usd_per = |ccy: &str| {
        if ccy == "USD" {
            Some(1.0)
        } else {
            usd_per_unit.get(ccy).copied()
        }
    };
    let rate = tx
        .fx_rate_to_usd
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| usd_per(&from))?
        / usd_per(&to)?;
    (rate.is_finite() && rate > 0.0).then_some(rate)
}

/// Solve annualized Money-Weighted Return (XIRR) for dated cashflows `(date, cf)` where
/// contributions are negative and terminal value / withdrawals are positive.
pub fn compute_xirr(cashflows: &[(NaiveDate, f64)]) -> Option<f64> {
    if cashflows.len() < 2 {
        return None;
    }
    let has_pos = cashflows.iter().any(|(_, c)| *c > 1e-9);
    let has_neg = cashflows.iter().any(|(_, c)| *c < -1e-9);
    if !has_pos || !has_neg {
        return None;
    }
    let d0 = cashflows.iter().map(|(d, _)| *d).min()?;
    let d_max = cashflows.iter().map(|(d, _)| *d).max()?;
    if (d_max - d0).num_days() < 1 {
        return None;
    }

    let items: Vec<(f64, f64)> = cashflows
        .iter()
        .map(|(d, cf)| (((*d - d0).num_days() as f64) / 365.25, *cf))
        .collect();

    let npv = |r: f64| -> f64 {
        items
            .iter()
            .map(|(t, cf)| cf / (1.0 + r).powf(*t))
            .sum::<f64>()
    };
    let d_npv = |r: f64| -> f64 {
        items
            .iter()
            .map(|(t, cf)| -t * cf / (1.0 + r).powf(*t + 1.0))
            .sum::<f64>()
    };

    // Attempt Newton-Raphson from several starting guesses.
    for &init in &[0.08_f64, 0.0, -0.2, 0.25] {
        let mut r = init;
        for _ in 0..80 {
            if r <= -0.995 || r > 50.0 || !r.is_finite() {
                break;
            }
            let f = npv(r);
            if f.abs() < 1e-7 {
                return Some(r);
            }
            let df = d_npv(r);
            if df.abs() < 1e-12 || !df.is_finite() {
                break;
            }
            let step = (f / df).clamp(-0.5, 0.5);
            r -= step;
        }
        if r > -0.995 && r <= 50.0 && npv(r).abs() < 1e-5 {
            return Some(r);
        }
    }

    // Robust bisection fallback over [-0.95, 10.0] using coarse sign-change scan.
    let grid = [
        -0.95, -0.80, -0.50, -0.25, -0.10, 0.0, 0.10, 0.25, 0.50, 1.0, 2.5, 5.0, 10.0,
    ];
    for w in grid.windows(2) {
        let (mut lo, mut hi) = (w[0], w[1]);
        let mut f_lo = npv(lo);
        let f_hi = npv(hi);
        if !f_lo.is_finite() || !f_hi.is_finite() {
            continue;
        }
        if f_lo * f_hi <= 0.0 {
            for _ in 0..100 {
                let mid = 0.5 * (lo + hi);
                let f_mid = npv(mid);
                if f_mid.abs() < 1e-7 || (hi - lo) < 1e-9 {
                    return Some(mid);
                }
                if f_lo * f_mid <= 0.0 {
                    hi = mid;
                } else {
                    lo = mid;
                    f_lo = f_mid;
                }
            }
            return Some(0.5 * (lo + hi));
        }
    }

    None
}

/// Days a snapshot may sit before a month or year starts and still mark its opening value.
const PERIOD_START_SLACK_DAYS: i64 = 7;
/// Longest gap between two NAVs whose return can be credited to a single month.
const MAX_SINGLE_MONTH_DAYS: i64 = 45;
/// Annualizing a shorter history turns noise into huge yearly rates.
const MIN_ANNUALIZED_DAYS: i64 = 30;

/// A return measured between two dated NAVs.
#[derive(Clone, Copy)]
struct SubReturn {
    from: NaiveDate,
    to: NaiveDate,
    value: f64,
}

impl SubReturn {
    fn days(&self) -> i64 {
        (self.to - self.from).num_days()
    }

    /// Length in years of trading days, so a weekend adds no risk of its own.
    fn years(&self) -> f64 {
        let weekdays = self
            .from
            .iter_days()
            .skip(1)
            .take(self.days().max(0) as usize)
            .filter(|d| d.weekday().num_days_from_monday() < 5)
            .count();
        weekdays.max(1) as f64 / 261.0
    }
}

fn compound(returns: impl Iterator<Item = f64>) -> f64 {
    returns.fold(1.0, |acc, r| acc * (1.0 + r)) - 1.0
}

/// Return since `start`, or `None` when no NAV was recorded near it: the first return would
/// then reach back into an earlier period.
fn return_since(sub_returns: &[SubReturn], start: NaiveDate) -> Option<f64> {
    let inside: Vec<&SubReturn> = sub_returns.iter().filter(|r| r.to >= start).collect();
    let first = inside.first()?;
    ((start - first.from).num_days() <= PERIOD_START_SLACK_DAYS)
        .then(|| compound(inside.iter().map(|r| r.value)))
}

/// Yearly mean and variance from returns over unequal gaps: each one is measured against its
/// own length, so one quarter and one day are not averaged as if they were alike.
fn annual_mean_and_variance(items: &[(f64, f64)]) -> (f64, f64) {
    let years: f64 = items.iter().map(|(_, t)| t).sum();
    let mean = items.iter().map(|(r, _)| r).sum::<f64>() / years;
    let variance = items
        .iter()
        .map(|(r, t)| (r - mean * t).powi(2) / t)
        .sum::<f64>()
        / (items.len() - 1).max(1) as f64;
    (mean, variance)
}

#[derive(Default)]
struct CostLotState {
    shares: f64,
    total_cost_reporting: f64,
}

/// Compute complete transaction-aware performance, drawdown, XIRR/TWR, and attribution analytics.
pub fn compute_performance_analytics(input: &PerformanceInput<'_>) -> PerformanceAnalyticsResponse {
    let mut txs: Vec<&TransactionRecord> = input.transactions.iter().collect();
    txs.sort_by_key(|t| (t.trade_date, t.created_at));

    let mut cost_lots: HashMap<(String, String), CostLotState> = HashMap::new();
    let mut realized_by_ticker: HashMap<String, f64> = HashMap::new();
    let mut income_by_ticker: HashMap<String, f64> = HashMap::new();

    let mut realized_pnl = 0.0_f64;
    let mut dividend_income = 0.0_f64;
    let mut interest_income = 0.0_f64;
    let mut total_fees = 0.0_f64;
    let mut total_taxes = 0.0_f64;
    let mut net_external_cashflows = 0.0_f64;

    // External cashflows by date: +ve = inflow into portfolio (deposit/buy funded externally),
    // -ve = outflow (withdrawal).
    let mut ext_cf_by_date: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    let mut contributions_by_date: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    let mut withdrawals_by_date: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    let mut income_by_date: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    let mut xirr_cfs: Vec<(NaiveDate, f64)> = Vec::new();

    let mut unconverted: Vec<String> = Vec::new();

    // Without cash in the book, the money for a purchase comes from outside it and the money
    // from a sale or dividend leaves it. Treating those as internal would report every
    // purchase as an investment gain. A portfolio with deposits or withdrawals of its own
    // already records that money.
    let holds_no_cash = input
        .current_valuation
        .is_some_and(|v| !v.positions.iter().any(|p| p.asset_class.is_cash_like()));
    let portfolios_with_flows: HashSet<&str> = txs
        .iter()
        .filter(|t| {
            matches!(
                t.kind,
                TransactionKind::Deposit | TransactionKind::Withdrawal
            )
        })
        .map(|t| t.portfolio_id.as_str())
        .collect();
    let mut counted_trade_flows = false;

    for tx in &txs {
        let Some(rate) = reporting_rate(tx, input.reporting_currency, input.usd_per_unit) else {
            unconverted.push(tx.currency.trim().to_ascii_uppercase());
            continue;
        };
        let amt = tx.gross_amount.abs() * rate;
        let fee = tx.fee.abs() * rate;
        let tax = tx.tax.abs() * rate;
        let traded = if amt > 0.0 {
            amt
        } else {
            tx.quantity.abs() * tx.price.unwrap_or(0.0).abs() * rate
        };
        total_fees += fee;
        total_taxes += tax;

        let ticker_key = tx.ticker.trim().to_ascii_uppercase();
        let lot_key = (tx.portfolio_id.clone(), ticker_key.clone());

        if holds_no_cash && !portfolios_with_flows.contains(tx.portfolio_id.as_str()) {
            let paid_in = match tx.kind {
                TransactionKind::Buy => traded + fee + tax,
                TransactionKind::Sell => fee + tax - traded,
                TransactionKind::Dividend | TransactionKind::Interest => fee + tax - amt,
                _ => 0.0,
            };
            if paid_in != 0.0 {
                counted_trade_flows = true;
                net_external_cashflows += paid_in;
                *ext_cf_by_date.entry(tx.trade_date).or_insert(0.0) += paid_in;
                let side = if paid_in > 0.0 {
                    &mut contributions_by_date
                } else {
                    &mut withdrawals_by_date
                };
                *side.entry(tx.trade_date).or_insert(0.0) += paid_in.abs();
                xirr_cfs.push((tx.trade_date, -paid_in));
            }
        }

        match tx.kind {
            TransactionKind::Buy => {
                let qty = tx.quantity.abs();
                let cost = traded + fee;
                let st = cost_lots.entry(lot_key).or_default();
                st.shares += qty;
                st.total_cost_reporting += cost;
            }
            TransactionKind::Sell => {
                let qty = tx.quantity.abs();
                let proceeds = traded - fee - tax;
                let st = cost_lots.entry(lot_key).or_default();
                if st.shares > 1e-12 && qty > 0.0 {
                    let sold = qty.min(st.shares);
                    let avg_cost = st.total_cost_reporting / st.shares;
                    let cost_basis_sold = sold * avg_cost;
                    let gain = proceeds - cost_basis_sold;
                    realized_pnl += gain;
                    *realized_by_ticker.entry(ticker_key).or_insert(0.0) += gain;
                    st.shares = (st.shares - sold).max(0.0);
                    st.total_cost_reporting = (st.total_cost_reporting - cost_basis_sold).max(0.0);
                }
            }
            TransactionKind::Split => {
                if tx.quantity.is_finite() && tx.quantity > 0.0 {
                    let st = cost_lots.entry(lot_key).or_default();
                    st.shares *= tx.quantity;
                }
            }
            TransactionKind::Deposit => {
                net_external_cashflows += amt;
                *ext_cf_by_date.entry(tx.trade_date).or_insert(0.0) += amt;
                *contributions_by_date.entry(tx.trade_date).or_insert(0.0) += amt;
                xirr_cfs.push((tx.trade_date, -amt));
            }
            TransactionKind::Withdrawal => {
                net_external_cashflows -= amt;
                *ext_cf_by_date.entry(tx.trade_date).or_insert(0.0) -= amt;
                *withdrawals_by_date.entry(tx.trade_date).or_insert(0.0) += amt;
                xirr_cfs.push((tx.trade_date, amt));
            }
            TransactionKind::Dividend => {
                let net_div = (amt - tax - fee).max(0.0);
                dividend_income += net_div;
                *income_by_date.entry(tx.trade_date).or_insert(0.0) += net_div;
                if !ticker_key.is_empty() {
                    *income_by_ticker.entry(ticker_key).or_insert(0.0) += net_div;
                }
            }
            TransactionKind::Interest => {
                let net_int = (amt - tax - fee).max(0.0);
                interest_income += net_int;
                *income_by_date.entry(tx.trade_date).or_insert(0.0) += net_int;
                if !ticker_key.is_empty() {
                    *income_by_ticker.entry(ticker_key).or_insert(0.0) += net_int;
                }
            }
            TransactionKind::Fee => {
                total_fees += amt;
            }
            TransactionKind::Tax => {
                total_taxes += amt;
            }
            TransactionKind::Transfer
            | TransactionKind::CorporateAction
            | TransactionKind::FxConversion => {}
        }
    }

    // Combine historical NAV observations + latest live MTM valuation.
    let mut nav_map: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    for &(dt, nav) in input.nav_observations {
        if nav.is_finite() {
            nav_map.insert(dt, nav);
        }
    }
    if let Some(val) = input.current_valuation {
        if val.nav.is_finite() && val.nav.abs() > 0.0 {
            nav_map.insert(input.as_of_date, val.nav);
        }
    }

    let sorted_navs: Vec<(NaiveDate, f64)> = nav_map.into_iter().collect();
    let has_txs = !txs.is_empty();
    let (data_basis, data_basis_note) = if sorted_navs.len() >= 2 && has_txs {
        (
            "actual_transactions".to_string(),
            format!(
                "Computed from {} transaction record(s) and {} dated NAV observation(s).",
                txs.len(),
                sorted_navs.len()
            ),
        )
    } else if sorted_navs.len() >= 2 {
        (
            "snapshot_reconstructed".to_string(),
            format!(
                "Reconstructed from {} dated portfolio/group snapshot NAV observation(s); record cashflow transactions for exact MWR/XIRR.",
                sorted_navs.len()
            ),
        )
    } else {
        (
            "insufficient_history".to_string(),
            "Fewer than two dated NAV observations exist; save snapshots or record transactions over time to unlock historical TWR, drawdown, and monthly heatmaps. No historical returns were fabricated.".to_string(),
        )
    };

    // Benchmark lookup helper (last observation <= date).
    let bench_lookup = |dt: NaiveDate| -> Option<f64> {
        let series = input.benchmark_series?;
        let mut best: Option<f64> = None;
        for &(bd, bp) in series {
            if bd <= dt && bp.is_finite() && bp > 0.0 {
                best = Some(bp);
            }
        }
        best
    };

    // Build NAV history, sub-period TWR returns, drawdowns, and monthly returns.
    let mut nav_history: Vec<NavHistoryPoint> = Vec::with_capacity(sorted_navs.len());
    let mut sub_returns: Vec<SubReturn> = Vec::new();
    let mut bench_sub_returns: Vec<f64> = Vec::new();

    let mut peak_twr_index = 1.0_f64;
    let mut twr_index = 1.0_f64;
    let mut max_drawdown = 0.0_f64;
    let mut peak_date: Option<NaiveDate> = None;
    let mut trough_date: Option<NaiveDate> = None;
    let mut max_dd_peak_date: Option<NaiveDate> = None;
    let mut recovery_days: Option<i64> = None;

    let first_nav = sorted_navs.first().map(|(_, v)| *v).unwrap_or(0.0);
    // The first NAV already holds everything paid in or out up to that day.
    let net_flows_in_first_nav: f64 = sorted_navs.first().map_or(0.0, |(first, _)| {
        ext_cf_by_date.range(..=*first).map(|(_, v)| *v).sum()
    });
    let first_bench = sorted_navs.first().and_then(|(d, _)| bench_lookup(*d));

    for (idx, &(dt, nav)) in sorted_navs.iter().enumerate() {
        let prev_dt = if idx > 0 {
            Some(sorted_navs[idx - 1].0)
        } else {
            None
        };

        let period_cf: f64 = ext_cf_by_date
            .iter()
            .filter(|(d, _)| match prev_dt {
                Some(pd) => **d > pd && **d <= dt,
                None => **d <= dt,
            })
            .map(|(_, v)| *v)
            .fold(0.0, |a, b| a + b);

        let running_contrib: f64 = contributions_by_date
            .iter()
            .filter(|(d, _)| **d <= dt)
            .map(|(_, v)| *v)
            .fold(0.0, |a, b| a + b);
        let running_withdraw: f64 = withdrawals_by_date
            .iter()
            .filter(|(d, _)| **d <= dt)
            .map(|(_, v)| *v)
            .fold(0.0, |a, b| a + b);
        let running_income: f64 = income_by_date
            .iter()
            .filter(|(d, _)| **d <= dt)
            .map(|(_, v)| *v)
            .fold(0.0, |a, b| a + b);

        if let Some(pd) = prev_dt {
            let prev_nav = sorted_navs[idx - 1].1;
            // Money counts only for the days it was invested (Modified Dietz).
            let days = (dt - pd).num_days().max(1) as f64;
            let invested_cf: f64 = ext_cf_by_date
                .iter()
                .filter(|(d, _)| **d > pd && **d <= dt)
                .map(|(d, cf)| cf * (dt - *d).num_days() as f64 / days)
                .sum();
            let denom = prev_nav + invested_cf;
            let r = if denom > 1e-9 {
                (nav - prev_nav - period_cf) / denom
            } else {
                0.0
            };
            let clamped_r = r.clamp(-0.99, 10.0);
            twr_index *= 1.0 + clamped_r;
            sub_returns.push(SubReturn {
                from: pd,
                to: dt,
                value: clamped_r,
            });

            if let (Some(b0), Some(b1)) = (bench_lookup(pd), bench_lookup(dt)) {
                if b0 > 0.0 {
                    bench_sub_returns.push((b1 / b0) - 1.0);
                }
            }
        } else {
            peak_date = Some(dt);
        }

        if twr_index >= peak_twr_index {
            if max_dd_peak_date.is_some() && recovery_days.is_none() {
                if let Some(td) = trough_date {
                    recovery_days = Some((dt - td).num_days().max(0));
                }
            }
            peak_twr_index = twr_index;
            peak_date = Some(dt);
        }
        let dd = if peak_twr_index > 0.0 {
            (twr_index / peak_twr_index) - 1.0
        } else {
            0.0
        };
        if dd < max_drawdown {
            max_drawdown = dd;
            max_dd_peak_date = peak_date;
            trough_date = Some(dt);
            recovery_days = None;
        }

        let bench_indexed = match (first_bench, bench_lookup(dt)) {
            (Some(b0), Some(bt)) if b0 > 0.0 && first_nav.abs() > 0.0 => {
                Some(first_nav * (bt / b0))
            }
            _ => None,
        };

        let cum_gains =
            nav - first_nav - (running_contrib - running_withdraw - net_flows_in_first_nav);
        nav_history.push(NavHistoryPoint {
            date: dt.to_string(),
            nav,
            cumulative_contributions: running_contrib,
            cumulative_withdrawals: running_withdraw,
            cumulative_gains: cum_gains,
            cumulative_income: running_income,
            drawdown: dd,
            benchmark_indexed: bench_indexed,
        });
    }

    // Summary time-series metrics.
    let twr_total = if !sub_returns.is_empty() {
        Some(twr_index - 1.0)
    } else {
        None
    };

    let twr_annualized = match (twr_total, sorted_navs.first(), sorted_navs.last()) {
        (Some(tot), Some((d0, _)), Some((d1, _)))
            if (*d1 - *d0).num_days() >= MIN_ANNUALIZED_DAYS && tot > -1.0 =>
        {
            let years = ((*d1 - *d0).num_days() as f64) / 365.25;
            Some((1.0 + tot).powf(1.0 / years) - 1.0)
        }
        _ => None,
    };

    // XIRR: if we have starting NAV + cashflows + ending NAV, include initial NAV as negative outflow.
    let mwr_xirr = if let (Some(&(d_first, v_first)), Some(&(d_last, v_last))) =
        (sorted_navs.first(), sorted_navs.last())
    {
        if (d_last - d_first).num_days() >= MIN_ANNUALIZED_DAYS {
            let mut cfs = Vec::new();
            if v_first > 0.0 {
                cfs.push((d_first, -v_first));
            }
            for &(d, cf) in &xirr_cfs {
                if d > d_first && d <= d_last {
                    cfs.push((d, cf));
                }
            }
            if v_last > 0.0 {
                cfs.push((d_last, v_last));
            }
            compute_xirr(&cfs)
        } else {
            None
        }
    } else {
        None
    };

    let year_start = input.as_of_date.with_ordinal(1).unwrap_or(input.as_of_date);
    let month_start = input.as_of_date.with_day(1).unwrap_or(input.as_of_date);
    let mtd_return = return_since(&sub_returns, month_start);
    let ytd_return = return_since(&sub_returns, year_start);

    let (annualized_vol, sharpe_ratio, sortino_ratio) = if sub_returns.len() >= 3 {
        let items: Vec<(f64, f64)> = sub_returns.iter().map(|r| (r.value, r.years())).collect();
        let (mean, variance) = annual_mean_and_variance(&items);
        let vol = variance.sqrt();
        let downside = (items
            .iter()
            .map(|(r, t)| r.min(0.0).powi(2) / t)
            .sum::<f64>()
            / items.len() as f64)
            .sqrt();
        (
            Some(vol),
            (vol > 1e-8).then_some(mean / vol),
            (downside > 1e-8).then_some(mean / downside),
        )
    } else {
        (None, None, None)
    };

    // Benchmark relative return, TE, IR.
    let (benchmark_return, active_return, tracking_error, information_ratio) =
        if let (Some(b0), Some(b1)) = (
            first_bench,
            sorted_navs.last().and_then(|(d, _)| bench_lookup(*d)),
        ) {
            let b_ret = if b0 > 0.0 {
                Some((b1 / b0) - 1.0)
            } else {
                None
            };
            let act = match (twr_total, b_ret) {
                (Some(t), Some(b)) => Some(t - b),
                _ => None,
            };
            let (te, ir) = if bench_sub_returns.len() == sub_returns.len() && sub_returns.len() >= 3
            {
                let diffs: Vec<(f64, f64)> = sub_returns
                    .iter()
                    .zip(&bench_sub_returns)
                    .map(|(r, b)| (r.value - b, r.years()))
                    .collect();
                let (mean, variance) = annual_mean_and_variance(&diffs);
                let te_ann = variance.sqrt();
                let ir_val = (te_ann > 1e-8).then_some(mean / te_ann);
                (Some(te_ann), ir_val)
            } else {
                (None, None)
            };
            (b_ret, act, te, ir)
        } else {
            (None, None, None, None)
        };

    // Each return belongs to the month most of its days fall in. One that spans several
    // months cannot be split between them, so it is left out and disclosed.
    let mut monthly_map: BTreeMap<(i32, u32), f64> = BTreeMap::new();
    let mut multi_month_gaps = 0_usize;
    for r in &sub_returns {
        if r.days() > MAX_SINGLE_MONTH_DAYS {
            multi_month_gaps += 1;
            continue;
        }
        let middle = r.from + chrono::Duration::days((r.days() + 1) / 2);
        *monthly_map
            .entry((middle.year(), middle.month()))
            .or_insert(1.0) *= 1.0 + r.value;
    }
    let monthly_returns: Vec<MonthlyReturnCell> = monthly_map
        .into_iter()
        .map(|((year, month), gross)| MonthlyReturnCell {
            year,
            month,
            return_pct: gross - 1.0,
        })
        .collect();

    // Multi-dimensional attribution from current valuation + realized/income ledgers.
    let mut attribution: Vec<PerformanceAttributionRow> = Vec::new();
    let nav_denom = input
        .current_valuation
        .map(|v| v.nav.abs())
        .filter(|v| *v > 1e-9)
        .unwrap_or(1.0);

    if let Some(val) = input.current_valuation {
        let mut by_sec: IndexMap<String, (f64, f64, f64)> = IndexMap::new();
        let mut by_sector: IndexMap<String, (f64, f64, f64)> = IndexMap::new();
        let mut by_ccy: IndexMap<String, (f64, f64, f64)> = IndexMap::new();
        let mut by_acct: IndexMap<String, (f64, f64, f64)> = IndexMap::new();
        let mut by_tag: IndexMap<String, (f64, f64, f64)> = IndexMap::new();

        let add_triplet =
            |map: &mut IndexMap<String, (f64, f64, f64)>, key: String, u: f64, r: f64, inc: f64| {
                let e = map.entry(key).or_insert((0.0, 0.0, 0.0));
                e.0 += u;
                e.1 += r;
                e.2 += inc;
            };

        // Valuation may already have folded the ledger into its positions. Only a ticker
        // where it did not takes the ledger total here, shared equally between its lots.
        let mut lots: HashMap<String, (f64, f64, f64)> = HashMap::new();
        for p in &val.positions {
            let lot = lots
                .entry(p.ticker.trim().to_ascii_uppercase())
                .or_default();
            lot.0 += 1.0;
            lot.1 += p.realized_pnl_reporting.abs();
            lot.2 += p.income_reporting.abs();
        }

        for p in &val.positions {
            let tk = p.ticker.trim().to_ascii_uppercase();
            let u = p.unrealized_pnl_reporting.unwrap_or(0.0);
            let (count, folded_realized, folded_income) = lots[&tk];
            let ledger_share =
                |ledger: &HashMap<String, f64>| ledger.get(&tk).copied().unwrap_or(0.0) / count;
            let r = if folded_realized > 1e-9 {
                p.realized_pnl_reporting
            } else {
                ledger_share(&realized_by_ticker)
            };
            let inc = if folded_income > 1e-9 {
                p.income_reporting
            } else {
                ledger_share(&income_by_ticker)
            };
            add_triplet(&mut by_sec, p.ticker.clone(), u, r, inc);
            add_triplet(
                &mut by_sector,
                p.sector
                    .clone()
                    .unwrap_or_else(|| format!("{:?}", p.asset_class)),
                u,
                r,
                inc,
            );
            add_triplet(&mut by_ccy, p.original_currency.clone(), u, r, inc);
            add_triplet(
                &mut by_acct,
                p.account
                    .clone()
                    .unwrap_or_else(|| p.portfolio_name.clone()),
                u,
                r,
                inc,
            );
            for t in &p.tags {
                add_triplet(&mut by_tag, t.clone(), u, r, inc);
            }
        }

        for (dim, map) in [
            ("security", by_sec),
            ("sector", by_sector),
            ("currency", by_ccy),
            ("account", by_acct),
            ("tag", by_tag),
        ] {
            let mut rows: Vec<PerformanceAttributionRow> = map
                .into_iter()
                .map(|(key, (u, r, inc))| {
                    let contrib = u + r + inc;
                    PerformanceAttributionRow {
                        dimension: dim.to_string(),
                        key,
                        contribution_reporting: contrib,
                        contribution_pct: contrib / nav_denom,
                        income_reporting: inc,
                        realized_pnl_reporting: r,
                        unrealized_pnl_reporting: u,
                    }
                })
                .collect();
            rows.sort_by(|a, b| {
                b.contribution_reporting
                    .abs()
                    .total_cmp(&a.contribution_reporting.abs())
            });
            attribution.extend(rows);
        }
    }

    let mut prerequisites = Vec::new();
    if !unconverted.is_empty() {
        let count = unconverted.len();
        unconverted.sort();
        unconverted.dedup();
        prerequisites.push(format!(
            "Excluded {count} transaction(s) in {} because no FX rate to {} is available.",
            unconverted.join(", "),
            input.reporting_currency
        ));
    }

    if multi_month_gaps > 0 {
        prerequisites.push(format!(
            "{multi_month_gaps} gap(s) between snapshots are longer than {MAX_SINGLE_MONTH_DAYS} days, so those returns count in the total but not in any single month. Save a snapshot near each month end to fill the monthly table."
        ));
    }
    if counted_trade_flows {
        prerequisites.push(
            "This selection tracks no cash, so in portfolios without recorded deposits or withdrawals, purchases count as money paid in, and sales, dividends and interest as money taken out. Add a cash balance or record deposits and withdrawals to change that."
                .to_string(),
        );
    }

    PerformanceAnalyticsResponse {
        scope_label: input.scope_label.to_string(),
        reporting_currency: input.reporting_currency.to_string(),
        as_of_date: input.as_of_date.to_string(),
        data_basis,
        data_basis_note,
        history_provenance: None,
        prerequisites,
        twr_total,
        twr_annualized,
        mwr_xirr,
        mtd_return,
        ytd_return,
        sharpe_ratio,
        sortino_ratio,
        annualized_vol,
        max_drawdown: if sorted_navs.len() >= 2 {
            Some(max_drawdown)
        } else {
            None
        },
        recovery_days,
        benchmark_return,
        active_return,
        tracking_error,
        information_ratio,
        realized_pnl,
        unrealized_pnl: input.current_valuation.and_then(|v| v.unrealized_pnl),
        dividend_income,
        interest_income,
        total_fees,
        total_taxes,
        net_external_cashflows,
        fx_attribution_reporting: input.current_valuation.and_then(|v| v.daily_fx_pnl),
        nav_history,
        monthly_returns,
        attribution,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn xirr_recovers_known_annualized_rate() {
        // Invest 10,000 on 2025-01-01, receive 11,000 on 2026-01-01 -> ~10.0% XIRR.
        let cfs = vec![(d(2025, 1, 1), -10_000.0), (d(2026, 1, 1), 11_000.0)];
        let r = compute_xirr(&cfs).unwrap();
        assert!((r - 0.10).abs() < 1e-3, "got {r}");
    }

    #[test]
    fn performance_engine_reconciles_twr_realized_pnl_and_honest_insufficient_history() {
        let now = Utc::now();
        let txs = vec![
            TransactionRecord {
                id: "tx1".into(),
                portfolio_id: "pf1".into(),
                position_id: None,
                instrument_id: None,
                ticker: "NVDA".into(),
                kind: TransactionKind::Buy,
                trade_date: d(2026, 1, 10),
                quantity: 10.0,
                price: Some(100.0),
                gross_amount: 1_000.0,
                fee: 5.0,
                tax: 0.0,
                currency: "USD".into(),
                fx_rate_to_usd: Some(1.0),
                account: None,
                notes: String::new(),
                source: None,
                idempotency_key: None,
                created_at: now,
            },
            TransactionRecord {
                id: "tx2".into(),
                portfolio_id: "pf1".into(),
                position_id: None,
                instrument_id: None,
                ticker: "NVDA".into(),
                kind: TransactionKind::Sell,
                trade_date: d(2026, 3, 15),
                quantity: 5.0,
                price: Some(140.0),
                gross_amount: 700.0,
                fee: 5.0,
                tax: 10.0,
                currency: "USD".into(),
                fx_rate_to_usd: Some(1.0),
                account: None,
                notes: String::new(),
                source: None,
                idempotency_key: None,
                created_at: now,
            },
            TransactionRecord {
                id: "tx3".into(),
                portfolio_id: "pf1".into(),
                position_id: None,
                instrument_id: None,
                ticker: "NVDA".into(),
                kind: TransactionKind::Dividend,
                trade_date: d(2026, 4, 1),
                quantity: 0.0,
                price: None,
                gross_amount: 20.0,
                fee: 0.0,
                tax: 2.0,
                currency: "USD".into(),
                fx_rate_to_usd: Some(1.0),
                account: None,
                notes: String::new(),
                source: None,
                idempotency_key: None,
                created_at: now,
            },
        ];

        // 1) Insufficient history: must NOT fabricate TWR!
        let usd_map = HashMap::new();
        let res_empty = compute_performance_analytics(&PerformanceInput {
            scope_label: "Synthetic",
            reporting_currency: "USD",
            as_of_date: d(2026, 6, 1),
            current_valuation: None,
            transactions: &txs,
            nav_observations: &[(d(2026, 6, 1), 10_000.0)],
            usd_per_unit: &usd_map,
            benchmark_series: None,
        });
        assert_eq!(res_empty.data_basis, "insufficient_history");
        assert!(res_empty.twr_total.is_none());
        // Average cost = (1000 + 5) / 10 = 100.5; sold 5 shares cost = 502.5; net proceeds = 700 - 5 - 10 = 685 -> realized = 182.5
        assert!((res_empty.realized_pnl - 182.5).abs() < 1e-6);
        assert!((res_empty.dividend_income - 18.0).abs() < 1e-6);

        // 2) With dated NAV series -> exact chain-linked TWR & drawdown
        let navs = vec![
            (d(2026, 1, 1), 10_000.0),
            (d(2026, 2, 1), 12_000.0), // +20%
            (d(2026, 3, 1), 10_800.0), // -10% drawdown
            (d(2026, 4, 1), 12_960.0), // +20% -> recovered!
        ];
        let res = compute_performance_analytics(&PerformanceInput {
            scope_label: "Synthetic",
            reporting_currency: "USD",
            as_of_date: d(2026, 4, 1),
            current_valuation: None,
            transactions: &txs,
            nav_observations: &navs,
            usd_per_unit: &usd_map,
            benchmark_series: None,
        });
        assert_eq!(res.data_basis, "actual_transactions");
        assert!((res.twr_total.unwrap() - 0.296).abs() < 1e-6);
        assert!((res.max_drawdown.unwrap() - (-0.10)).abs() < 1e-6);
        assert_eq!(res.recovery_days, Some(31));
        assert_eq!(res.monthly_returns.len(), 3);
    }

    #[test]
    fn missing_rates_and_flows_before_the_first_nav_do_not_distort_results() {
        let tx = |id: &str, kind, date, price: Option<f64>, amount: f64, currency: &str| {
            TransactionRecord {
                id: id.into(),
                portfolio_id: "pf1".into(),
                position_id: None,
                instrument_id: None,
                ticker: if price.is_some() { "7203.T" } else { "" }.into(),
                kind,
                trade_date: date,
                quantity: if price.is_some() { 10.0 } else { 0.0 },
                price,
                gross_amount: amount,
                fee: 0.0,
                tax: 0.0,
                currency: currency.into(),
                fx_rate_to_usd: None,
                account: None,
                notes: String::new(),
                source: None,
                idempotency_key: None,
                created_at: Utc::now(),
            }
        };
        let txs = [
            tx(
                "a",
                TransactionKind::Deposit,
                d(2026, 1, 5),
                None,
                1_000.0,
                "USD",
            ),
            tx(
                "b",
                TransactionKind::Deposit,
                d(2026, 3, 5),
                None,
                500.0,
                "USD",
            ),
            tx(
                "c",
                TransactionKind::Buy,
                d(2026, 2, 5),
                Some(2_000.0),
                0.0,
                "JPY",
            ),
            tx(
                "d",
                TransactionKind::Sell,
                d(2026, 3, 6),
                Some(3_000.0),
                0.0,
                "JPY",
            ),
            tx(
                "e",
                TransactionKind::Deposit,
                d(2026, 3, 7),
                None,
                9_999.0,
                "HKD",
            ),
        ];
        let rates = HashMap::from([("JPY".to_string(), 0.01)]);
        let res = compute_performance_analytics(&PerformanceInput {
            scope_label: "Synthetic",
            reporting_currency: "USD",
            as_of_date: d(2026, 4, 1),
            current_valuation: None,
            transactions: &txs,
            nav_observations: &[(d(2026, 2, 1), 1_100.0), (d(2026, 4, 1), 1_700.0)],
            usd_per_unit: &rates,
            benchmark_series: None,
        });
        assert!(
            (res.realized_pnl - 100.0).abs() < 1e-9,
            "{}",
            res.realized_pnl
        );
        assert!((res.net_external_cashflows - 1_500.0).abs() < 1e-9);
        assert!(res.nav_history[0].cumulative_gains.abs() < 1e-9);
        assert!((res.nav_history[1].cumulative_gains - 100.0).abs() < 1e-9);
        assert!(res.prerequisites[0].contains("1 transaction(s) in HKD"));
    }

    fn flow(kind: TransactionKind, date: NaiveDate, amount: f64) -> TransactionRecord {
        TransactionRecord {
            id: format!("{kind:?}{date}"),
            portfolio_id: "pf1".into(),
            position_id: None,
            instrument_id: None,
            ticker: "SPY".into(),
            kind,
            trade_date: date,
            quantity: 1.0,
            price: None,
            gross_amount: amount,
            fee: 0.0,
            tax: 0.0,
            currency: "USD".into(),
            fx_rate_to_usd: None,
            account: None,
            notes: String::new(),
            source: None,
            idempotency_key: None,
            created_at: Utc::now(),
        }
    }

    fn analyze(
        as_of: NaiveDate,
        navs: &[(NaiveDate, f64)],
        txs: &[TransactionRecord],
        valuation: Option<&PortfolioValuationResponse>,
    ) -> PerformanceAnalyticsResponse {
        compute_performance_analytics(&PerformanceInput {
            scope_label: "Synthetic",
            reporting_currency: "USD",
            as_of_date: as_of,
            current_valuation: valuation,
            transactions: txs,
            nav_observations: navs,
            usd_per_unit: &HashMap::new(),
            benchmark_series: None,
        })
    }

    #[test]
    fn money_counts_only_for_the_days_it_was_invested() {
        let (jun, jul, sep) = (d(2026, 6, 30), d(2026, 7, 31), d(2026, 9, 30));
        // Paid in on the closing day, so the whole gain was earned on the opening 1,000.
        let last_day = [flow(TransactionKind::Deposit, sep, 1_000.0)];
        let res = analyze(sep, &[(jun, 1_000.0), (sep, 2_100.0)], &last_day, None);
        assert!((res.twr_total.unwrap() - 0.10).abs() < 1e-12);
        // In for 61 of the 92 days.
        let early = [flow(TransactionKind::Deposit, jul, 1_000.0)];
        let res = analyze(sep, &[(jun, 1_000.0), (sep, 2_100.0)], &early, None);
        let expected = 100.0 / (1_000.0 + 1_000.0 * 61.0 / 92.0);
        assert!((res.twr_total.unwrap() - expected).abs() < 1e-12);
    }

    #[test]
    fn a_return_is_never_credited_to_a_month_or_year_it_does_not_fit() {
        let navs = [
            (d(2025, 9, 30), 100.0),
            (d(2026, 2, 27), 110.0),
            (d(2026, 3, 31), 121.0),
            (d(2026, 4, 10), 133.1),
        ];
        let res = analyze(d(2026, 4, 10), &navs, &[], None);
        assert!((res.twr_total.unwrap() - 0.331).abs() < 1e-9);
        assert!((res.mtd_return.unwrap() - 0.10).abs() < 1e-9);
        assert!(res.ytd_return.is_none(), "the first return began in 2025");
        let months: Vec<_> = res.monthly_returns.iter().map(|m| m.month).collect();
        assert_eq!(months, [3, 4]);
        assert!(res.prerequisites[0].contains("1 gap(s)"));

        let stale = analyze(
            d(2026, 6, 10),
            &[navs[3], (d(2026, 6, 10), 150.0)],
            &[],
            None,
        );
        assert!(stale.mtd_return.is_none(), "it covers two months");
    }

    #[test]
    fn volatility_weighs_each_return_by_its_own_length() {
        // The same 0.1% a weekday for a week, then a day, then a week: no risk at all.
        let step = |n: i32| 1.001_f64.powi(n);
        let navs = [
            (d(2026, 3, 2), 100.0),
            (d(2026, 3, 9), 100.0 * step(5)),
            (d(2026, 3, 10), 100.0 * step(6)),
            (d(2026, 3, 17), 100.0 * step(11)),
        ];
        let res = analyze(d(2026, 3, 17), &navs, &[], None);
        assert!(
            res.annualized_vol.unwrap() < 1e-3,
            "{:?}",
            res.annualized_vol
        );
        assert!(res.mwr_xirr.is_none(), "15 days are too few to annualize");
    }
}
