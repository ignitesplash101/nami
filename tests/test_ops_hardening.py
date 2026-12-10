"""Regression tests for operational reliability and performance invariants.

Pins the P0 concurrency, caching, telemetry, and resilience fixes:
- Benchmark fetch failure degrades cleanly instead of failing a paid run.
- `scenario_single_flight` preserves strict mutual exclusion across 3+ callers.
- `decompose_scenario` validates range before writing cache and recovers from
  out-of-range cached entries or cache outages.
- `warm_cache` refreshes across trading-day rollovers.
- Pure-ASGI `RequestContextMiddleware` captures `cache_hit` on SSE `/run-stream`.
- `attribution` caches fitted `LinearExplainer` instances across shock vectors.
- `regime` aligns `^VIX` and `^VIX3M` on common dates before computing ratio.
- Portfolio snapshot endpoint validates holdings before persistence.
"""

from __future__ import annotations

import logging
import threading
import time
from datetime import date

import numpy as np
import pandas as pd
import pytest
from fastapi.testclient import TestClient

from app.api.main import api
from app.config import Config
from app.data.firestore_store import InMemoryFirestoreStore
from app.data.sample_portfolios import get_portfolio
from app.factors import attribution, warm_cache
from app.factors.regime import build_market_regime_context
from app.llm.decomposition import decompose_scenario, decomposition_cache_key
from app.llm.prompts import PROMPT_VERSION
from app.llm.scenario import run_scenario, scenario_single_flight
from app.llm.schemas import (
    AnalogSelection,
    AnalogSelectionOutput,
    Citation,
    DecompositionOutput,
    FactorShock,
    PortfolioPnL,
    ScenarioResult,
    ShockProposalOutput,
)
from app.observability.context import tag_request
from tests.conftest import InMemoryCache


def _test_config() -> Config:
    return Config(
        google_cloud_project="test-proj",
        vertex_ai_location="global",
        gcs_bucket="test-bucket",
    )


def test_benchmark_fetch_failure_degrades_gracefully_on_cache_miss(monkeypatch) -> None:
    """A failed benchmark fetch must never turn a completed paid scenario into a 503."""
    portfolio = get_portfolio("us_tech_growth")
    idx = pd.date_range("2024-01-01", periods=60, freq="W-MON")
    real_prices = pd.DataFrame(
        {t: np.linspace(100.0, 110.0, len(idx)) for t in portfolio.tickers}, index=idx
    )
    factors = pd.DataFrame({"SPY": np.random.default_rng(1).normal(0, 0.02, len(idx))}, index=idx)
    history = factors - factors.mean()

    def _fake_fetch(tickers, **_kwargs):
        if list(tickers) == ["QQQ"]:
            raise RuntimeError("Yahoo rate limit on QQQ")
        return real_prices

    monkeypatch.setattr("app.llm.scenario.fetch_weekly_prices", _fake_fetch)
    monkeypatch.setattr(
        "app.llm.scenario.get_factor_returns_with_history",
        lambda **_kw: (factors, history),
    )
    monkeypatch.setattr(
        "app.llm.scenario.get_regime_indicators",
        lambda **_kw: None,
    )
    monkeypatch.setattr(
        "app.llm.scenario.convert_weekly_returns_to_usd",
        lambda df, **_kw: df,
    )
    betas = pd.DataFrame(
        {"SPY": [1.0] * len(portfolio.tickers)},
        index=list(portfolio.tickers),
    )
    monkeypatch.setattr(
        "app.llm.scenario.estimate_betas_for_portfolio",
        lambda *_a, **_kw: (betas, {}),
    )
    monkeypatch.setattr(
        "app.llm.scenario.get_selected_event_returns_matrix",
        lambda ids, **_kw: pd.DataFrame({"SPY": [-0.1] * len(ids)}, index=ids),
    )

    class _StubGemini:
        def select_analogs(self, *_a, **_kw):
            return AnalogSelectionOutput(
                selected_events=[
                    AnalogSelection(event_id="covid-crash-2020", why_relevant="shock"),
                    AnalogSelection(event_id="q4-trade-war-2018", why_relevant="shock"),
                ],
                reasoning="test",
            )

        def propose_shocks_with_retry(self, **_kw):
            return (
                ShockProposalOutput(
                    factor_shocks=[FactorShock(factor="SPY", shock=-0.1, reasoning="test")],
                    periphery_shocks=[],
                    narrative="Grounded stress narrative.",
                ),
                [Citation(url="https://example.com", title="Example")],
            )

    result = run_scenario(
        "Broad tech drawdown scenario",
        "us_tech_growth",
        config=_test_config(),
        gemini=_StubGemini(),
        cache=InMemoryCache(),
    )
    assert result.benchmark_pnl is None
    assert result.active_return is None
    assert result.portfolio_pnl.total_pnl == pytest.approx(-0.1, abs=1e-6)


def test_scenario_single_flight_keeps_mutual_exclusion_with_many_waiters() -> None:
    """3+ threads contending on the same key must never overlap inside the critical section."""
    active = 0
    max_active = 0
    guard = threading.Lock()
    barrier = threading.Barrier(6)

    def worker() -> None:
        nonlocal active, max_active
        barrier.wait()
        with scenario_single_flight("same-hot-key"):
            with guard:
                active += 1
                max_active = max(max_active, active)
            time.sleep(0.01)
            with guard:
                active -= 1

    threads = [threading.Thread(target=worker) for _ in range(6)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert max_active == 1


def test_decompose_scenario_does_not_poison_cache_on_invalid_count() -> None:
    """Out-of-range sub-narrative counts must not be cached, and stale bad entries recompute."""
    cache = InMemoryCache()
    calls = {"n": 0}

    class _FlakyClient:
        def decompose(self, _text: str, **_kw):
            calls["n"] += 1
            if calls["n"] == 1:
                return DecompositionOutput(sub_narratives=["only one"])
            return DecompositionOutput(sub_narratives=["rate shock", "credit widening"])

    with pytest.raises(RuntimeError, match=r"must be in \[2, 4\]"):
        decompose_scenario(
            "Rates spike and credit spreads widen",
            client=_FlakyClient(),
            cache=cache,
            market_date=date(2026, 6, 1),
            portfolio_key="us_tech_growth",
            model_id="test-model",
        )
    # Invalid output must NOT have been cached; second call recomputes and succeeds.
    subs = decompose_scenario(
        "Rates spike and credit spreads widen",
        client=_FlakyClient(),
        cache=cache,
        market_date=date(2026, 6, 1),
        portfolio_key="us_tech_growth",
        model_id="test-model",
    )
    assert subs == ["rate shock", "credit widening"]

    # Even if an earlier release poisoned the cache with 1 item, read path ignores it.
    key = decomposition_cache_key(
        scenario_text="Rates spike and credit spreads widen",
        portfolio_key="us_tech_growth",
        market_date=date(2026, 6, 1),
        model_id="test-model",
        prompt_version=PROMPT_VERSION,
    )
    cache.put_json(key, {"sub_narratives": ["stale single item"]})
    subs2 = decompose_scenario(
        "Rates spike and credit spreads widen",
        client=_FlakyClient(),
        cache=cache,
        market_date=date(2026, 6, 1),
        portfolio_key="us_tech_growth",
        model_id="test-model",
    )
    assert subs2 == ["rate shock", "credit widening"]


def test_warm_cache_refreshes_on_trading_day_rollover(monkeypatch) -> None:
    warm_cache.clear()
    calls = {"n": 0}
    day = {"d": date(2026, 6, 1)}

    def _fake_fetch(lookback_weeks: int = 156):
        calls["n"] += 1
        df = pd.DataFrame({"SPY": [0.01 * calls["n"], -0.01]})
        return df, df

    monkeypatch.setattr(warm_cache, "latest_market_date", lambda: day["d"])
    monkeypatch.setattr(warm_cache, "fetch_factor_returns_with_history", _fake_fetch)

    warm_cache.get_factor_returns_with_history(156)
    warm_cache.get_factor_returns_with_history(156)
    assert calls["n"] == 1

    day["d"] = date(2026, 6, 2)
    warm_cache.get_factor_returns_with_history(156)
    assert calls["n"] == 2
    warm_cache.clear()


def test_sse_stream_records_cache_hit_in_access_log(monkeypatch, caplog) -> None:
    """Pure-ASGI middleware must log `cache_hit` set inside the SSE worker thread."""
    monkeypatch.setenv("PASSCODE", "test-passcode")
    monkeypatch.setattr("app.api.main._firestore_store", InMemoryFirestoreStore())
    portfolio = get_portfolio("us_tech_growth")
    first = portfolio.tickers[0]
    stub_result = ScenarioResult(
        scenario_text="Custom visitor stress",
        market_date=date(2026, 5, 25),
        portfolio_key="us_tech_growth",
        portfolio_name=portfolio.name,
        portfolio_holdings=dict(portfolio.holdings),
        analogs_selected=[
            AnalogSelection(event_id="q4-trade-war-2018", why_relevant="trade stress")
        ],
        factor_shocks=[FactorShock(factor="SPY", shock=-0.05, reasoning="risk-off")],
        periphery_shocks=[],
        narrative="A concise mocked narrative.",
        citations=[Citation(url="https://example.com", title="Example")],
        factor_envelope={"SPY": {"mean": -0.02, "p10": -0.1, "p90": 0.05, "count": 3}},
        portfolio_pnl=PortfolioPnL(
            total_pnl=-0.01,
            by_factor_naive={"SPY": -0.01},
            by_ticker_factor={t: (-0.01 if t == first else 0.0) for t in portfolio.tickers},
            by_ticker_periphery=dict.fromkeys(portfolio.tickers, 0.0),
            by_ticker_total={t: (-0.01 if t == first else 0.0) for t in portfolio.tickers},
        ),
    )

    def _fake_run(*_a, **_kw):
        tag_request(cache_hit=True)
        return stub_result

    monkeypatch.setattr("app.api.main.run_scenario", _fake_run)
    client = TestClient(api)
    with caplog.at_level(logging.INFO, logger="nami.access"):
        resp = client.post(
            "/api/scenarios/run-stream",
            json={"scenario_text": "Custom visitor stress", "portfolio_key": "us_tech_growth"},
        )
    assert resp.status_code == 200
    access_records = [
        r for r in caplog.records if getattr(r, "path", None) == "/api/scenarios/run-stream"
    ]
    assert access_records
    assert getattr(access_records[-1], "cache_hit", None) is True


def test_linear_explainer_cache_reuses_fitted_explainer(monkeypatch) -> None:
    """Two calls with identical (coefs, background) and different shocks fit shap once."""
    with attribution._EXPLAINER_LOCK:
        attribution._EXPLAINER_CACHE.clear()

    rng = np.random.default_rng(12)
    bg = pd.DataFrame(rng.standard_normal((80, 3)), columns=["F0", "F1", "F2"])
    bg = bg - bg.mean()
    betas = pd.DataFrame([[1.0, 0.5, -0.2]], index=["T0"], columns=["F0", "F1", "F2"])
    weights = pd.Series({"T0": 1.0})

    import shap

    fits = {"n": 0}
    real_cls = shap.LinearExplainer

    class _CountingExplainer(real_cls):  # type: ignore[misc,valid-type]
        def __init__(self, *args, **kwargs):
            fits["n"] += 1
            super().__init__(*args, **kwargs)

    monkeypatch.setattr(shap, "LinearExplainer", _CountingExplainer)
    a = attribution.conditional_shapley_attribution(betas, {"F0": -0.05, "F1": 0.02}, weights, bg)
    b = attribution.conditional_shapley_attribution(betas, {"F0": -0.10, "F1": 0.04}, weights, bg)
    assert fits["n"] == 1
    assert b["F0"] == pytest.approx(2.0 * a["F0"], abs=1e-6)


def test_regime_aligns_vix_and_vix3m_dates() -> None:
    """Mismatched trailing dates between ^VIX and ^VIX3M must divide on the last shared date."""
    idx = pd.date_range("2026-01-05", periods=4, freq="W-MON")
    regime_prices = pd.DataFrame(
        {
            "^VIX": [18.0, 20.0, 22.0, 40.0],
            "^VIX3M": [20.0, 21.0, 22.0, np.nan],
        },
        index=idx,
    )
    ctx = build_market_regime_context(as_of_date=date(2026, 2, 1), regime_prices=regime_prices)
    # Shared date is index[2] (22.0 / 22.0 = 1.0), NOT misaligned 40.0 / 22.0 = 1.818.
    assert ctx["volatility"]["vix_term_ratio"] == pytest.approx(1.0, abs=1e-3)


def test_portfolio_snapshot_rejects_invalid_holdings(monkeypatch) -> None:
    monkeypatch.setenv("PASSCODE", "test-passcode")
    monkeypatch.setattr("app.api.main._firestore_store", InMemoryFirestoreStore())
    client = TestClient(api)
    client.post("/api/auth/unlock", json={"passcode": "test-passcode"})
    created = client.post("/api/portfolios", json={"name": "Test Book"}).json()
    bad = client.post(
        f"/api/portfolios/{created['id']}/snapshots",
        json={"as_of_date": "2026-05-01", "holdings": {"AAPL": -0.5, "MSFT": 1.5}},
    )
    assert bad.status_code == 400


def test_gemini_client_streams_chunks_merges_citations_and_retries_mid_stream_drop(
    monkeypatch,
) -> None:
    """Vertex `generate_content_stream` aggregates text/usage/grounding and retries drops."""
    from types import SimpleNamespace

    import httpx

    from app.llm import gemini_client as gc

    monkeypatch.setattr(gc, "_GEMINI_RETRY_DELAYS", (0.0, 0.0))

    calls = {"n": 0}

    class _StreamingModels:
        def generate_content_stream(self, **_kwargs):
            calls["n"] += 1
            if calls["n"] == 1:
                yield SimpleNamespace(text="partial ", usage_metadata=None, candidates=[])
                raise httpx.RemoteProtocolError("peer closed connection")
            chunk1 = SimpleNamespace(
                text='{"answer": ',
                usage_metadata=None,
                candidates=[
                    SimpleNamespace(
                        grounding_metadata=SimpleNamespace(
                            grounding_chunks=[
                                SimpleNamespace(
                                    web=SimpleNamespace(uri="https://a.example", title="A")
                                )
                            ]
                        )
                    )
                ],
            )
            chunk2 = SimpleNamespace(
                text='"ok"}',
                usage_metadata=SimpleNamespace(
                    prompt_token_count=100,
                    candidates_token_count=20,
                    thoughts_token_count=50,
                ),
                candidates=[
                    SimpleNamespace(
                        grounding_metadata=SimpleNamespace(
                            grounding_chunks=[
                                SimpleNamespace(
                                    web=SimpleNamespace(uri="https://a.example", title="A")
                                ),
                                SimpleNamespace(
                                    web=SimpleNamespace(uri="https://b.example", title="B")
                                ),
                            ]
                        )
                    )
                ],
            )
            yield chunk1
            yield chunk2

    client = gc.GeminiClient.__new__(gc.GeminiClient)
    client._client = SimpleNamespace(models=_StreamingModels())
    client._model = "test-model"

    resp = client._generate_content(contents="hi", config=None)
    assert calls["n"] == 2
    assert resp.text == '{"answer": "ok"}'
    assert gc.usage_tokens(resp) == (100, 70, 50)
    from app.llm.grounding import extract_citations

    citations = extract_citations(resp)
    assert [c.url for c in citations] == ["https://a.example", "https://b.example"]


def test_yfinance_partial_batch_retries_only_transient_dropped_tickers(monkeypatch) -> None:
    """Tickers dropped due to transient curl timeout recover and land in GCS cache."""
    from app.data import market

    monkeypatch.setattr(market, "_YF_RETRY_DELAYS", (0.0,))
    idx = pd.date_range("2026-01-05", periods=3, freq="W-MON")
    seen_calls: list[list[str]] = []

    def _fake_download_once(sorted_tickers, **_kwargs):
        seen_calls.append(list(sorted_tickers))
        if len(seen_calls) == 1:
            df = pd.concat(
                {"Close": pd.DataFrame({"AAPL": [1.0, 2.0, 3.0], "NVDA": [np.nan] * 3}, index=idx)},
                axis=1,
            )
            return df, {"NVDA": "curl: (28) Operation timed out after 10400 ms"}
        df = pd.concat({"Close": pd.DataFrame({"NVDA": [10.0, 11.0, 12.0]}, index=idx)}, axis=1)
        return df, {}

    monkeypatch.setattr(market, "_download_once", _fake_download_once)
    puts: list[str] = []

    class _Cache:
        def get(self, key: str, ttl_hours: int = 24):
            return None

        def put(self, key: str, frame: pd.DataFrame) -> None:
            puts.append(key)

    prices = market.fetch_weekly_prices(["AAPL", "NVDA"], lookback_weeks=3, cache=_Cache())
    assert seen_calls == [["AAPL", "NVDA"], ["NVDA"]]
    assert list(prices.columns) == ["AAPL", "NVDA"]
    assert len(puts) == 1


def test_streaming_profile_replay_and_adjust_endpoints(monkeypatch) -> None:
    """New streaming endpoints emit `: connected` + `done` SSE frames and map GeminiTransientError."""
    import json

    from app.llm.gemini_client import GeminiTransientError

    monkeypatch.setenv("PASSCODE", "test-passcode")
    monkeypatch.setattr("app.api.main._firestore_store", InMemoryFirestoreStore())
    monkeypatch.setattr(
        "app.api.main.compute_book_profile",
        lambda _p: {
            "portfolio_name": "US tech growth",
            "as_of": "2026-12-09",
            "factor_exposures": {"SPY": 1.0},
            "per_name": [],
            "idio_band_weekly": 0.01,
            "n_factors": 1,
        },
    )
    monkeypatch.setattr(
        "app.api.main.compute_events_replay",
        lambda _p: {
            "portfolio_name": "US tech growth",
            "as_of": "2026-12-09",
            "n_factors": 1,
            "per_event": [],
        },
    )

    client = TestClient(api)
    prof = client.post("/api/portfolios/profile-stream", json={"portfolio_key": "us_tech_growth"})
    assert prof.status_code == 200
    assert prof.text.startswith(": connected\n\n")
    prof_events = [
        json.loads(line.removeprefix("data: "))
        for line in prof.text.splitlines()
        if line.startswith("data: ")
    ]
    assert prof_events[-1]["stage"] == "done"
    assert prof_events[-1]["result"]["portfolio_name"] == "US tech growth"

    rep = client.post(
        "/api/portfolios/events-replay-stream", json={"portfolio_key": "us_tech_growth"}
    )
    assert rep.status_code == 200
    assert rep.text.startswith(": connected\n\n")

    # Gemini transient error during adjust must surface as `unavailable` (503/SSE),
    # NOT `rerun_required` (422).
    client.post("/api/auth/unlock", json={"passcode": "test-passcode"})

    def _raise_gemini(*_a, **_kw):
        raise GeminiTransientError("Gemini request timed out after 120s — retry.")

    monkeypatch.setattr("app.api.main.adjust_scenario_shocks", _raise_gemini)
    adj_plain = client.post(
        "/api/scenarios/adjust-shocks",
        json={"cache_key": "k", "adjustment_text": "double rates"},
    )
    assert adj_plain.status_code == 503
    assert adj_plain.headers.get("X-Error-Code") == "unavailable"

    adj_stream = client.post(
        "/api/scenarios/adjust-shocks-stream",
        json={"cache_key": "k", "adjustment_text": "double rates"},
    )
    assert adj_stream.status_code == 200
    adj_events = [
        json.loads(line.removeprefix("data: "))
        for line in adj_stream.text.splitlines()
        if line.startswith("data: ")
    ]
    assert adj_events[-1]["stage"] == "error"
    assert adj_events[-1]["code"] == "unavailable"
