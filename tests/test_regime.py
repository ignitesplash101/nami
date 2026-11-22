"""Unit tests for the point-in-time market regime snapshot."""

from __future__ import annotations

from datetime import date

import numpy as np
import pandas as pd

from app.factors.regime import (
    build_market_regime_context,
    classify_vix_regime,
    classify_vix_term_structure,
    fetch_regime_indicators,
)


def test_vix_regime_and_term_structure_buckets() -> None:
    assert classify_vix_regime(12.5) == "calm"
    assert classify_vix_regime(17.5) == "normal"
    assert classify_vix_regime(24.0) == "elevated"
    assert classify_vix_regime(35.9) == "stressed"

    assert classify_vix_term_structure(0.88) == "contango"
    assert classify_vix_term_structure(0.95) == "flat_contango"
    assert classify_vix_term_structure(1.02) == "backwardation"
    assert classify_vix_term_structure(1.16) == "steep_backwardation"


def test_build_market_regime_context_captures_vix_macro_and_drawdowns() -> None:
    idx = pd.date_range("2025-11-24", periods=53, freq="W")
    vix = np.linspace(14.0, 20.0, 53)
    vix[-5] = 19.45
    vix[-1] = 35.89
    vix3m = np.full(53, 21.0)
    vix3m[-1] = 30.94
    tnx = np.full(53, 4.50)
    tnx[-5] = 4.98
    tnx[-1] = 4.91
    regime_prices = pd.DataFrame({"^VIX": vix, "^VIX3M": vix3m, "^TNX": tnx}, index=idx)

    factor_returns = pd.DataFrame(
        {
            "SPY": np.concatenate([np.full(48, 0.004), np.full(5, -0.02)]),
            "XLK": np.concatenate([np.full(48, 0.005), np.full(5, -0.03)]),
        },
        index=idx,
    )
    nvda = np.full(53, 200.0)
    nvda[-5] = 210.0
    nvda[-1] = 126.0
    ticker_prices = pd.DataFrame({"NVDA": nvda, "AAPL": np.full(53, 180.0)}, index=idx)

    ctx = build_market_regime_context(
        as_of_date=date(2026, 11, 20),
        factor_returns=factor_returns,
        ticker_prices=ticker_prices,
        portfolio_holdings={"NVDA": 0.6, "AAPL": 0.4},
        regime_prices=regime_prices,
    )

    assert ctx["as_of_date"] == "2026-11-20"
    assert ctx["volatility"]["vix_level"] == 35.89
    assert ctx["volatility"]["vix_regime"] == "stressed"
    assert ctx["volatility"]["vix_1y_percentile"] == 100.0
    assert ctx["volatility"]["vix_term_structure"] == "steep_backwardation"
    assert ctx["rates"]["us10y_yield_pct"] == 4.91
    assert ctx["rates"]["us10y_4w_change_bps"] == -7.0
    assert ctx["macro_trends"]["SPY"]["ret_4w"] < 0
    assert ctx["portfolio_holdings_recent_moves"]["NVDA"]["ret_4w"] == -0.4
    assert ctx["portfolio_holdings_recent_moves"]["NVDA"]["drawdown_from_52w_high"] == -0.4


def test_build_market_regime_context_degrades_gracefully_on_empty_inputs() -> None:
    assert build_market_regime_context(as_of_date=date(2026, 11, 20)) == {}


def test_fetch_regime_indicators_fails_open_on_provider_error() -> None:
    def _boom(*_args, **_kwargs):
        raise RuntimeError("provider down")

    assert fetch_regime_indicators(fetch_fn=_boom) is None
