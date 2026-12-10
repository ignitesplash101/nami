"""End-to-end scenario orchestrator: cache -> analog select -> envelope -> shock propose -> betas -> P&L -> cache write.

Also exposes `adjust_scenario_shocks` for the iterative shock-editing path: given a
canonical scenario's cache key plus either manual slider overrides or a natural-language
adjustment prompt, return a derived ScenarioResult with the same narrative / citations /
analogs / periphery but recomputed factor shocks and P&L.
"""

from __future__ import annotations

import contextlib
import inspect
import logging
import math
import statistics
import threading
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, date, datetime, timedelta

import pandas as pd

from app.config import Config, load_config
from app.data.cache import CacheProtocol, CloudStorageCache
from app.data.fx import convert_weekly_returns_to_usd
from app.data.market import (
    compute_weekly_returns,
    fetch_weekly_prices,
)
from app.data.market import fetch_weekly_prices as _REAL_FETCH_WEEKLY_PRICES
from app.data.marking import MarkResult, mark_book
from app.data.sample_portfolios import CASH_TICKER, Portfolio, get_portfolio, sample_benchmark
from app.factors.analogs import (
    HistoricalEvent,
    compute_envelope_from_matrix,
    event_summaries,
    events_version,
    filter_events_as_of,
    load_events,
    summarize_events,
)
from app.factors.attribution import warm_full_conditional_explainer
from app.factors.regime import build_market_regime_context, fetch_regime_indicators
from app.factors.regression import (
    MIN_REGRESSION_WEEKS,
    REGRESSION_ESTIMATOR_ID,
    TickerRegressionStats,
    estimate_betas_for_portfolio,
    fetch_factor_returns_with_history,
    regression_spec,
    select_vintage_factors,
)
from app.factors.regression import (
    estimate_betas_for_portfolio as _REAL_ESTIMATE_BETAS,
)
from app.factors.shocks import analog_replay_pnl, portfolio_idio_band, portfolio_pnl
from app.factors.stress_pack import (
    SCENARIO_FALLBACK_EVENTS,
    SCENARIO_FALLBACK_TAGS,
    StressPackScenarioInput,
    complete_and_score_shocks,
    empirical_shocks_for_tags,
    score_stress_pack,
)
from app.factors.universe import FACTORS, factor_universe_version
from app.factors.warm_cache import (
    get_cached_benchmark_betas,
    get_event_returns_matrix,
    get_factor_covariance,
    get_factor_returns_with_history,
    get_hot_scenario,
    get_regime_indicators,
    get_selected_event_returns_matrix,
    put_hot_scenario,
    remember_benchmark_betas,
)
from app.llm.adjust_validation import validate_factor_overrides
from app.llm.gemini_client import GeminiClient
from app.llm.prompts import PROMPT_VERSION
from app.llm.risk_diagnostics import generate_risk_diagnostics
from app.llm.schemas import (
    AnalogEventReturns,
    AnalogReplay,
    AnalogReplayEntry,
    AnalogSelection,
    FactorShock,
    PnLUncertainty,
    PortfolioPnL,
    RegressionQuality,
    ScenarioResult,
    SeverityLadder,
    ShockAdjustment,
    SupportedLanguage,
    TickerRegressionQuality,
)
from app.llm.validation import MIN_ENVELOPE_COUNT_FOR_BAND_CHECK
from app.observability.context import tag_request
from app.utils.calendar import latest_market_date, resolve_effective_market_date
from app.utils.hashing import scenario_cache_key

logger = logging.getLogger(__name__)

# Minimum number of historical analog events required for envelope computation.
# Surfaces as a 422 error from the API layer rather than a raw Gemini failure.
MIN_ELIGIBLE_ANALOG_EVENTS = 2

# Enforced analog-selection cardinality (the prompt asks for "2 to 5"; this is the
# enforcement of record — it also covers the pinned-decomposition path, which
# bypasses the LLM entirely). Below 2 the envelope is a single point; above 5 the
# analog set stops being a mechanism match. Out-of-range selections raise
# ValueError → HTTP 422.
MIN_SELECTED_ANALOGS = 2
MAX_SELECTED_ANALOGS = 5

ProgressCallback = Callable[[str, str], None]
"""Optional progress hook for `run_scenario`. Called as `progress(stage, status)`
at stage boundaries (e.g. ("analogs", "start") then ("analogs", "done")). Stages,
in order: cache_check, cache_hit OR (market+analogs+envelope+narrative+betas+
attribution). The SSE wrapper emits its own terminal {"stage":"done", "result":...}
event after `run_scenario` returns, so this callback never emits "done" itself.
Unused on the blocking path.
"""


def _noop(_stage: str, _status: str) -> None:
    pass


def _supports_kwarg(fn: Callable[..., object], name: str) -> bool:
    """True if `fn` accepts keyword argument `name` (or **kwargs)."""
    try:
        sig = inspect.signature(fn)
    except (TypeError, ValueError):
        return False
    return name in sig.parameters or any(
        p.kind == inspect.Parameter.VAR_KEYWORD for p in sig.parameters.values()
    )


class ScenarioCacheUnavailable(RuntimeError):
    """The GCS scenario cache could not be reached where it is REQUIRED (→ 503).

    Only the adjustment path raises this: it re-fetches the trusted canonical by
    `cache_key`, so a backend outage there is a real dependency failure and must
    NOT be reported as an expired key (410) or as `rerun_required` (422). A
    `RuntimeError` subclass for consistency with `MarkingError` /
    `InsufficientHistoryError`; endpoints MUST catch it BEFORE their generic
    `except RuntimeError`, which means something else entirely.
    """


def _cached_json_or_miss(cache: CacheProtocol, key: str, *, ttl_hours: int) -> dict | None:
    """Read the canonical, degrading to a cache MISS when the backend is down.

    Production `CloudStorageCache` checks a hot in-process LRU+TTL first so
    repeated hits on a warm instance take <1ms instead of 2 GCS round trips.
    Injected test doubles (`InMemoryCache`) bypass the hot tier so tests stay
    isolated and deterministic.
    """
    use_hot = isinstance(cache, CloudStorageCache)
    if use_hot:
        hot = get_hot_scenario(key)
        if hot is not None:
            return hot
    try:
        hit = cache.get_json(key, ttl_hours=ttl_hours)
    except Exception as exc:  # noqa: BLE001 — cache outage must not break a run
        logger.warning("Scenario cache read unavailable (%s) — recomputing", exc)
        return None
    if hit is not None and use_hot:
        put_hot_scenario(key, hit)
    return hit


_inflight_lock = threading.Lock()
# Maps key -> [lock, active_and_waiting_count]. Using an explicit refcount
# prevents the race where Thread 1 releases `lock` and deletes `_inflight[key]`
# before waiting Thread 2 is scheduled, which would let Thread 3 create a new
# lock and run concurrently with Thread 2.
_inflight: dict[str, list[object]] = {}
# Bound on distinct keys held at once. The map is pruned on release, so this is a
# backstop against a pathological burst of unique keys, not a working limit.
_MAX_INFLIGHT_KEYS = 64


@contextlib.contextmanager
def scenario_single_flight(key: str) -> Iterator[bool]:
    """Serialize concurrent work on ONE scenario cache key; different keys never contend.

    Nothing used to sit between the cache read and the 50s+ Gemini chain, so N
    simultaneous requests for the same scenario each ran the full pipeline and
    each paid for it — exactly what happens at the 16:00 ET rollover when several
    people open the app and click the same sample chip.

    Wrap the `run_scenario` CALL, not its internals: `run_scenario` already
    re-reads the cache on entry, so a waiter that acquires after the first caller
    finishes simply gets a cache hit and returns in milliseconds. That keeps this
    a boundary concern and leaves the orchestrator untouched.

    Yields True when this caller holds the key and False when the key map was full
    (proceed anyway rather than block — degrading to today's behavior beats
    failing). Per-instance only: with max-instances=2 a cross-instance duplicate
    is still possible. That is an accepted partial fix, not an oversight.
    """
    with _inflight_lock:
        entry = _inflight.get(key)
        if entry is None:
            if len(_inflight) >= _MAX_INFLIGHT_KEYS:
                yield False
                return
            entry = [threading.Lock(), 0]
            _inflight[key] = entry
        entry[1] = int(entry[1]) + 1  # type: ignore[arg-type]
        lock: threading.Lock = entry[0]  # type: ignore[assignment]
    lock.acquire()
    try:
        yield True
    finally:
        lock.release()
        with _inflight_lock:
            entry[1] = int(entry[1]) - 1  # type: ignore[arg-type]
            if entry[1] == 0 and _inflight.get(key) is entry:
                del _inflight[key]


def _put_json_best_effort(cache: CacheProtocol, key: str, payload: dict) -> None:
    """Persist the canonical; never let a cache write discard a finished run.

    By this point the full Gemini chain has already been paid for, so raising here
    would burn the spend AND return nothing — the worst failure ordering available.
    """
    if isinstance(cache, CloudStorageCache):
        put_hot_scenario(key, payload)
    try:
        cache.put_json(key, payload)
    except Exception as exc:  # noqa: BLE001 — the result is already computed
        logger.warning("Scenario cache write failed (%s) — result served uncached", exc)


def compute_scenario_cache_key(
    scenario_text: str,
    portfolio: str | Portfolio,
    *,
    config: Config | None = None,
    market_date: date | None = None,
    position_quantities: dict[str, float] | None = None,
    language: SupportedLanguage = "en",
) -> str:
    """Compute the cache key the same way `run_scenario` does.

    Used by API handlers to surface the key to the client so subsequent
    adjustment requests can reference the canonical cached result. `market_date`
    is resolved to the effective NYSE trading day to match run_scenario's keying.

    In quantity (MTM) mode the weights are price-derived, so the key is folded on
    the raw `position_quantities` and the (provisional) holdings are dropped from
    the hash — mirroring `run_scenario`.
    """
    config = config or load_config()
    # Mirror run_scenario's anchoring exactly so keys never diverge: the live
    # anchor is the latest NYSE close, computed once.
    live_as_of = latest_market_date()
    requested_as_of = market_date or live_as_of
    effective_as_of = resolve_effective_market_date(requested_as_of, today_fn=lambda: live_as_of)
    portfolio_obj, resolved_key = _resolve_portfolio(portfolio, None)
    return scenario_cache_key(
        scenario_text=scenario_text,
        portfolio_key=resolved_key,
        portfolio_holdings={} if position_quantities else portfolio_obj.holdings,
        market_date=effective_as_of,
        model_id=config.vertex_model_id,
        prompt_version=PROMPT_VERSION,
        factor_universe_version=factor_universe_version(),
        events_version=events_version(),
        regression_spec=regression_spec(
            lookback_weeks=config.beta_lookback_weeks, alpha=config.ridge_alpha
        ),
        position_quantities=position_quantities,
        structured_thinking_level=config.structured_thinking_level,
        selection_thinking_level=config.selection_thinking_level,
        language=language,
    )


def _resolve_portfolio(
    portfolio: str | Portfolio | None,
    portfolio_key: str | None,
) -> tuple[Portfolio, str]:
    if portfolio is not None and portfolio_key is not None:
        raise ValueError("Pass either `portfolio` or `portfolio_key`, not both")
    if portfolio is None and portfolio_key is None:
        raise ValueError("Must pass `portfolio` (str|Portfolio) or `portfolio_key` (str)")

    if isinstance(portfolio, Portfolio):
        return portfolio, "custom"
    if isinstance(portfolio, str):
        return get_portfolio(portfolio), portfolio
    assert portfolio_key is not None  # narrowed by the guards above
    return get_portfolio(portfolio_key), portfolio_key


def _apply_mtm(
    result: ScenarioResult,
    *,
    position_quantities: dict[str, float] | None = None,
    portfolio_nav: float | None = None,
    reporting_currency: str | None = None,
    precomputed: MarkResult | None = None,
) -> ScenarioResult:
    """Attach marked dollar metadata to a return-space result (never mutates in place).

    Quantity mode marks the book — reusing `precomputed` if supplied, else
    re-marking from `position_quantities` at `result.market_date` — and is
    fail-closed (a missing/stale price or FX raises `MarkingError`). NAV-scalar
    mode attaches the given NAV. Dollars themselves are derived client-side as
    `return_field × portfolio_nav` (the engine is linear), so nothing dollar-valued
    is stored beyond NAV + marking metadata. Returns `result` unchanged when no MTM
    was requested. These fields are intentionally NEVER written back to the cache.
    """
    currency = reporting_currency or "USD"
    if position_quantities:
        mark = precomputed or mark_book(
            position_quantities, as_of=result.market_date, reporting_currency=currency
        )
        return result.model_copy(
            update={
                "portfolio_nav": mark.nav,
                "reporting_currency": mark.reporting_currency,
                "position_quantities": dict(position_quantities),
                "position_values": mark.position_values,
                "mark_prices": mark.mark_prices,
                "price_date_by_ticker": mark.price_date_by_ticker,
                "fx_rates": mark.fx_rates,
                "fx_date_by_currency": mark.fx_date_by_currency,
            }
        )
    if portfolio_nav is not None:
        return result.model_copy(
            update={"portfolio_nav": float(portfolio_nav), "reporting_currency": currency}
        )
    return result


def _market_tickers(portfolio: Portfolio) -> list[str]:
    """Portfolio tickers excluding the non-market CASH sentinel (never fetched)."""
    return [t for t in portfolio.tickers if t != CASH_TICKER]


def _estimate_betas_cash_aware(
    portfolio: Portfolio,
    *,
    config: Config,
    factor_returns,
    ticker_returns,
) -> tuple[pd.DataFrame, dict[str, TickerRegressionStats]]:
    """(Betas, fit stats) for the book, injecting a zero-beta row for a CASH sleeve.

    CASH is never sent to yfinance. The beta estimator runs on a cash-free
    (re-normalized — betas are weight-independent) portfolio so its sum-to-1 +
    ticker-membership invariants hold; the CASH row is then injected as all-zeros
    so `portfolio_pnl` carries CASH at exactly 0 factor contribution while its
    weight still dilutes the rest. The stats dict deliberately carries NO entry
    for CASH — no regression ran for it. Non-cash books take the unchanged path
    (and the same `estimate_betas_for_portfolio` call the test mocks patch).
    """
    if CASH_TICKER not in portfolio.holdings:
        return estimate_betas_for_portfolio(
            portfolio,
            lookback_weeks=config.beta_lookback_weeks,
            alpha=config.ridge_alpha,
            factor_returns=factor_returns,
            ticker_returns=ticker_returns,
        )
    market = {t: w for t, w in portfolio.holdings.items() if t != CASH_TICKER}
    total = sum(market.values()) or 1.0
    beta_portfolio = Portfolio(
        name=portfolio.name,
        description=portfolio.description,
        holdings={t: w / total for t, w in market.items()},
    )
    betas, stats = estimate_betas_for_portfolio(
        beta_portfolio,
        lookback_weeks=config.beta_lookback_weeks,
        alpha=config.ridge_alpha,
        factor_returns=factor_returns,
        ticker_returns=ticker_returns,
    )
    betas.loc[CASH_TICKER] = 0.0
    return betas, stats


def _book_betas(
    book: Portfolio, config: Config
) -> tuple[pd.DataFrame, dict[str, TickerRegressionStats], str]:
    """Shared LLM-free market path for the pre-scenario surfaces (profile,
    events replay): weekly prices ∥ warm factor cache → USD conversion →
    cash-aware ridge. Returns (betas, stats, as_of_iso)."""
    with ThreadPoolExecutor(max_workers=2) as pool:
        prices_future = pool.submit(
            fetch_weekly_prices, _market_tickers(book), lookback_weeks=config.beta_lookback_weeks
        )
        factors_future = pool.submit(
            get_factor_returns_with_history, lookback_weeks=config.beta_lookback_weeks
        )
        prices = prices_future.result()
        factor_returns, _history = factors_future.result()
    ticker_returns = convert_weekly_returns_to_usd(compute_weekly_returns(prices))
    betas, stats = _estimate_betas_cash_aware(
        book, config=config, factor_returns=factor_returns, ticker_returns=ticker_returns
    )
    return betas, stats, str(pd.Timestamp(ticker_returns.index.max()).date())


def compute_events_replay(
    portfolio: str | Portfolio,
    *,
    config: Config | None = None,
) -> dict[str, object]:
    """LLM-free all-events replay: every registry event through the CURRENT book.

    Each event's realized factor returns are pushed through the book's current
    betas via `analog_replay_pnl` — the same math as a result's analog-replay
    strip, generalized from the selected analogs to the full registry and
    available before any paid run. Rows are sorted worst-first. Factor-model
    only (no periphery/idiosyncratic effects), current betas on historical
    windows — a severity screen, not a backtest and not a forecast.
    """
    config = config or load_config()
    book = get_portfolio(portfolio) if isinstance(portfolio, str) else portfolio

    # Betas (portfolio + factor history) and the full historical event matrix
    # are completely independent — run them concurrently so a cold matrix load
    # never stacks serially behind portfolio fetches.
    with ThreadPoolExecutor(max_workers=2) as pool:
        betas_future = pool.submit(_book_betas, book, config)
        matrix_future = pool.submit(get_event_returns_matrix)
        betas, _stats, as_of = betas_future.result()
        matrix = matrix_future.result()
    events = load_events()

    per_event: list[dict[str, object]] = []
    for event_id, row in matrix.iterrows():
        event = events[str(event_id)]
        pnl, covered = analog_replay_pnl(book, betas, row.to_dict())
        per_event.append(
            {
                "event_id": event.id,
                "name": event.name,
                "start_date": event.start_date.isoformat(),
                "end_date": event.end_date.isoformat(),
                "window_calendar_days": (event.end_date - event.start_date).days,
                "tags": list(event.tags),
                "replay_pnl": float(pnl),
                "n_factors_covered": int(covered),
            }
        )
    per_event.sort(key=lambda r: r["replay_pnl"])  # worst-first

    return {
        "portfolio_name": book.name,
        "as_of": as_of,
        "n_factors": int(betas.shape[1]),
        "per_event": per_event,
    }


def compute_book_profile(
    portfolio: str | Portfolio,
    *,
    config: Config | None = None,
) -> dict[str, object]:
    """LLM-free pre-scenario book profile — "what am I holding?" for free.

    Runs the exact market path a scenario would (weekly prices, USD conversion,
    warm factor cache, the cash-aware standardized ridge) with zero Gemini
    involvement, and returns a JSON-safe dict: portfolio-level factor exposures
    (Σᵢ wᵢ·βᵢ,f per factor), per-name fit quality sorted by weight, and the
    1-week ±1σ idio dispersion floor. Nothing here is cached beyond the market
    layers — the profile recomputes from current data on every call.
    """
    config = config or load_config()
    book = get_portfolio(portfolio) if isinstance(portfolio, str) else portfolio

    betas, stats, as_of = _book_betas(book, config)

    weights = pd.Series(book.holdings, dtype=float).reindex(betas.index).fillna(0.0)
    exposures = betas.mul(weights, axis=0).sum(axis=0)
    idio_band_weekly = float(
        sum((book.holdings.get(t, 0.0) * s.idio_vol_weekly) ** 2 for t, s in stats.items()) ** 0.5
    )

    def _name_row(ticker: str, weight: float) -> dict[str, object]:
        s = stats.get(ticker)
        return {
            "ticker": ticker,
            "weight": float(weight),
            "r2": (float(s.r2) if s else None),
            "r2_adj": (float(s.r2_adj) if s and s.r2_adj is not None else None),
            "n_obs": (int(s.n_obs) if s else None),
            "idio_vol_weekly": (float(s.idio_vol_weekly) if s else None),
        }

    per_name = [
        _name_row(t, w)
        for t, w in sorted(book.holdings.items(), key=lambda kv: kv[1], reverse=True)
    ]
    return {
        "portfolio_name": book.name,
        "as_of": as_of,
        "factor_exposures": {str(f): float(v) for f, v in exposures.items()},
        "per_name": per_name,
        "idio_band_weekly": idio_band_weekly,
        "n_factors": int(betas.shape[1]),
    }


def compute_shock_completion(
    anchors: dict[str, float],
    *,
    horizon_weeks: float = 4.0,
    exposures: dict[str, float] | None = None,
    portfolio: str | Portfolio | None = None,
    config: Config | None = None,
) -> dict[str, object]:
    """Zero-LLM coherent scenario completion + Mahalanobis plausibility score.

    Uses the date-keyed Ledoit-Wolf shrunk weekly factor covariance. When
    `exposures` is omitted and `portfolio` is supplied, estimates the book's
    factor exposures via `_book_betas` so the response also quantifies direct vs
    correlated-completion P&L impact.
    """
    config = config or load_config()
    resolved_exposures = exposures
    if resolved_exposures is None and portfolio is not None:
        book = get_portfolio(portfolio) if isinstance(portfolio, str) else portfolio
        with ThreadPoolExecutor(max_workers=2) as pool:
            cov_future = pool.submit(get_factor_covariance, config.beta_lookback_weeks)
            betas_future = pool.submit(_book_betas, book, config)
            cov, delta = cov_future.result()
            betas, _stats, _as_of = betas_future.result()
        weights = pd.Series(book.holdings, dtype=float).reindex(betas.index).fillna(0.0)
        exp_series = betas.mul(weights, axis=0).sum(axis=0)
        resolved_exposures = {str(f): float(v) for f, v in exp_series.items()}
    else:
        cov, delta = get_factor_covariance(config.beta_lookback_weeks)

    return complete_and_score_shocks(
        anchors,
        cov=cov,
        shrinkage_delta=delta,
        horizon_weeks=horizon_weeks,
        exposures=resolved_exposures,
    )


def _lookup_cached_sample_market_shocks(
    scenario_text: str,
    *,
    effective_as_of: date,
    config: Config,
    cache: CacheProtocol | None,
) -> tuple[dict[str, float], list[str], str | None] | None:
    """Best-effort reuse of today's already-cached macro factor shocks for a
    curated scenario (checking hot LRU first, then GCS across sample books).

    Strips portfolio-specific periphery shocks so ONLY universal 26-factor
    market shocks are reused across arbitrary custom portfolios.
    """
    from app.data.sample_portfolios import SAMPLE_PORTFOLIOS

    candidate_keys = [
        compute_scenario_cache_key(
            scenario_text,
            sample_key,
            config=config,
            market_date=effective_as_of,
        )
        for sample_key in SAMPLE_PORTFOLIOS
    ]

    # Pass 1: sub-millisecond in-process hot LRU across all sample books.
    for ck in candidate_keys:
        hit = get_hot_scenario(ck)
        if hit is not None:
            return _extract_macro_template(hit)

    # Pass 2: GCS cache (checks msci_world first since prewarm warms it first).
    if cache is not None:
        for ck in candidate_keys:
            hit = _cached_json_or_miss(cache, ck, ttl_hours=24 * 7)
            if hit is not None:
                return _extract_macro_template(hit)
    return None


def _extract_macro_template(
    cached_payload: dict[str, object],
) -> tuple[dict[str, float], list[str], str | None] | None:
    raw_shocks = cached_payload.get("factor_shocks")
    if not isinstance(raw_shocks, list) or not raw_shocks:
        return None
    shocks: dict[str, float] = {}
    for item in raw_shocks:
        if isinstance(item, dict) and isinstance(item.get("factor"), str):
            val = item.get("shock")
            if isinstance(val, (int, float)) and math.isfinite(float(val)):
                shocks[item["factor"]] = float(val)
    if not shocks:
        return None
    analog_ids = [
        str(eid) for eid in (cached_payload.get("selected_event_ids") or []) if isinstance(eid, str)
    ]
    if not analog_ids and isinstance(cached_payload.get("analogs_selected"), list):
        analog_ids = [
            str(a["event_id"])
            for a in cached_payload["analogs_selected"]
            if isinstance(a, dict) and isinstance(a.get("event_id"), str)
        ]
    narrative = cached_payload.get("narrative")
    summary = narrative[:240].strip() if isinstance(narrative, str) and narrative.strip() else None
    return shocks, analog_ids, summary


def compute_stress_pack(
    portfolio: str | Portfolio,
    *,
    config: Config | None = None,
    cache: CacheProtocol | None = None,
    benchmark: str | None = None,
) -> dict[str, object]:
    """Zero-LLM 9-scenario Stress Pack for ANY portfolio (sample or custom).

    Estimates the portfolio's factor betas ONCE, then scores all 9 curated macro
    scenarios in a single vectorized pass using today's cached macro shock
    vectors (falling back transparently to empirical historical-analog medians
    when a scenario hasn't been pre-warmed yet). Never calls Gemini ($0 LLM cost).
    """
    from app.api.samples import SAMPLE_SCENARIOS

    config = config or load_config()
    book, resolved_key = _resolve_portfolio(portfolio, None)
    benchmark_ticker = _resolve_benchmark(book, resolved_key, benchmark)
    live_as_of = latest_market_date()

    resolved_cache: CacheProtocol | None = cache
    if resolved_cache is None and config.gcs_bucket:
        with contextlib.suppress(Exception):
            resolved_cache = CloudStorageCache(config.gcs_bucket, prefix="scenario_cache")

    def _fetch_bench_betas() -> pd.DataFrame | None:
        if not benchmark_ticker:
            return None
        cached = get_cached_benchmark_betas(
            benchmark_ticker,
            market_date=live_as_of,
            lookback_weeks=config.beta_lookback_weeks,
            alpha=config.ridge_alpha,
        )
        if cached is not None:
            return cached
        try:
            bench_portfolio = Portfolio(
                name=benchmark_ticker,
                description=f"Benchmark {benchmark_ticker}",
                holdings={benchmark_ticker: 1.0},
            )
            b_betas, _b_stats, _b_as_of = _book_betas(bench_portfolio, config)
            remember_benchmark_betas(
                benchmark_ticker,
                market_date=live_as_of,
                lookback_weeks=config.beta_lookback_weeks,
                alpha=config.ridge_alpha,
                betas=b_betas,
            )
            return b_betas
        except Exception as exc:  # noqa: BLE001 — benchmark is optional display adornment
            logger.warning(
                "Stress-pack benchmark betas unavailable for %s: %s", benchmark_ticker, exc
            )
            return None

    with ThreadPoolExecutor(max_workers=3) as pool:
        betas_future = pool.submit(_book_betas, book, config)
        matrix_future = pool.submit(get_event_returns_matrix)
        bench_future = pool.submit(_fetch_bench_betas)
        betas, _stats, as_of = betas_future.result()
        matrix = matrix_future.result()
        bench_betas = bench_future.result()

    events = load_events()

    def _resolve_one(item: tuple[str, dict[str, str]]) -> StressPackScenarioInput:
        sc_key, meta = item
        sc_name = meta["name"]
        sc_text = meta["text"]
        cached = _lookup_cached_sample_market_shocks(
            sc_text,
            effective_as_of=live_as_of,
            config=config,
            cache=resolved_cache,
        )
        if cached is not None:
            shocks, analog_ids, summary = cached
            return StressPackScenarioInput(
                key=sc_key,
                name=sc_name,
                text=sc_text,
                source="cached_macro_shocks",
                shocks=shocks,
                analog_ids=analog_ids,
                narrative_summary=summary,
            )
        tags = SCENARIO_FALLBACK_TAGS.get(sc_key, ("volatility",))
        preferred_ids = SCENARIO_FALLBACK_EVENTS.get(sc_key, ())
        emp_shocks, matched_ids = empirical_shocks_for_tags(
            matrix, events, tags, preferred_event_ids=preferred_ids
        )
        return StressPackScenarioInput(
            key=sc_key,
            name=sc_name,
            text=sc_text,
            source="historical_median",
            shocks=emp_shocks,
            analog_ids=matched_ids,
            narrative_summary=None,
        )

    # Parallelize GCS template lookups across the 9 curated scenarios (~150ms vs 1.5s).
    with ThreadPoolExecutor(max_workers=min(6, len(SAMPLE_SCENARIOS))) as lookup_pool:
        specs = list(lookup_pool.map(_resolve_one, SAMPLE_SCENARIOS.items()))

    return score_stress_pack(
        book,
        betas,
        specs,
        as_of=as_of,
        benchmark_ticker=benchmark_ticker,
        benchmark_betas=bench_betas,
    )


def _per_event_records(
    returns_matrix: pd.DataFrame,
    events: dict[str, HistoricalEvent],
) -> list[dict[str, object]]:
    """JSON-safe per-analog factor returns + window length (selection order).

    The same payload feeds the shock-extraction prompt's PER-EVENT section and
    `ScenarioResult.analog_event_returns`. Values are 4-dp decimal total returns
    over the event's exact-day window; None where the factor's ETF predates it.
    """
    records: list[dict[str, object]] = []
    for event_id, row in returns_matrix.iterrows():
        event = events[str(event_id)]
        records.append(
            {
                "event_id": str(event_id),
                "window_calendar_days": (event.end_date - event.start_date).days,
                "factor_returns": {
                    str(f): (round(float(v), 4) if pd.notna(v) else None) for f, v in row.items()
                },
            }
        )
    return records


def _analog_replay_block(
    portfolio: Portfolio,
    betas: pd.DataFrame,
    returns_matrix: pd.DataFrame,
) -> AnalogReplay:
    """Factor-only replay of each selected analog through the run's betas.

    Rows arrive (and leave) in selection order. Deterministic post-processing of
    the same keyed inputs as the betas and the envelope — no LLM involvement —
    so the block is cached with the canonical result like `regression_quality`.
    """
    entries: list[AnalogReplayEntry] = []
    for event_id, row in returns_matrix.iterrows():
        replay_pnl, covered = analog_replay_pnl(portfolio, betas, row.to_dict())
        entries.append(
            AnalogReplayEntry(
                event_id=str(event_id),
                replay_pnl=replay_pnl,
                n_factors_covered=covered,
                n_factors_total=len(row),
            )
        )
    pnls = [e.replay_pnl for e in entries]
    return AnalogReplay(
        per_event=entries,
        min_pnl=min(pnls),
        median_pnl=float(statistics.median(pnls)),
        max_pnl=max(pnls),
    )


def _pnl_uncertainty_block(
    stats: dict[str, TickerRegressionStats],
    holdings: dict[str, float],
    window_calendar_days: list[int],
) -> PnLUncertainty | None:
    """±1σ idio band over the median selected-analog horizon.

    Shock-independent (residual vols + analog windows only) and deterministic
    from the keyed vintage — cached with the canonical, recomputed on
    adjustments from the same inputs. None when no analog windows are known
    (old canonicals without `analog_event_returns`).
    """
    if not window_calendar_days:
        return None
    horizon_weeks = float(statistics.median(window_calendar_days)) / 7.0
    weekly, band = portfolio_idio_band(stats, holdings, horizon_weeks)
    return PnLUncertainty(
        band_1sigma=band,
        portfolio_idio_vol_weekly=weekly,
        horizon_weeks=horizon_weeks,
    )


def _severity_ladder_block(
    portfolio: Portfolio,
    betas: pd.DataFrame,
    factor_shocks: list[FactorShock],
    factor_envelope: dict[str, dict[str, float]],
    *,
    periphery_total: float,
) -> SeverityLadder:
    """Envelope-constrained worst/base/best engine P&L (vertex of the shock box).

    P&L is linear in each factor's shock, so its min/max over the per-factor
    [p10, p90] box is attained by pushing each banded shock to whichever band
    edge is adverse (resp. favorable) for THIS book's exposure
    `E_f = Σ_t w_t·β_{t,f}` — NOT by all-p10/all-p90 rungs, whose ordering a
    negative exposure flips. Banded means envelope `count ≥ 3` with finite
    p10/p90 — the same gate `validate_factor_overrides` puts on the adjustment
    sliders; low-evidence shocks are held at their proposed values in every
    rung, removed (0.0) shocks contribute nothing, and the periphery total
    rides along unchanged. `worst ≤ base ≤ best` holds whenever every banded
    shock sits inside its own band (the proposal and adjustment validators
    both enforce this). Shock-DEPENDENT — recomputed on adjustments, unlike
    the preserved `analog_replay`.
    """
    weights = pd.Series(portfolio.holdings, dtype=float).reindex(betas.index).fillna(0.0)
    exposures = betas.mul(weights, axis=0).sum(axis=0)

    worst = base = best = periphery_total
    n_banded = 0
    n_held = 0
    for fs in factor_shocks:
        if fs.shock == 0.0 or fs.factor not in exposures.index:
            continue
        exposure = float(exposures[fs.factor])
        base_contrib = exposure * fs.shock
        base += base_contrib

        env = factor_envelope.get(fs.factor) or {}
        count = env.get("count")
        p10 = env.get("p10")
        p90 = env.get("p90")
        banded = (
            count is not None
            and count >= MIN_ENVELOPE_COUNT_FOR_BAND_CHECK
            and p10 is not None
            and p90 is not None
            and math.isfinite(p10)
            and math.isfinite(p90)
        )
        if banded:
            lo = exposure * float(p10)
            hi = exposure * float(p90)
            worst += min(lo, hi)
            best += max(lo, hi)
            n_banded += 1
        else:
            worst += base_contrib
            best += base_contrib
            n_held += 1

    return SeverityLadder(
        worst_pnl=float(worst),
        base_pnl=float(base),
        best_pnl=float(best),
        n_banded=n_banded,
        n_held=n_held,
    )


def _regression_quality_block(
    stats: dict[str, TickerRegressionStats],
    config: Config,
) -> RegressionQuality:
    """Map the estimator's fit stats into the cached `ScenarioResult` block."""
    return RegressionQuality(
        estimator=REGRESSION_ESTIMATOR_ID,
        lookback_weeks=config.beta_lookback_weeks,
        alpha=config.ridge_alpha,
        min_obs=MIN_REGRESSION_WEEKS,
        by_ticker={
            ticker: TickerRegressionQuality(
                r2=s.r2,
                n_obs=s.n_obs,
                idio_vol_weekly=s.idio_vol_weekly,
                r2_adj=s.r2_adj,
                p_eff=s.p_eff,
            )
            for ticker, s in stats.items()
        },
    )


def _resolve_benchmark(
    portfolio: Portfolio, resolved_key: str, benchmark: str | None
) -> str | None:
    """Benchmark ticker: explicit request wins, else the sample's own benchmark."""
    if benchmark:
        return benchmark.strip().upper() or None
    if portfolio.benchmark:
        return portfolio.benchmark
    return sample_benchmark(resolved_key)


def _benchmark_overlay(
    result: ScenarioResult,
    benchmark_ticker: str | None,
    *,
    config: Config,
    factor_returns=None,
    factor_history=None,
    benchmark_returns=None,
) -> ScenarioResult:
    """Attach benchmark + active-return as a NON-cached overlay (mirrors `_apply_mtm`).

    The benchmark is run as a one-holding portfolio through the result's own
    `factor_shocks` (empty periphery). Benchmark total P&L and naive attribution
    are sufficient for active return, so conditional maps are deliberately skipped.
    This is a display adornment: any failure logs and leaves the benchmark fields
    None rather than failing the run. Pre-fetched returns are reused on a cache miss;
    the cache-hit path fetches its own vintage-correct inputs.
    """
    if not benchmark_ticker:
        return result
    try:
        is_backdated = result.market_date < latest_market_date()
        yf_end = (result.market_date + timedelta(days=1)) if is_backdated else None
        bench_portfolio = Portfolio(
            name=benchmark_ticker,
            description="Benchmark",
            holdings={benchmark_ticker: 1.0},
        )
        can_use_beta_cache = (
            not is_backdated
            and benchmark_returns is None
            and fetch_weekly_prices is _REAL_FETCH_WEEKLY_PRICES
            and estimate_betas_for_portfolio is _REAL_ESTIMATE_BETAS
        )
        bench_betas = (
            get_cached_benchmark_betas(
                benchmark_ticker,
                market_date=result.market_date,
                lookback_weeks=config.beta_lookback_weeks,
                alpha=config.ridge_alpha,
            )
            if can_use_beta_cache
            else None
        )
        if bench_betas is None:
            if factor_returns is None:
                if is_backdated:
                    factor_returns, factor_history = fetch_factor_returns_with_history(
                        lookback_weeks=config.beta_lookback_weeks, end=yf_end
                    )
                else:
                    factor_returns, factor_history = get_factor_returns_with_history(
                        lookback_weeks=config.beta_lookback_weeks
                    )
            if benchmark_returns is None:
                bench_prices = fetch_weekly_prices(
                    [benchmark_ticker], lookback_weeks=config.beta_lookback_weeks, end=yf_end
                )
                benchmark_returns = compute_weekly_returns(bench_prices)
            bench_betas, _ = estimate_betas_for_portfolio(
                bench_portfolio,
                lookback_weeks=config.beta_lookback_weeks,
                alpha=config.ridge_alpha,
                factor_returns=factor_returns,
                ticker_returns=benchmark_returns,
            )
            if (
                not is_backdated
                and fetch_weekly_prices is _REAL_FETCH_WEEKLY_PRICES
                and estimate_betas_for_portfolio is _REAL_ESTIMATE_BETAS
            ):
                remember_benchmark_betas(
                    benchmark_ticker,
                    market_date=result.market_date,
                    lookback_weeks=config.beta_lookback_weeks,
                    alpha=config.ridge_alpha,
                    betas=bench_betas,
                )
        bench_pnl = portfolio_pnl(
            bench_portfolio,
            bench_betas,
            shocks={fs.factor: fs.shock for fs in result.factor_shocks},
            periphery_shocks={},
            factor_returns_history=None,
        )
        return result.model_copy(
            update={
                "benchmark_ticker": benchmark_ticker,
                "benchmark_pnl": PortfolioPnL(**bench_pnl),
                "active_return": result.portfolio_pnl.total_pnl - bench_pnl["total_pnl"],
            }
        )
    except Exception as exc:  # noqa: BLE001 — benchmark is a display adornment, degrade gracefully
        logger.warning("Benchmark overlay unavailable for %s: %s", benchmark_ticker, exc)
        return result


def run_scenario(
    scenario_text: str,
    portfolio: str | Portfolio | None = None,
    *,
    config: Config | None = None,
    gemini: GeminiClient | None = None,
    cache: CacheProtocol | None = None,
    market_date: date | None = None,
    skip_cache: bool = False,
    portfolio_key: str | None = None,
    progress: ProgressCallback | None = None,
    position_quantities: dict[str, float] | None = None,
    portfolio_nav: float | None = None,
    reporting_currency: str | None = None,
    pinned_event_ids: list[str] | None = None,
    benchmark: str | None = None,
    language: SupportedLanguage = "en",
) -> ScenarioResult:
    """End-to-end pipeline.

    The `market_date` argument doubles as the as-of date. When it equals today,
    the pipeline runs the standard live-grounded path (Google Search citations,
    warm-cached factor returns). When it is in the past, the pipeline switches
    to vintage-controlled backdated mode:

      * The historical-events registry is filtered to `event.end_date <=
        effective_as_of` so the analog selector cannot see future-dated events.
      * yfinance fetches pass `end=effective_as_of + 1 day` (the +1 day is
        because yfinance `end=` is exclusive) and the warm cache is bypassed.
      * The narrative call goes through `_analog_grounded_narrative` (no Google
        Search) so the LLM is constrained to analog-event grounding.

    `effective_as_of` is the last NYSE trading day on or before the user's
    requested `market_date`, resolved via `resolve_effective_market_date`.

    Args:
        scenario_text: natural-language scenario description.
        portfolio: a sample-portfolio key (str), a Portfolio object (custom), or None
            (in which case `portfolio_key` MUST be given). Cannot be combined with
            `portfolio_key`.
        portfolio_key: back-compat keyword equivalent to passing `portfolio=<str>`.
            Cannot be combined with `portfolio`.
        gemini, cache: dependency-injected for tests.
        progress: optional callback invoked at stage boundaries. See ProgressCallback.

    Raises:
        ValueError: when backdating yields < MIN_ELIGIBLE_ANALOG_EVENTS analogs.
            (API layer translates to HTTP 422 with the as-of date in the message.)
    """
    portfolio_obj, resolved_key = _resolve_portfolio(portfolio, portfolio_key)

    config = config or load_config()
    gemini = gemini or GeminiClient(config)
    if cache is None:
        cache = CloudStorageCache(config.gcs_bucket, prefix="scenario_cache")

    # The latest NYSE close is the single anchor for "live": the default as-of
    # AND the live-vs-backdated classification both derive from it, computed once
    # so a run crossing 16:00 ET can't classify itself inconsistently.
    live_as_of = latest_market_date()
    requested_as_of = market_date or live_as_of
    effective_as_of = resolve_effective_market_date(requested_as_of, today_fn=lambda: live_as_of)
    is_backdated = effective_as_of < live_as_of
    # Pinned-analog runs (narrative-decomposition subsets) skip analog selection and
    # live Google-Search grounding, removing context/news drift while leaving model
    # calls stochastic. They share the analog-only narrative path with backdated runs.
    use_analog_only = is_backdated or pinned_event_ids is not None
    progress = progress or _noop

    # Benchmark for relative (active) return — explicit request wins, else the
    # sample portfolio's own benchmark. Attached as a non-cached overlay below.
    benchmark_ticker = _resolve_benchmark(portfolio_obj, resolved_key, benchmark)

    # Cache key uses effective_as_of — that's what determines the actual data
    # used. A user picking a weekend resolves to the prior Friday, and both
    # requests should share a cache entry.
    # In quantity (MTM) mode the weights are derived from marks, so the key is
    # folded on the raw quantities and the provisional holdings are dropped from
    # the hash (NAV / FX / marks are never keyed — applied post-retrieval).
    progress("cache_check", "start")
    key = scenario_cache_key(
        scenario_text=scenario_text,
        portfolio_key=resolved_key,
        portfolio_holdings={} if position_quantities else portfolio_obj.holdings,
        market_date=effective_as_of,
        model_id=config.vertex_model_id,
        prompt_version=PROMPT_VERSION,
        factor_universe_version=factor_universe_version(),
        events_version=events_version(),
        regression_spec=regression_spec(
            lookback_weeks=config.beta_lookback_weeks, alpha=config.ridge_alpha
        ),
        position_quantities=position_quantities,
        pinned_event_ids=pinned_event_ids,
        structured_thinking_level=config.structured_thinking_level,
        selection_thinking_level=config.selection_thinking_level,
        language=language,
    )

    if not skip_cache:
        cached = _cached_json_or_miss(cache, key, ttl_hours=24 * config.llm_cache_ttl_days)
        if cached is not None:
            progress("cache_hit", "done")
            # Also record it on the access-log line. The progress callback only
            # reaches the browser, so without this the hit rate has a numerator
            # (usage_daily.runs counts paid misses) but no denominator.
            tag_request(cache_hit=True)
            # Cache holds the return-space canonical (+ quantity inputs); the NAV /
            # marks are recomputed here so a cache hit never serves stale dollars.
            cached_result = ScenarioResult.model_validate(cached)
            marked = _apply_mtm(
                cached_result,
                position_quantities=position_quantities or cached_result.position_quantities,
                portfolio_nav=portfolio_nav,
                reporting_currency=reporting_currency or cached_result.reporting_currency,
            )
            # Benchmark attaches on the hit path too (it fetches its own
            # vintage-correct factor + benchmark returns) so a cache hit never
            # silently drops the benchmark.
            return _benchmark_overlay(marked, benchmark_ticker, config=config)
    tag_request(cache_hit=False)
    progress("cache_check", "done")

    # Quantity (MTM) mode: mark the book BEFORE the Gemini chain so the LLM prompt
    # AND the engine both see the price-derived weights. Marking is a short serial
    # prefix here and is fail-closed (a missing/stale price or FX raises MarkingError
    # → the API surfaces 503, never a percentage-only valuation).
    mark_result: MarkResult | None = None
    if position_quantities:
        mark_result = mark_book(
            position_quantities,
            as_of=effective_as_of,
            reporting_currency=reporting_currency or "USD",
        )
        portfolio_obj = Portfolio(
            name=portfolio_obj.name,
            description=portfolio_obj.description,
            holdings=mark_result.weights,
        )

    # Event registry — full for live runs, end-date-filtered for backdated runs.
    full_events = load_events()
    if is_backdated:
        events = filter_events_as_of(full_events, effective_as_of)
        if len(events) < MIN_ELIGIBLE_ANALOG_EVENTS:
            raise ValueError(
                f"Backdating to {effective_as_of.isoformat()} leaves only "
                f"{len(events)} eligible historical analogs "
                f"(minimum {MIN_ELIGIBLE_ANALOG_EVENTS} required). Try a more "
                f"recent as-of date."
            )
        analog_summaries = summarize_events(events)
    else:
        events = full_events
        analog_summaries = event_summaries()

    factor_universe_desc = [
        {
            "name": f.name,
            "ticker": f.ticker,
            "group": f.group,
            "short_label": f.short_label,
            "display_name": f.display_name,
            "description": f.description,
        }
        for f in FACTORS.values()
    ]

    # yfinance end= is exclusive; +1 day yields a bar inclusive of effective_as_of.
    # Live runs pass end=None and let the helper anchor on today.
    yf_end = (effective_as_of + timedelta(days=1)) if is_backdated else None

    # Fetch portfolio prices, benchmark, factor history, and VIX/TNX regime
    # indicators in parallel BEFORE the LLM calls so analog selection, narrative
    # grounding, and shock extraction all see point-in-time starting levels
    # (VIX regime, term structure, macro trends, and held-ticker drawdowns).
    # Backdated runs bypass the warm cache and pass `end=yf_end` everywhere.
    with ThreadPoolExecutor(max_workers=4) as pool:
        progress("market", "start")
        portfolio_future = pool.submit(
            fetch_weekly_prices,
            _market_tickers(portfolio_obj),
            lookback_weeks=config.beta_lookback_weeks,
            end=yf_end,
        )
        # Fetch the benchmark's prices in the same batch (overlaps the Gemini
        # chain) so the post-cache benchmark overlay on the miss path is free.
        benchmark_future = (
            pool.submit(
                fetch_weekly_prices,
                [benchmark_ticker],
                lookback_weeks=config.beta_lookback_weeks,
                end=yf_end,
            )
            if benchmark_ticker
            else None
        )
        if is_backdated:
            factors_future = pool.submit(
                fetch_factor_returns_with_history,
                lookback_weeks=config.beta_lookback_weeks,
                end=yf_end,
            )
        else:
            factors_future = pool.submit(
                get_factor_returns_with_history,
                lookback_weeks=config.beta_lookback_weeks,
            )
        if is_backdated:
            regime_future = pool.submit(
                fetch_regime_indicators,
                end=yf_end,
                fetch_fn=fetch_weekly_prices,
            )
        else:
            regime_future = pool.submit(
                get_regime_indicators,
                fetch_fn=fetch_weekly_prices,
            )

        ticker_prices = portfolio_future.result()
        factor_returns, factor_history = factors_future.result()
        regime_prices = regime_future.result()
        vintage_dropped_factors: list[str] = []
        if is_backdated and not factor_returns.empty:
            vintage_factors, dropped = select_vintage_factors(
                factor_returns, min_obs=MIN_REGRESSION_WEEKS
            )
            if dropped and vintage_factors.shape[1] > 0:
                factor_returns = vintage_factors
                vintage_dropped_factors = dropped
                if factor_history is not None:
                    keep_hist = [c for c in factor_returns.columns if c in factor_history.columns]
                    factor_history = factor_history[keep_hist] if keep_hist else None
                factor_universe_desc = [
                    desc
                    for desc in factor_universe_desc
                    if desc["name"] in set(factor_returns.columns)
                ]
        market_context = (
            build_market_regime_context(
                as_of_date=effective_as_of,
                factor_returns=factor_returns,
                ticker_prices=ticker_prices,
                portfolio_holdings=portfolio_obj.holdings,
                regime_prices=regime_prices,
            )
            or None
        )
        progress("market", "done")

        # Overlap FX conversion, ridge beta estimation, and full-universe
        # LinearExplainer pre-fitting with the ~45s Gemini chain: none of these
        # depend on the LLM's outputs, so computing them in the background cuts
        # ~2-4s off the post-LLM tail on every cache miss.
        def _prepare_betas_and_explainer() -> tuple[pd.DataFrame, dict[str, TickerRegressionStats]]:
            t_returns = convert_weekly_returns_to_usd(
                compute_weekly_returns(ticker_prices), end=yf_end
            )
            b_df, r_stats = _estimate_betas_cash_aware(
                portfolio_obj,
                config=config,
                factor_returns=factor_returns,
                ticker_returns=t_returns,
            )
            if factor_history is not None:
                weights_s = (
                    pd.Series(portfolio_obj.holdings, name="weight").reindex(b_df.index).fillna(0.0)
                )
                with contextlib.suppress(Exception):
                    warm_full_conditional_explainer(b_df, weights_s, factor_history)
            return b_df, r_stats

        betas_future = pool.submit(_prepare_betas_and_explainer)

        progress("analogs", "start")
        if pinned_event_ids is not None:
            # Fixed-context decomposition: reuse the source scenario's analog set
            # verbatim so subset payoffs do not drift through LLM re-selection.
            selected_ids = list(pinned_event_ids)
            selected_events = [
                AnalogSelection(
                    event_id=eid,
                    why_relevant="Pinned from the source scenario (fixed-context decomposition).",
                )
                for eid in selected_ids
            ]
        else:
            select_kw: dict[str, object] = {}
            if language != "en" and _supports_kwarg(gemini.select_analogs, "language"):
                select_kw["language"] = language
            if market_context and _supports_kwarg(gemini.select_analogs, "market_context"):
                select_kw["market_context"] = market_context
            analog_out = gemini.select_analogs(scenario_text, analog_summaries, **select_kw)
            selected_events = analog_out.selected_events
            selected_ids = [a.event_id for a in selected_events]
        # Guard against the selector hallucinating an event id outside the
        # (possibly backdate-filtered) registry — or a pinned id no longer present.
        # compute_envelope would otherwise raise a bare KeyError, which the /run
        # endpoint does not map (it catches ValueError -> 422).
        unknown_ids = sorted({eid for eid in selected_ids if eid not in events})
        if unknown_ids:
            raise ValueError(
                f"Analog selector returned event ids not in the "
                f"{'backdated ' if is_backdated else ''}registry: {unknown_ids}. "
                "Please re-run the scenario."
            )
        # Cardinality enforcement of record — the "2 to 5" in the selection prompt
        # is guidance only, and the pinned path bypasses the LLM entirely.
        # Duplicate ids within bounds are caught by the selected-event helper.
        unique_ids = set(selected_ids)
        if not (MIN_SELECTED_ANALOGS <= len(unique_ids) <= MAX_SELECTED_ANALOGS):
            raise ValueError(
                f"Analog selection must contain {MIN_SELECTED_ANALOGS} to "
                f"{MAX_SELECTED_ANALOGS} unique events; got {len(unique_ids)}. "
                "Please re-run the scenario."
            )
        progress("analogs", "done")

        progress("envelope", "start")
        returns_matrix = get_selected_event_returns_matrix(selected_ids, registry=events)
        envelope = compute_envelope_from_matrix(returns_matrix)
        per_event_returns = _per_event_records(returns_matrix, events)
        progress("envelope", "done")

        progress("narrative", "start")
        propose_kw: dict[str, object] = {}
        if language != "en" and _supports_kwarg(gemini.propose_shocks_with_retry, "language"):
            propose_kw["language"] = language
        if market_context and _supports_kwarg(gemini.propose_shocks_with_retry, "market_context"):
            propose_kw["market_context"] = market_context
        if use_analog_only:
            # Backdated OR pinned-decomposition: ground the narrative in the selected
            # analog events only (no Google Search). Build the full event payload.
            selected_analog_events = [
                {
                    "id": e.id,
                    "name": e.name,
                    "start_date": e.start_date.isoformat(),
                    "end_date": e.end_date.isoformat(),
                    "tags": list(e.tags),
                    "description": e.description,
                }
                for e in (events[eid] for eid in selected_ids if eid in events)
            ]
            shock_out, citations = gemini.propose_shocks_with_retry(
                scenario_text=scenario_text,
                portfolio=portfolio_obj,
                factor_universe_descriptions=factor_universe_desc,
                envelope=envelope,
                events_registry=events,
                analog_grounded=True,
                as_of_date=effective_as_of,
                selected_analog_events=selected_analog_events,
                per_event_returns=per_event_returns,
                **propose_kw,
            )
        else:
            shock_out, citations = gemini.propose_shocks_with_retry(
                scenario_text=scenario_text,
                portfolio=portfolio_obj,
                factor_universe_descriptions=factor_universe_desc,
                envelope=envelope,
                events_registry=events,
                per_event_returns=per_event_returns,
                **propose_kw,
            )
        progress("narrative", "done")

    progress("betas", "start")
    betas, regression_stats = betas_future.result()
    analog_replay = _analog_replay_block(portfolio_obj, betas, returns_matrix)
    progress("betas", "done")

    progress("attribution", "start")
    vintage_dropped_set = set(vintage_dropped_factors)
    applied_factor_shocks = {
        fs.factor: fs.shock
        for fs in shock_out.factor_shocks
        if fs.factor not in vintage_dropped_set or fs.factor in betas.columns
    }
    pnl = portfolio_pnl(
        portfolio_obj,
        betas,
        shocks=applied_factor_shocks,
        periphery_shocks={
            ps.ticker: ps.shock for ps in shock_out.periphery_shocks if ps.ticker != CASH_TICKER
        },
        factor_returns_history=factor_history,
    )
    progress("attribution", "done")

    factor_envelope = {
        name: {
            "mean": float(row["mean"]) if row["count"] > 0 else 0.0,
            "p10": float(row["p10"]) if row["count"] > 0 else 0.0,
            "p90": float(row["p90"]) if row["count"] > 0 else 0.0,
            "count": int(row["count"]),
        }
        for name, row in envelope.iterrows()
    }

    portfolio_pnl_model = PortfolioPnL(**pnl)
    regression_quality = _regression_quality_block(regression_stats, config)
    pnl_uncertainty = _pnl_uncertainty_block(
        regression_stats,
        portfolio_obj.holdings,
        [int(rec["window_calendar_days"]) for rec in per_event_returns],
    )
    severity_ladder = _severity_ladder_block(
        portfolio_obj,
        betas,
        shock_out.factor_shocks,
        factor_envelope,
        periphery_total=sum(portfolio_pnl_model.by_ticker_periphery.values()),
    )
    risk_diagnostics = generate_risk_diagnostics(
        factor_shocks=shock_out.factor_shocks,
        envelope=envelope,
        factor_returns_history=factor_history,
        portfolio_pnl=portfolio_pnl_model,
        portfolio_holdings=portfolio_obj.holdings,
        periphery_shocks=shock_out.periphery_shocks,
        regression_quality=regression_quality,
        analog_replay=analog_replay,
    )

    result = ScenarioResult(
        scenario_text=scenario_text,
        market_date=effective_as_of,
        portfolio_key=resolved_key,
        portfolio_name=portfolio_obj.name,
        portfolio_holdings=dict(portfolio_obj.holdings),
        analogs_selected=selected_events,
        factor_shocks=shock_out.factor_shocks,
        periphery_shocks=shock_out.periphery_shocks,
        narrative=shock_out.narrative,
        citations=citations,
        factor_envelope=factor_envelope,
        portfolio_pnl=portfolio_pnl_model,
        risk_diagnostics=risk_diagnostics,
        regression_quality=regression_quality,
        analog_event_returns=[AnalogEventReturns.model_validate(rec) for rec in per_event_returns],
        analog_replay=analog_replay,
        pnl_uncertainty=pnl_uncertainty,
        severity_ladder=severity_ladder,
        requested_as_of_date=requested_as_of,
        narrative_mode="analog_only" if use_analog_only else "grounded",
        selected_event_ids=selected_ids,
        # Cache the quantity INPUTS (already in the key, deterministic) so a hit or
        # an adjustment can re-mark; the marked dollar OUTPUTS (nav/values/marks/fx)
        # are deliberately left None here and attached post-retrieval, never cached.
        position_quantities=dict(position_quantities) if position_quantities else None,
        reporting_currency=(reporting_currency or "USD") if position_quantities else None,
        language=language,
    )

    # Persist the return-space canonical only (no NAV / dollars / marks / benchmark).
    _put_json_best_effort(cache, key, result.model_dump(mode="json"))

    marked = _apply_mtm(
        result,
        position_quantities=position_quantities,
        portfolio_nav=portfolio_nav,
        reporting_currency=reporting_currency,
        precomputed=mark_result,
    )
    # Benchmark overlay (never cached) — reuse the factor history already fetched
    # and the benchmark prices fetched in the same market batch. Guard the future
    # so a transient benchmark fetch failure never turns a completed, already-paid
    # Gemini scenario run into a 503.
    benchmark_returns = None
    benchmark_failed = False
    if benchmark_future is not None:
        try:
            benchmark_returns = compute_weekly_returns(benchmark_future.result())
        except Exception as exc:  # noqa: BLE001 — benchmark is a display adornment
            logger.warning("Benchmark price fetch unavailable for %s: %s", benchmark_ticker, exc)
            benchmark_failed = True
    if benchmark_failed:
        return marked
    return _benchmark_overlay(
        marked,
        benchmark_ticker,
        config=config,
        factor_returns=factor_returns,
        factor_history=factor_history,
        benchmark_returns=benchmark_returns,
    )


def adjust_scenario_shocks(
    cache_key: str,
    *,
    overrides: dict[str, float] | None = None,
    adjustment_text: str | None = None,
    config: Config | None = None,
    gemini: GeminiClient | None = None,
    cache: CacheProtocol | None = None,
    benchmark: str | None = None,
) -> ScenarioResult:
    """Apply a structured edit to a cached canonical scenario.

    Exactly one of `overrides` (manual slider mode: full factor->value map) or
    `adjustment_text` (prompt mode) must be set.

    Manual mode skips Gemini entirely and recomputes P&L from the overrides.
    Prompt mode runs ONE patch-only Gemini call (no Google Search) that returns
    a `ShockEditPatch`; if scope is "rerun_required" we raise RuntimeError so
    the API layer can surface the rejection_reason to the user.

    The derived result is NOT cached. It preserves narrative, citations,
    analogs_selected, periphery_shocks, factor_envelope, and the rest of the
    canonical result byte-for-byte via model_copy; only factor_shocks,
    portfolio_pnl, and adjustment_history are updated.

    Raises:
        ValueError:    invalid args (both/neither, validation failures).
        LookupError:   cache_key not found or expired.
        RuntimeError:  prompt scope classified as "rerun_required".
    """
    if (overrides is None) == (adjustment_text is None):
        raise ValueError("Exactly one of `overrides` or `adjustment_text` must be set.")

    config = config or load_config()
    if cache is None:
        cache = CloudStorageCache(config.gcs_bucket, prefix="scenario_cache")

    # NOT degraded to a miss like the run path: this path REQUIRES the canonical,
    # so a backend outage must not be reported as an expired key (410).
    cached = get_hot_scenario(cache_key) if isinstance(cache, CloudStorageCache) else None
    if cached is None:
        try:
            cached = cache.get_json(cache_key, ttl_hours=24 * config.llm_cache_ttl_days)
        except Exception as exc:  # noqa: BLE001 — re-raised as a coded 503
            raise ScenarioCacheUnavailable(f"Scenario cache unavailable: {exc}") from exc
        if cached is not None and isinstance(cache, CloudStorageCache):
            put_hot_scenario(cache_key, cached)
    if cached is None:
        raise LookupError(f"Scenario result not found for cache_key={cache_key!r}.")
    canonical = ScenarioResult.model_validate(cached)

    # Reconstruct the portfolio from the CANONICAL holdings for ALL portfolios
    # (not just custom). The holdings dict is part of the cache-key hash, so it is
    # the trusted as-run book. Rebuilding sample portfolios via get_portfolio would
    # silently recompute against the *current* sample weights, so after a weight
    # refresh an adjustment of an old cached scenario would drift off its canonical.
    portfolio_obj = Portfolio(
        name=canonical.portfolio_name,
        description="Canonical portfolio (reconstructed for adjustment)",
        holdings=dict(canonical.portfolio_holdings),
        benchmark=canonical.benchmark_ticker or sample_benchmark(canonical.portfolio_key),
    )
    # Benchmark for the adjusted result's overlay: explicit (client-resent) wins,
    # else the canonical's own (overlay-only ⇒ not recoverable from cache for
    # custom books, so the client resends it).
    benchmark_ticker = _resolve_benchmark(portfolio_obj, canonical.portfolio_key, benchmark)

    canonical_shocks = {fs.factor: fs.shock for fs in canonical.factor_shocks}

    kind: str
    prompt_text: str | None
    new_reasonings: dict[str, str]

    if overrides is not None:
        kind = "manual"
        prompt_text = None
        errors = validate_factor_overrides(canonical, overrides)
        if errors:
            raise ValueError("Override validation failed: " + " | ".join(errors))
        new_shocks = dict(overrides)
        new_reasonings = {
            f: f"Manual override: {f} set to {v:.4f}."
            for f, v in overrides.items()
            if v != canonical_shocks.get(f)
        }
    else:
        kind = "prompt"
        prompt_text = adjustment_text
        gemini = gemini or GeminiClient(config)
        envelope_df = _envelope_df_from_canonical(canonical)
        factor_universe_desc = [
            {
                "name": f.name,
                "ticker": f.ticker,
                "group": f.group,
                "short_label": f.short_label,
                "display_name": f.display_name,
                "description": f.description,
            }
            for f in FACTORS.values()
        ]
        edit_lang_kw: dict[str, object] = (
            {"language": canonical.language} if canonical.language != "en" else {}
        )
        patch = gemini.propose_shock_edit(
            prior_factor_shocks=[
                {"factor": fs.factor, "shock": fs.shock, "reasoning": fs.reasoning}
                for fs in canonical.factor_shocks
            ],
            adjustment_text=adjustment_text or "",
            envelope=envelope_df,
            factor_universe_descriptions=factor_universe_desc,
            **edit_lang_kw,
        )
        if patch.scope == "rerun_required":
            raise RuntimeError(
                patch.rejection_reason
                or "This adjustment changes the scenario; please rerun with new text."
            )

        # Build overrides by starting from canonical and applying patch edits.
        new_shocks = dict(canonical_shocks)
        new_reasonings = {}
        for edit in patch.edits:
            new_shocks[edit.factor] = edit.new_shock
            new_reasonings[edit.factor] = edit.reasoning

        # Belt-and-braces: the prompt forbids new factors, but the validator
        # double-checks. This catches mis-classified patches before they hit pnl.
        errors = validate_factor_overrides(canonical, new_shocks)
        if errors:
            raise ValueError("Patch validation failed: " + " | ".join(errors))

    # Recompute P&L with the new shocks. Periphery shocks come from canonical untouched.
    periphery_shocks = {ps.ticker: ps.shock for ps in canonical.periphery_shocks}

    # CRITICAL: vintage-control the market fetches. If the canonical scenario was
    # run as-of a past date, the adjustment must refetch using that same as-of —
    # otherwise the new P&L would mix backdated shocks with current betas/factor
    # history, which is a look-ahead leak. Backdated path also bypasses the warm
    # cache (which always returns current data).
    canonical_is_backdated = canonical.market_date < latest_market_date()
    yf_end = (canonical.market_date + timedelta(days=1)) if canonical_is_backdated else None

    with ThreadPoolExecutor(max_workers=3) as pool:
        portfolio_future = pool.submit(
            fetch_weekly_prices,
            _market_tickers(portfolio_obj),
            lookback_weeks=config.beta_lookback_weeks,
            end=yf_end,
        )
        if canonical_is_backdated:
            factors_future = pool.submit(
                fetch_factor_returns_with_history,
                lookback_weeks=config.beta_lookback_weeks,
                end=yf_end,
            )
        else:
            factors_future = pool.submit(
                get_factor_returns_with_history,
                lookback_weeks=config.beta_lookback_weeks,
            )
        benchmark_future = (
            pool.submit(
                fetch_weekly_prices,
                [benchmark_ticker],
                lookback_weeks=config.beta_lookback_weeks,
                end=yf_end,
            )
            if benchmark_ticker
            else None
        )
        ticker_prices = portfolio_future.result()
        factor_returns, factor_history = factors_future.result()
        adj_dropped_factors: set[str] = set()
        if canonical_is_backdated and not factor_returns.empty:
            vintage_factors, dropped = select_vintage_factors(
                factor_returns, min_obs=MIN_REGRESSION_WEEKS
            )
            if dropped and vintage_factors.shape[1] > 0:
                factor_returns = vintage_factors
                adj_dropped_factors = set(dropped)
                if factor_history is not None:
                    keep_hist = [c for c in factor_returns.columns if c in factor_history.columns]
                    factor_history = factor_history[keep_hist] if keep_hist else None
        adj_benchmark_returns = None
        adj_benchmark_failed = False
        if benchmark_future is not None:
            try:
                adj_benchmark_returns = compute_weekly_returns(benchmark_future.result())
            except Exception as exc:  # noqa: BLE001 — benchmark is a display adornment
                logger.warning(
                    "Benchmark price fetch unavailable for %s during adjust: %s",
                    benchmark_ticker,
                    exc,
                )
                adj_benchmark_failed = True
    # Same USD conversion as run_scenario, vintage-correct to the canonical as-of.
    ticker_returns = convert_weekly_returns_to_usd(
        compute_weekly_returns(ticker_prices), end=yf_end
    )

    betas, regression_stats = _estimate_betas_cash_aware(
        portfolio_obj,
        config=config,
        factor_returns=factor_returns,
        ticker_returns=ticker_returns,
    )

    adj_applied_shocks = {
        k: v for k, v in new_shocks.items() if k not in adj_dropped_factors or k in betas.columns
    }
    pnl = portfolio_pnl(
        portfolio_obj,
        betas,
        shocks=adj_applied_shocks,
        periphery_shocks={t: s for t, s in periphery_shocks.items() if t != CASH_TICKER},
        factor_returns_history=factor_history,
    )

    # Build the new factor_shocks list, preserving reasoning for unchanged factors.
    new_factor_shocks: list[FactorShock] = []
    for fs in canonical.factor_shocks:
        new_value = new_shocks.get(fs.factor, fs.shock)
        new_factor_shocks.append(
            FactorShock(
                factor=fs.factor,
                shock=new_value,
                reasoning=new_reasonings.get(fs.factor, fs.reasoning),
            )
        )

    changed = {
        fs.factor: [canonical_shocks[fs.factor], new_shocks[fs.factor]]
        for fs in canonical.factor_shocks
        if new_shocks.get(fs.factor) != canonical_shocks[fs.factor]
    }

    new_entry = ShockAdjustment(
        kind=kind,
        prompt_text=prompt_text,
        timestamp=datetime.now(UTC),
        changed_factors=changed,
    )

    portfolio_pnl_model = PortfolioPnL(**pnl)
    regression_quality = _regression_quality_block(regression_stats, config)
    pnl_uncertainty = _pnl_uncertainty_block(
        regression_stats,
        canonical.portfolio_holdings,
        [rec.window_calendar_days for rec in (canonical.analog_event_returns or [])],
    )
    severity_ladder = _severity_ladder_block(
        portfolio_obj,
        betas,
        new_factor_shocks,
        canonical.factor_envelope,
        periphery_total=sum(portfolio_pnl_model.by_ticker_periphery.values()),
    )
    risk_diagnostics = generate_risk_diagnostics(
        factor_shocks=new_factor_shocks,
        envelope=_envelope_df_from_canonical(canonical),
        factor_returns_history=factor_history,
        portfolio_pnl=portfolio_pnl_model,
        portfolio_holdings=canonical.portfolio_holdings,
        periphery_shocks=canonical.periphery_shocks,
        regression_quality=regression_quality,
        analog_replay=canonical.analog_replay,
    )

    adjusted = canonical.model_copy(
        update={
            "factor_shocks": new_factor_shocks,
            "portfolio_pnl": portfolio_pnl_model,
            "risk_diagnostics": risk_diagnostics,
            # Freshly recomputed alongside the betas (free — rides the same tuple).
            "regression_quality": regression_quality,
            # Shock-independent; recomputed from the same vintage stats + the
            # canonical's analog windows, so it lands byte-identical.
            "pnl_uncertainty": pnl_uncertainty,
            # Shock-DEPENDENT (unlike the preserved analog_replay): the base and
            # the held low-evidence values move with the new shocks.
            "severity_ladder": severity_ladder,
            "adjustment_history": [*canonical.adjustment_history, new_entry],
        }
    )

    # Re-attach mark-to-market: in quantity mode the canonical carries the cached
    # quantity inputs, so re-mark at the canonical's (vintage-controlled) as-of date
    # to refresh NAV + marks on the adjusted result. Dollars stay client-side
    # (return_field × NAV); only the shocks/P&L changed.
    marked = _apply_mtm(
        adjusted,
        position_quantities=adjusted.position_quantities,
        reporting_currency=adjusted.reporting_currency,
    )
    # Re-attach the benchmark overlay reusing the already-fetched vintage-correct
    # factor and benchmark returns (avoids a duplicate 26-factor fetch on backdates).
    if adj_benchmark_failed:
        return marked
    return _benchmark_overlay(
        marked,
        benchmark_ticker,
        config=config,
        factor_returns=factor_returns,
        factor_history=factor_history,
        benchmark_returns=adj_benchmark_returns,
    )


def _envelope_df_from_canonical(canonical: ScenarioResult):
    """Reconstruct the envelope DataFrame from canonical.factor_envelope dict.

    Used by `propose_shock_edit` which expects the same DataFrame shape that
    `compute_envelope` returns.
    """
    if not canonical.factor_envelope:
        return pd.DataFrame(columns=["mean", "p10", "p90", "count"])
    return pd.DataFrame.from_dict(canonical.factor_envelope, orient="index")
