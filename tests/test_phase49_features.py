"""Tests for Phase 49 backend features:
- Pre-2019 vintage backdating (dropping pre-launch factors instead of wiping the window)
- Zero-LLM Coherent Shock Completion + Joint Mahalanobis Plausibility
- Instant Custom-Portfolio 9-Scenario Stress Pack (plain + SSE streaming)
- Immutable Read-Only Public Share Snapshots
"""

from __future__ import annotations

import json
from datetime import date, timedelta

import numpy as np
import pandas as pd
import pytest
from fastapi.testclient import TestClient

from app.api.main import api
from app.config import Config
from app.data.firestore_store import InMemoryFirestoreStore, utcnow
from app.data.sample_portfolios import Portfolio, get_portfolio
from app.factors.regression import TickerRegressionStats, select_vintage_factors
from app.factors.stress_pack import (
    StressPackScenarioInput,
    classify_plausibility,
    complete_and_score_shocks,
    score_stress_pack,
)
from app.llm.scenario import compute_stress_pack, run_scenario
from app.llm.schemas import (
    AnalogSelection,
    AnalogSelectionOutput,
    FactorShock,
    PortfolioPnL,
    ScenarioResult,
    ShockProposalOutput,
)
from app.utils.disclaimers import DISCLAIMER_SHORT
from tests.conftest import InMemoryCache


@pytest.fixture
def client(monkeypatch):
    monkeypatch.setenv("PASSCODE", "test-passcode")
    monkeypatch.setattr("app.api.main._firestore_store", InMemoryFirestoreStore())
    return TestClient(api)


def test_pre_2019_backdating_drops_prelaunch_factors_and_runs_cleanly(monkeypatch) -> None:
    """Backdating before XLC's 2018 launch drops thin factor columns instead of failing."""
    rng = np.random.default_rng(42)
    idx = pd.date_range("2015-12-07", periods=156, freq="W-MON")
    # SPY & GLD have full 156w history; XLC only has 20 trailing weeks (pre-2019 vintage).
    xlc = np.full(156, np.nan)
    xlc[-20:] = rng.normal(0.0, 0.02, 20)
    raw_factors = pd.DataFrame(
        {
            "SPY": rng.normal(0.0, 0.02, 156),
            "GLD": rng.normal(0.0, 0.015, 156),
            "XLC": xlc,
        },
        index=idx,
    )
    kept, dropped = select_vintage_factors(raw_factors, min_obs=40)
    assert list(kept.columns) == ["SPY", "GLD"]
    assert dropped == ["XLC"]

    portfolio = Portfolio(name="Two names", description="test", holdings={"AAPL": 0.6, "MSFT": 0.4})
    prices = pd.DataFrame(
        {
            "AAPL": 100.0 * np.cumprod(1.0 + rng.normal(0.001, 0.03, 156)),
            "MSFT": 100.0 * np.cumprod(1.0 + rng.normal(0.001, 0.025, 156)),
        },
        index=idx,
    )
    hist_kept = kept - kept.mean(axis=0)

    monkeypatch.setattr("app.llm.scenario.fetch_weekly_prices", lambda *_a, **_kw: prices)
    monkeypatch.setattr(
        "app.llm.scenario.fetch_factor_returns_with_history",
        lambda **_kw: (raw_factors, hist_kept),
    )
    monkeypatch.setattr("app.llm.scenario.fetch_regime_indicators", lambda **_kw: None)
    monkeypatch.setattr("app.llm.scenario.convert_weekly_returns_to_usd", lambda df, **_kw: df)
    monkeypatch.setattr(
        "app.llm.scenario.get_selected_event_returns_matrix",
        lambda ids, **_kw: pd.DataFrame(
            {"SPY": [-0.15] * len(ids), "GLD": [0.05] * len(ids)}, index=ids
        ),
    )

    from app.factors.analogs import filter_events_as_of, load_events

    vintage_ids = list(filter_events_as_of(load_events(), date(2018, 12, 28)))[:2]
    assert len(vintage_ids) == 2

    seen_universe_names: list[list[str]] = []

    class _VintageStubGemini:
        def select_analogs(self, *_a, **_kw):
            return AnalogSelectionOutput(
                selected_events=[
                    AnalogSelection(event_id=vintage_ids[0], why_relevant="stress"),
                    AnalogSelection(event_id=vintage_ids[1], why_relevant="stress"),
                ],
                reasoning="test",
            )

        def propose_shocks_with_retry(self, **kw):
            seen_universe_names.append([d["name"] for d in kw["factor_universe_descriptions"]])
            return (
                ShockProposalOutput(
                    factor_shocks=[FactorShock(factor="SPY", shock=-0.12, reasoning="selloff")],
                    periphery_shocks=[],
                    narrative="Vintage analog narrative.",
                ),
                [],
            )

    cfg = Config(google_cloud_project="test", vertex_ai_location="global", gcs_bucket="test-bkt")
    result = run_scenario(
        "Global credit crunch",
        portfolio,
        config=cfg,
        gemini=_VintageStubGemini(),
        cache=InMemoryCache(),
        market_date=date(2018, 12, 28),
    )
    assert seen_universe_names == [["SPY", "GLD"]]
    assert "XLC" not in result.portfolio_pnl.by_factor_naive
    assert "SPY" in result.portfolio_pnl.by_factor_naive
    assert result.narrative_mode == "analog_only"


def test_complete_and_score_shocks_math_and_endpoint(client, monkeypatch) -> None:
    """Coherent completion propagates correlated moves and scores Mahalanobis plausibility."""
    cov = pd.DataFrame(
        [[0.0004, 0.00036, -0.0002], [0.00036, 0.0004, -0.00018], [-0.0002, -0.00018, 0.0004]],
        index=["SPY", "XLK", "TLT"],
        columns=["SPY", "XLK", "TLT"],
    )
    out = complete_and_score_shocks(
        {"SPY": -0.10},
        cov=cov,
        shrinkage_delta=0.12,
        horizon_weeks=4.0,
        exposures={"SPY": 0.6, "XLK": 0.5, "TLT": -0.2},
    )
    assert out["completed_shocks"]["SPY"] == pytest.approx(-0.10)
    # Positive correlation SPY<->XLK implies negative XLK shock; negative SPY<->TLT implies +TLT.
    assert out["implied_shocks"]["XLK"] < -0.05
    assert out["implied_shocks"]["TLT"] > 0.02
    assert out["mahalanobis_distance"] > 0.0
    assert out["dof"] == 1
    assert 0.0 <= out["chi2_tail_prob"] <= 1.0
    assert out["anchored_pnl"] == pytest.approx(-0.06)
    assert out["completed_pnl"] < out["anchored_pnl"]

    _p, band_typical = classify_plausibility(0.5, 2)
    assert band_typical == "typical"
    _p2, band_tail = classify_plausibility(8.0, 2)
    assert band_tail == "tail"

    monkeypatch.setattr("app.llm.scenario.get_factor_covariance", lambda _lb=156: (cov, 0.12))
    resp = client.post(
        "/api/factors/complete-shocks",
        json={
            "anchors": {"SPY": -0.10},
            "horizon_weeks": 4.0,
            "exposures": {"SPY": 0.8, "XLK": 0.4, "TLT": -0.1},
        },
    )
    assert resp.status_code == 200
    body = resp.json()
    assert body["plausibility_band"] in {"typical", "stressed", "extreme", "tail"}
    assert body["implied_shocks"]["XLK"] < 0
    assert len(body["top_implied_impacts"]) >= 1

    bad = client.post("/api/factors/complete-shocks", json={"anchors": {}, "horizon_weeks": 4.0})
    assert bad.status_code == 400


def test_stress_pack_scores_custom_visitor_book_and_streams_sse(client, monkeypatch) -> None:
    """Visitors can stress-pack custom holdings across all 9 scenarios with $0 LLM calls."""
    book = Portfolio(name="Custom Tech", description="test", holdings={"AAPL": 0.6, "MSFT": 0.4})
    betas = pd.DataFrame(
        {"SPY": [1.1, 1.0], "XLK": [0.8, 0.7], "GLD": [-0.1, 0.0]},
        index=["AAPL", "MSFT"],
    )
    stats = {
        "AAPL": TickerRegressionStats(r2=0.7, n_obs=100, idio_vol_weekly=0.02),
        "MSFT": TickerRegressionStats(r2=0.8, n_obs=100, idio_vol_weekly=0.018),
    }
    matrix = pd.DataFrame(
        {"SPY": [-0.30, -0.15, -0.10], "XLK": [-0.35, -0.20, -0.05], "GLD": [0.05, 0.02, 0.08]},
        index=["covid-crash-2020", "q4-trade-war-2018", "inflation-hike-2022"],
    )
    monkeypatch.setattr("app.llm.scenario._book_betas", lambda _b, _c: (betas, stats, "2026-12-09"))
    monkeypatch.setattr("app.llm.scenario.get_event_returns_matrix", lambda: matrix)
    monkeypatch.setattr(
        "app.llm.scenario._lookup_cached_sample_market_shocks",
        lambda text, **_kw: (
            ({"SPY": -0.18, "XLK": -0.25}, ["covid-crash-2020"], "Cached AI reset.")
            if "Hyperscaler" in text
            else None
        ),
    )

    packed = compute_stress_pack(book, cache=InMemoryCache())
    assert len(packed["scenarios"]) == 9
    assert packed["summary"]["n_cached_macro"] == 1
    assert packed["summary"]["n_historical_median"] == 8
    pnls = [row["total_pnl"] for row in packed["scenarios"]]
    assert pnls == sorted(pnls)  # worst-first

    # Pure scoring unit check with benchmark
    bench_betas = pd.DataFrame({"SPY": [1.0], "XLK": [0.2], "GLD": [0.0]}, index=["URTH"])
    direct = score_stress_pack(
        book,
        betas,
        [
            StressPackScenarioInput(
                key="s1",
                name="S1",
                text="t",
                source="cached_macro_shocks",
                shocks={"SPY": -0.1, "XLK": -0.2},
                analog_ids=[],
            )
        ],
        as_of="2026-12-09",
        benchmark_ticker="URTH",
        benchmark_betas=bench_betas,
    )
    assert direct["benchmark_ticker"] == "URTH"
    assert direct["scenarios"][0]["active_return"] < 0

    # Visitor custom holdings over both plain POST and SSE stream
    resp = client.post(
        "/api/portfolios/stress-pack",
        json={"portfolio_holdings": {"AAPL": 60, "MSFT": 40}, "portfolio_name": "Visitor Tech"},
    )
    assert resp.status_code == 200
    assert resp.json()["portfolio_name"] == "Visitor Tech"
    assert len(resp.json()["scenarios"]) == 9

    sse = client.post(
        "/api/portfolios/stress-pack-stream",
        json={"portfolio_holdings": {"AAPL": 60, "MSFT": 40}, "portfolio_name": "Visitor Tech"},
    )
    assert sse.status_code == 200
    assert sse.text.startswith(": connected\n\n")
    events = [
        json.loads(line.removeprefix("data: "))
        for line in sse.text.splitlines()
        if line.startswith("data: ")
    ]
    assert events[-1]["stage"] == "done"
    assert len(events[-1]["result"]["scenarios"]) == 9


def test_stress_pack_fallback_events_are_distinct_valid_and_exclude_recoveries() -> None:
    """Stress pack fallbacks must map to real acute-stress events, never recovery rallies."""
    from app.api.samples import SAMPLE_SCENARIOS
    from app.factors.analogs import load_events
    from app.factors.stress_pack import (
        RECOVERY_EVENT_IDS,
        SCENARIO_FALLBACK_EVENTS,
        empirical_shocks_for_tags,
    )

    events = load_events()
    seen_sets: set[frozenset[str]] = set()
    for sc_key in SAMPLE_SCENARIOS:
        ids = SCENARIO_FALLBACK_EVENTS[sc_key]
        assert len(ids) >= 1
        for eid in ids:
            assert eid in events, f"Unknown fallback event {eid} for {sc_key}"
            assert eid not in RECOVERY_EVENT_IDS, f"Recovery event {eid} leaked into {sc_key}"
        key_set = frozenset(ids)
        assert key_set not in seen_sets, f"Duplicate fallback event set for {sc_key}"
        seen_sets.add(key_set)

    # Even on tag-only fallback, pandemic stress must never pick +50% liquidity rebound.
    matrix = pd.DataFrame(
        {"SPY": [-0.34, 0.50, 0.12]},
        index=["covid-crash-2020", "covid-liquidity-2020", "vaccine-rotation-2020"],
    )
    shocks, used = empirical_shocks_for_tags(matrix, events, ("pandemic",))
    assert used == ["covid-crash-2020"]
    assert shocks["SPY"] == pytest.approx(-0.34)


def test_shared_snapshot_lifecycle_and_public_read(client, monkeypatch) -> None:
    """Admin creates immutable share token; visitor reads it publicly; expired/purged returns 404."""
    portfolio = get_portfolio("us_tech_growth")
    first = portfolio.tickers[0]
    result = ScenarioResult(
        scenario_text="Shared macro stress",
        market_date=date(2026, 12, 9),
        portfolio_key="us_tech_growth",
        portfolio_name=portfolio.name,
        portfolio_holdings=dict(portfolio.holdings),
        analogs_selected=[AnalogSelection(event_id="covid-crash-2020", why_relevant="stress")],
        factor_shocks=[FactorShock(factor="SPY", shock=-0.1, reasoning="risk-off")],
        periphery_shocks=[],
        narrative="Concise narrative.",
        citations=[],
        factor_envelope={"SPY": {"mean": -0.1, "p10": -0.2, "p90": 0.0, "count": 3}},
        portfolio_pnl=PortfolioPnL(
            total_pnl=-0.1,
            by_factor_naive={"SPY": -0.1},
            by_ticker_factor={t: (-0.1 if t == first else 0.0) for t in portfolio.tickers},
            by_ticker_periphery=dict.fromkeys(portfolio.tickers, 0.0),
            by_ticker_total={t: (-0.1 if t == first else 0.0) for t in portfolio.tickers},
        ),
    )
    payload = {
        "name": "Q4 Risk Brief",
        "result": result.model_dump(mode="json"),
        "analog_events_snapshot": {},
        "reproducibility": {
            "model_id": "gemini-4-hydrogen",
            "prompt_version": "v12",
            "factor_universe_version": "fu",
            "events_version": "ev",
            "requested_as_of_date": "2026-12-09",
            "effective_as_of_date": "2026-12-09",
            "narrative_mode": "grounded",
            "beta_lookback_weeks": 156,
            "ridge_alpha": 0.1,
            "regression_spec": "rs",
            "selected_event_ids": ["covid-crash-2020"],
            "portfolio_holdings": dict(portfolio.holdings),
            "portfolio_key": "us_tech_growth",
            "market_data_source": "yfinance",
            "nami_engine_version": "0.2.0",
        },
    }

    # Visitor cannot CREATE a share snapshot
    forbidden = client.post("/api/shared-snapshots", json=payload)
    assert forbidden.status_code == 403

    # Admin unlocks and creates share snapshot
    assert client.post("/api/auth/unlock", json={"passcode": "test-passcode"}).status_code == 200
    created = client.post("/api/shared-snapshots", json=payload)
    assert created.status_code == 200
    share_id = created.json()["share_id"]
    assert len(share_id) >= 16

    # Lock back to visitor mode — visitor CAN read the shared snapshot publicly
    assert client.post("/api/auth/lock").status_code == 200
    fetched = client.get(f"/api/shared-snapshots/{share_id}")
    assert fetched.status_code == 200
    body = fetched.json()
    assert body["share_id"] == share_id
    assert body["name"] == "Q4 Risk Brief"
    assert body["disclaimer"] == DISCLAIMER_SHORT
    assert body["result"]["portfolio_pnl"]["total_pnl"] == pytest.approx(-0.1)

    # Expired snapshot returns 404
    from app.api import main as api_main

    store = api_main.get_firestore_store()
    rec = store.shared_snapshots[share_id]
    store.shared_snapshots[share_id] = rec.model_copy(
        update={"expires_at": utcnow() - timedelta(minutes=1)}
    )
    assert client.get(f"/api/shared-snapshots/{share_id}").status_code == 404


def test_display_fx_rates_endpoint_returns_t1_usdjpy_and_fails_closed(client, monkeypatch) -> None:
    """GET /api/fx/rates returns free T-1 JPY/EUR/GBP from yfinance/marking and fails closed."""
    from app.factors import warm_cache

    warm_cache.clear()
    # fetch_fx_to_usd returns USD-per-unit:
    # JPY: 1 / 154.25 -> 154.25 JPY/USD
    # EUR: 1.08 -> 0.9259 EUR/USD
    # GBP: 1.25 -> 0.8 GBP/USD
    monkeypatch.setattr(
        "app.data.marking.fetch_fx_to_usd",
        lambda currencies, **_kw: {
            "USD": (1.0, date(2026, 12, 9)),
            "JPY": (1.0 / 154.25, date(2026, 12, 9)),
            "EUR": (1.08, date(2026, 12, 9)),
            "GBP": (1.25, date(2026, 12, 9)),
        },
    )
    resp = client.get("/api/fx/rates")
    assert resp.status_code == 200
    body = resp.json()
    assert body["base"] == "USD"
    assert body["rates"]["JPY"] == pytest.approx(154.25)
    assert body["rates"]["EUR"] == pytest.approx(round(1.0 / 1.08, 4))
    assert body["rates"]["GBP"] == pytest.approx(0.8)
    assert body["as_of"]["JPY"] == "2026-12-09"
    assert body["as_of"]["EUR"] == "2026-12-09"
    assert "USDJPY=X" in body["source"]

    # Partial degradation: if batched fetch raises (e.g. GBP holiday/stale), healthy JPY/EUR survive.
    warm_cache.clear()

    def _partial_fx(currencies, **_kw):
        if "GBP" in currencies:
            raise RuntimeError("GBP stale")
        out = {"USD": (1.0, date(2026, 12, 9))}
        if "JPY" in currencies:
            out["JPY"] = (1.0 / 155.0, date(2026, 12, 9))
        if "EUR" in currencies:
            out["EUR"] = (1.10, date(2026, 12, 9))
        return out

    monkeypatch.setattr("app.data.marking.fetch_fx_to_usd", _partial_fx)
    partial = client.get("/api/fx/rates")
    assert partial.status_code == 200
    partial_rates = partial.json()["rates"]
    assert partial_rates["JPY"] == pytest.approx(155.0)
    assert partial_rates["EUR"] == pytest.approx(round(1.0 / 1.10, 4))
    assert "GBP" not in partial_rates

    # Fail-closed when upstream FX fetch fails (never caches failure, never guesses a rate).
    warm_cache.clear()
    monkeypatch.setattr(
        "app.data.marking.fetch_fx_to_usd",
        lambda *_a, **_kw: (_ for _ in ()).throw(RuntimeError("yfinance timeout")),
    )
    degraded = client.get("/api/fx/rates")
    assert degraded.status_code == 200
    assert degraded.json()["rates"] == {}

    # Japanese methodology endpoint carries Phase 49/50 Japanese sections without English headings.
    ja_doc = client.get("/api/docs/methodology?lang=ja")
    assert ja_doc.status_code == 200
    assert "9シナリオ一括ストレス評価" in ja_doc.text
    assert "円建て（JPY）ストレス表示" in ja_doc.text
    assert "### Worked example" not in ja_doc.text
