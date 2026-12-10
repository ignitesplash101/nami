"""Point-in-time market regime and starting-level snapshot for LLM grounding.

Computes a compact, deterministic snapshot of volatility (VIX level, 1-year
percentile, 4-week change, and VIX/VIX3M term structure), macro bellwether
trends/drawdowns, and recent returns/drawdowns of the portfolio's largest
holdings as of `effective_as_of`.

Why this exists:
  Without starting-level context, an LLM translating a scenario like "CEO returns
  after a selloff" or "VIX spikes" cannot tell whether the stock is already down
  40% from its 52-week high or whether VIX is at 13 (complacent contango) versus
  36 (acute backwardation). Providing point-in-time market levels lets analog
  selection, narrative grounding, and shock extraction distinguish what is
  already priced in from the incremental catalyst — while keeping backdated runs
  strictly vintage-safe (`end = effective_as_of + 1 day`).
"""

from __future__ import annotations

import logging
from collections.abc import Callable
from datetime import date, datetime
from typing import Any

import pandas as pd

from app.data.market import fetch_weekly_prices

logger = logging.getLogger(__name__)

REGIME_INDICATOR_TICKERS: tuple[str, ...] = ("^VIX", "^VIX3M", "^TNX")
MACRO_BELLWETHER_FACTORS: tuple[str, ...] = ("SPY", "XLK", "HYG", "GLD", "OIL", "DXY")
MAX_PORTFOLIO_HOLDINGS_IN_CONTEXT = 10


def classify_vix_regime(vix_level: float) -> str:
    """Bucket spot VIX into a coarse volatility regime label."""
    if vix_level < 15.0:
        return "calm"
    if vix_level < 20.0:
        return "normal"
    if vix_level < 28.0:
        return "elevated"
    return "stressed"


def classify_vix_term_structure(ratio: float) -> str:
    """Describe VIX / VIX3M term structure (contango vs backwardation)."""
    if ratio >= 1.05:
        return "steep_backwardation"
    if ratio >= 1.0:
        return "backwardation"
    if ratio >= 0.92:
        return "flat_contango"
    return "contango"


def fetch_regime_indicators(
    *,
    end: date | datetime | None = None,
    lookback_weeks: int = 52,
    fetch_fn: Callable[..., pd.DataFrame] = fetch_weekly_prices,
) -> pd.DataFrame | None:
    """Best-effort fetch of weekly ^VIX, ^VIX3M, and ^TNX levels up to `end`.

    Strictly fail-open: returns None on any provider error so a missing regime
    indicator (for example, ^VIX3M in deep pre-2007 backdates) never breaks a
    scenario run.
    """
    try:
        prices = fetch_fn(
            list(REGIME_INDICATOR_TICKERS),
            lookback_weeks=lookback_weeks,
            end=end,
        )
        return prices if not prices.empty else None
    except Exception as exc:  # noqa: BLE001 — optional context must never fail a run
        logger.warning("Regime indicator fetch unavailable (%s) — continuing without", exc)
        return None


def _price_series_stats(series: pd.Series) -> dict[str, float] | None:
    """Trailing 4w/12w returns and drawdown from trailing 52w high for a price series."""
    clean = pd.to_numeric(series, errors="coerce").dropna()
    if len(clean) < 2:
        return None
    window = clean.iloc[-53:]
    latest = float(window.iloc[-1])
    if latest <= 0:
        return None
    peak = float(window.max())
    stats: dict[str, float] = {}
    if len(window) >= 5 and float(window.iloc[-5]) > 0:
        stats["ret_4w"] = round(latest / float(window.iloc[-5]) - 1.0, 4)
    if len(window) >= 13 and float(window.iloc[-13]) > 0:
        stats["ret_12w"] = round(latest / float(window.iloc[-13]) - 1.0, 4)
    if peak > 0:
        stats["drawdown_from_52w_high"] = round(latest / peak - 1.0, 4)
    return stats or None


def _return_series_stats(series: pd.Series) -> dict[str, float] | None:
    """Trailing 4w/12w compounded returns and 52w drawdown from weekly return series."""
    clean = pd.to_numeric(series, errors="coerce").dropna()
    if len(clean) < 4:
        return None
    window = clean.iloc[-52:]
    equity = (1.0 + window).cumprod()
    if equity.empty or float(equity.iloc[-1]) <= 0:
        return None
    peak = float(max(1.0, float(equity.max())))
    stats: dict[str, float] = {
        "ret_4w": round(float((1.0 + window.iloc[-4:]).prod() - 1.0), 4),
    }
    if len(window) >= 12:
        stats["ret_12w"] = round(float((1.0 + window.iloc[-12:]).prod() - 1.0), 4)
    stats["drawdown_from_52w_high"] = round(float(equity.iloc[-1]) / peak - 1.0, 4)
    return stats


def build_market_regime_context(
    *,
    as_of_date: date,
    factor_returns: pd.DataFrame | None = None,
    ticker_prices: pd.DataFrame | None = None,
    portfolio_holdings: dict[str, float] | None = None,
    regime_prices: pd.DataFrame | None = None,
) -> dict[str, Any]:
    """Assemble a JSON-serializable, point-in-time market regime snapshot.

    Every sub-block is optional and computed only when sufficient clean rows
    exist. Returns `{}` if no indicators can be derived (e.g. minimal mock data).
    """
    context: dict[str, Any] = {"as_of_date": as_of_date.isoformat()}

    # --- Volatility & Rates levels (^VIX, ^VIX3M, ^TNX) ---
    volatility: dict[str, Any] = {}
    rates: dict[str, Any] = {}
    if regime_prices is not None and not regime_prices.empty:
        if "^VIX" in regime_prices.columns:
            vix = pd.to_numeric(regime_prices["^VIX"], errors="coerce").dropna().iloc[-53:]
            if len(vix) >= 2:
                latest_vix = float(vix.iloc[-1])
                volatility["vix_level"] = round(latest_vix, 2)
                volatility["vix_regime"] = classify_vix_regime(latest_vix)
                pct_rank = float((vix <= latest_vix).mean() * 100.0)
                volatility["vix_1y_percentile"] = round(pct_rank, 1)
                if len(vix) >= 5 and float(vix.iloc[-5]) > 0:
                    volatility["vix_4w_change_pct"] = round(
                        latest_vix / float(vix.iloc[-5]) - 1.0, 4
                    )
                if "^VIX3M" in regime_prices.columns:
                    vix3m = pd.to_numeric(regime_prices["^VIX3M"], errors="coerce").dropna()
                    aligned = pd.concat([vix.rename("vix"), vix3m.rename("vix3m")], axis=1).dropna()
                    if not aligned.empty and float(aligned["vix3m"].iloc[-1]) > 0:
                        aligned_vix = float(aligned["vix"].iloc[-1])
                        latest_3m = float(aligned["vix3m"].iloc[-1])
                        ratio = aligned_vix / latest_3m
                        volatility["vix3m_level"] = round(latest_3m, 2)
                        volatility["vix_term_ratio"] = round(ratio, 3)
                        volatility["vix_term_structure"] = classify_vix_term_structure(ratio)
        if "^TNX" in regime_prices.columns:
            tnx = pd.to_numeric(regime_prices["^TNX"], errors="coerce").dropna().iloc[-53:]
            if len(tnx) >= 2:
                latest_tnx = float(tnx.iloc[-1])
                rates["us10y_yield_pct"] = round(latest_tnx, 3)
                if len(tnx) >= 5:
                    rates["us10y_4w_change_bps"] = round(
                        (latest_tnx - float(tnx.iloc[-5])) * 100.0, 1
                    )

    if volatility:
        context["volatility"] = volatility
    if rates:
        context["rates"] = rates

    # --- Broad macro factor trends (from already-fetched factor_returns) ---
    macro_trends: dict[str, dict[str, float]] = {}
    if factor_returns is not None and not factor_returns.empty:
        for factor_key in MACRO_BELLWETHER_FACTORS:
            if factor_key in factor_returns.columns:
                stats = _return_series_stats(factor_returns[factor_key])
                if stats:
                    macro_trends[factor_key] = stats
    if macro_trends:
        context["macro_trends"] = macro_trends

    # --- Largest portfolio holdings recent price action / drawdowns ---
    holdings_ctx: dict[str, dict[str, float]] = {}
    if ticker_prices is not None and not ticker_prices.empty and portfolio_holdings:
        top_holdings = sorted(portfolio_holdings.items(), key=lambda kv: abs(kv[1]), reverse=True)[
            :MAX_PORTFOLIO_HOLDINGS_IN_CONTEXT
        ]
        for ticker, weight in top_holdings:
            if ticker not in ticker_prices.columns:
                continue
            stats = _price_series_stats(ticker_prices[ticker])
            if stats:
                holdings_ctx[ticker] = {"weight": round(float(weight), 4), **stats}
    if holdings_ctx:
        context["portfolio_holdings_recent_moves"] = holdings_ctx

    return context if len(context) > 1 else {}
