"""Process-lifetime in-memory cache for universe-level fetches.

Sits on top of the Tier-1 GCS market-data cache. Within a single Cloud Run
instance, repeated scenarios reuse the cached return tuple without even hitting
GCS. Across instances or after a restart, the underlying GCS cache (24h TTL)
absorbs the cold-start cost.

Universe-level only — do NOT cache portfolio-keyed fetches here, since the Portfolio
dataclass + custom holdings would explode the cache key space and risk dataclass-hash
subtleties.

Degraded results are NOT memoized. `fetch_factor_returns_with_history` returns
`(raw, None)` when a transient market-data failure (e.g. a provider rate limit
at instance boot) leaves fewer than the required complete rows for the SHAP
background. Memoizing that tuple would silently downgrade every subsequent
scenario in the process to naive-only attribution until the instance recycles —
so a `(raw, None)` result is returned to the caller but never cached, and the
next call retries the fetch.

FastAPI integration note: this module exposes functions that can be called from a
`lifespan` startup hook to warm the cache before the first request.
"""

from __future__ import annotations

import contextlib
import functools
import hashlib
import logging
import threading
import time
from collections import OrderedDict
from collections.abc import Callable
from datetime import date
from typing import Any, Protocol

import pandas as pd

from app.data.cache import CloudStorageCache
from app.data.market import fetch_weekly_prices as _REAL_FETCH_WEEKLY_PRICES
from app.data.market_cache import MARKET_CACHE_VERSION
from app.factors.analogs import (
    HistoricalEvent,
    events_version,
    fetch_event_returns_matrix,
    load_events,
)
from app.factors.completion import shrunk_covariance
from app.factors.regime import fetch_regime_indicators
from app.factors.regression import fetch_factor_returns_with_history
from app.factors.universe import FACTORS, factor_universe_version
from app.utils.calendar import latest_market_date

logger = logging.getLogger(__name__)

_MAX_ENTRIES = 8  # covers distinct (lookback_weeks, market_date) pairs

EVENT_MATRIX_CACHE_PREFIX = "event_returns"
EVENT_MATRIX_CACHE_TTL_HOURS = 24 * 30
EVENT_MATRIX_CACHE_VERSION = "v1"

_lock = threading.Lock()
_cache: dict[tuple[int, date], tuple[pd.DataFrame, pd.DataFrame]] = {}
# Single-flight guard: held across the WHOLE fetch so a request racing the
# background startup warm (or another request) waits for the in-flight fan-out
# and reuses its result instead of launching a duplicate ~26-ticker download —
# concurrent duplicates contend on provider rate limits and made the racing
# request SLOWER than no warm at all (observed live: 150s events-replay).
_fetch_lock = threading.Lock()

_events_lock = threading.Lock()
_events_matrix_cache: dict[str, pd.DataFrame] = {}
_events_fetch_lock = threading.Lock()

# Date-keyed in-process cache for Ledoit-Wolf shrunk factor covariance.
_cov_lock = threading.Lock()
_cov_cache: dict[tuple[int, date], tuple[pd.DataFrame, float]] = {}

# Date-keyed in-process cache for live regime indicators (^VIX, ^VIX3M, ^TNX).
_regime_lock = threading.Lock()
_regime_fetch_lock = threading.Lock()
_regime_cache: dict[tuple[int, date], pd.DataFrame] = {}

# Date-keyed in-process cache for free T-1 display FX rates (e.g. USD/JPY).
_fx_display_lock = threading.Lock()
_fx_display_fetch_lock = threading.Lock()
_fx_display_cache: dict[date, dict[str, Any]] = {}

# Date-keyed in-process cache for live benchmark betas (eliminates GCS + ridge
# on every scenario cache hit for sample & repeat benchmarks).
_bench_lock = threading.Lock()
_bench_betas_cache: OrderedDict[tuple[str, date, int, float], pd.DataFrame] = OrderedDict()
_MAX_BENCH_ENTRIES = 32

# Hot in-process LRU+TTL cache in front of GCS scenario_cache (canonical return-
# space payloads only). Repeat hits on the same Cloud Run instance drop from
# ~150-300ms (2 GCS RTTs) to <1ms.
_hot_scenario_lock = threading.Lock()
_hot_scenario_cache: OrderedDict[str, tuple[float, dict[str, Any]]] = OrderedDict()
_HOT_SCENARIO_MAX = 128
_HOT_SCENARIO_TTL_SECONDS = 1800.0  # 30 minutes


class EventMatrixCacheProtocol(Protocol):
    """Parquet cache surface used by the persistent full event matrix."""

    def get(self, key: str, ttl_hours: int = ...) -> pd.DataFrame | None: ...

    def put(self, key: str, df: pd.DataFrame) -> None: ...


@functools.lru_cache(maxsize=1)
def get_event_matrix_cache() -> EventMatrixCacheProtocol | None:
    """Lazy persistent cache; local/test environments without config use none."""
    try:
        from app.config import load_config

        config = load_config()
    except Exception:  # noqa: BLE001 — missing local config is expected
        return None
    if not config.gcs_bucket:
        return None
    try:
        return CloudStorageCache(config.gcs_bucket, prefix=EVENT_MATRIX_CACHE_PREFIX)
    except Exception:  # noqa: BLE001 — missing local ADC is expected
        return None


def event_matrix_cache_key() -> str:
    """Version-keyed identity for the complete registry × factor matrix."""
    payload = "|".join(
        (
            EVENT_MATRIX_CACHE_VERSION,
            events_version(),
            factor_universe_version(),
            MARKET_CACHE_VERSION,
        )
    )
    digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()[:32]
    return f"full_{digest}"


def _healthy_event_matrix(matrix: pd.DataFrame, event_ids: list[str]) -> bool:
    """Structural gate: reject shape drift, missing events, or an all-NaN row.

    Deliberately tolerant of NaN holes — a factor ETF that did not exist during an
    event window legitimately has no return. Distinguishing those from provider
    failures needs the whole registry, so that check lives in
    `_transient_hole_events` and gates CACHING only (see `_cacheable_event_matrix`).
    """
    return (
        isinstance(matrix, pd.DataFrame)
        and list(matrix.index) == event_ids
        and list(matrix.columns) == list(FACTORS)
        and not matrix.index.has_duplicates
        and not matrix.columns.has_duplicates
        and not matrix.isna().all(axis=1).any()
    )


def _transient_hole_events(
    matrix: pd.DataFrame,
    registry: dict[str, HistoricalEvent],
) -> list[str]:
    """Event ids whose NaNs cannot be explained by a factor pre-dating its ETF.

    An ETF that traded during one window still trades in every LATER one, so a NaN
    appearing after a factor's first observation is provably a provider failure
    (rate limit, outage) rather than a pre-launch gap — `app/data/market.py` drops
    tickers it fails to fetch, making the two indistinguishable cell-by-cell but
    trivially separable across a chronologically ordered registry.

    This matters because the full matrix is persisted for 30 days AND (since the
    selected-event path started reusing it) grounds the LLM's shock proposal: one
    flaked window would otherwise thin `count` and shift `p10`/`p90` for a month.

    Known residual: a flake on the EARLIEST window covering a factor is
    indistinguishable from pre-launch and is accepted. Closing that needs true
    per-ETF inception dates; monotonicity needs no external data and cannot be wrong.
    """
    if any(event_id not in registry for event_id in matrix.index):
        return list(matrix.index)
    chronological = sorted(matrix.index, key=lambda event_id: registry[event_id].start_date)
    observed = matrix.loc[chronological].notna()
    # True from each factor's first observation onward (inclusive).
    live = observed.cumsum(axis=0) > 0
    holes = live & ~observed
    return [event_id for event_id in chronological if bool(holes.loc[event_id].any())]


def _cacheable_event_matrix(
    matrix: pd.DataFrame,
    registry: dict[str, HistoricalEvent],
) -> bool:
    """Full-registry gate: structurally healthy AND free of transient NaN holes.

    Structure is checked FIRST — `_transient_hole_events` indexes by event id and
    assumes a well-formed frame.
    """
    return _healthy_event_matrix(matrix, list(registry)) and not _transient_hole_events(
        matrix, registry
    )


def _require_healthy_event_matrix(
    matrix: pd.DataFrame,
    event_ids: list[str],
) -> None:
    if not _healthy_event_matrix(matrix, event_ids):
        raise RuntimeError("Fetched event-return matrix is incomplete or malformed")


def _remember_event_matrix(key: str, matrix: pd.DataFrame) -> None:
    with _events_lock:
        _events_matrix_cache.clear()
        _events_matrix_cache[key] = matrix


def _read_persistent_event_matrix(
    key: str,
    registry: dict[str, HistoricalEvent],
) -> pd.DataFrame | None:
    cache = get_event_matrix_cache()
    if cache is None:
        return None
    try:
        matrix = cache.get(key, ttl_hours=EVENT_MATRIX_CACHE_TTL_HOURS)
    except Exception:  # noqa: BLE001 — persistence is a best-effort speed layer
        return None
    # Re-gate on read, not just on write: a blob poisoned by an earlier release (or
    # by a fetch that flaked before this check existed) would otherwise keep serving
    # for the rest of its 30-day TTL. Rejecting it here re-fetches and self-heals.
    if matrix is None or not _cacheable_event_matrix(matrix, registry):
        return None
    _remember_event_matrix(key, matrix)
    return matrix


def get_cached_event_returns_matrix() -> pd.DataFrame | None:
    """Return the complete matrix only when already process- or GCS-cached.

    This never starts the expensive full-registry fetch. Scenario runs use it
    before falling back to their 2–5 selected events, so a normal cold run never
    waits for background population of all historical windows.
    """
    key = event_matrix_cache_key()
    with _events_lock:
        hit = _events_matrix_cache.get(key)
    if hit is not None:
        return hit
    return _read_persistent_event_matrix(key, load_events())


def get_selected_event_returns_matrix(
    event_ids: list[str],
    *,
    registry: dict[str, HistoricalEvent] | None = None,
) -> pd.DataFrame:
    """Reuse the complete cache when present; otherwise fetch selected events only.

    `registry` narrows the admissible events — backdated runs pass an as-of-filtered
    registry, and an id outside it is a look-ahead leak. The check is applied on BOTH
    paths: the miss path gets it from `fetch_event_returns_matrix`, the hit path
    needs it here, because serving out of the full-registry cache would otherwise
    bypass the only enforcement point whenever the warm matrix happens to be present.

    Deliberately NOT single-flight, unlike every other getter here: the sibling
    fetch lock is held across the ~31-event full-registry fan-out, so sharing it
    would make a cold scenario run wait on background warming — exactly what
    `get_cached_event_returns_matrix` exists to avoid. Concurrent duplicate
    selections are deduplicated a layer down by the 24h GCS market cache instead.

    Raises:
        ValueError: empty or duplicate `event_ids`.
        KeyError: an id outside `registry`.
        RuntimeError: the fetched matrix is structurally unusable (transient
            provider failure) — surfaces as a coded 503.
    """
    if not event_ids:
        raise ValueError("event_ids must be non-empty")
    duplicates = {event_id for event_id in event_ids if event_ids.count(event_id) > 1}
    if duplicates:
        raise ValueError(f"duplicate event_ids: {sorted(duplicates)}")
    if registry is not None:
        unknown = [event_id for event_id in event_ids if event_id not in registry]
        if unknown:
            raise KeyError(f"unknown event_ids: {unknown}")
    full = get_cached_event_returns_matrix()
    if full is not None and all(event_id in full.index for event_id in event_ids):
        return full.loc[event_ids].copy()
    matrix = fetch_event_returns_matrix(event_ids, registry=registry)
    _require_healthy_event_matrix(matrix, event_ids)
    return matrix


def get_event_returns_matrix() -> pd.DataFrame:
    """Process-cached events × factors matrix for the FULL registry.

    Historical event windows never change, so the matrix is deterministic per
    `events_version` (the registry content hash) modulo provider data revisions
    — safe to hold for the process lifetime. This matters operationally: deep
    -vintage windows contain pre-launch ETFs, making those batches uncacheable
    in the GCS market cache (complete batches only), so an uncached full-registry
    fetch re-fires ~20+ live provider downloads every time. Same degraded-result
    rule as the factor cache, at two strengths: a row that is ENTIRELY NaN means
    the provider returned nothing for that event (transient failure, e.g. a rate
    limit) and the matrix is REJECTED outright; a matrix carrying transient NaN
    holes (a factor absent from a window later than one it already traded in — see
    `_transient_hole_events`) is returned to the caller but never memoized, so the
    next call retries instead of baking a provider outage into the 30-day parquet.
    Only genuine pre-launch gaps cache. Fetches are single-flight (see
    `_fetch_lock` note); a degraded fetch releases the lock and the next caller
    retries serially.
    """
    key = event_matrix_cache_key()
    registry = load_events()
    event_ids = list(registry)
    with _events_lock:
        hit = _events_matrix_cache.get(key)
    if hit is not None:
        return hit

    with _events_fetch_lock:
        with _events_lock:
            hit = _events_matrix_cache.get(key)
        if hit is not None:
            return hit
        persistent = _read_persistent_event_matrix(key, registry)
        if persistent is not None:
            return persistent

        matrix = fetch_event_returns_matrix(event_ids, registry=registry)
        _require_healthy_event_matrix(matrix, event_ids)
        holes = _transient_hole_events(matrix, registry)
        if holes:
            logger.warning(
                "Event-return matrix has transient provider gaps for %s — serving uncached",
                ", ".join(holes),
            )
            return matrix
        _remember_event_matrix(key, matrix)
        cache = get_event_matrix_cache()
        if cache is not None:
            with contextlib.suppress(Exception):
                cache.put(key, matrix)
        return matrix


def get_factor_returns_with_history(
    lookback_weeks: int = 156,
) -> tuple[pd.DataFrame, pd.DataFrame | None]:
    """Cached `fetch_factor_returns_with_history` — see that function for semantics.

    Keyed on `(lookback_weeks, latest_market_date())` so a long-lived container
    crossing the 16:00 ET market rollover automatically refreshes instead of
    serving stale factor returns against fresh portfolio prices. Callers needing
    an explicit backdated `end` should bypass this cache and call
    `fetch_factor_returns_with_history` directly. A degraded `(raw, None)` result
    (SHAP background unavailable) is passed through but never memoized, so a
    healthy later fetch can repopulate it. Fetches are single-flight.
    """
    cache_key = (lookback_weeks, latest_market_date())
    with _lock:
        hit = _cache.get(cache_key)
    if hit is not None:
        return hit

    with _fetch_lock:
        with _lock:
            hit = _cache.get(cache_key)
        if hit is not None:
            return hit
        result = fetch_factor_returns_with_history(lookback_weeks=lookback_weeks)
        if result[1] is not None:
            with _lock:
                # Prune prior market-date entries for this lookback so stale days
                # don't linger in memory.
                stale_keys = [k for k in _cache if k[0] == lookback_weeks and k != cache_key]
                for stale in stale_keys:
                    del _cache[stale]
                if cache_key not in _cache and len(_cache) >= _MAX_ENTRIES:
                    _cache.pop(next(iter(_cache)))
                _cache[cache_key] = result
        return result


def get_factor_covariance(lookback_weeks: int = 156) -> tuple[pd.DataFrame, float]:
    """Return date-keyed `(shrunk_cov, delta)` for the factor universe."""
    market_day = latest_market_date()
    key = (lookback_weeks, market_day)
    with _cov_lock:
        hit = _cov_cache.get(key)
        if hit is not None:
            return hit
    factor_returns, _history = get_factor_returns_with_history(lookback_weeks=lookback_weeks)
    cov, delta = shrunk_covariance(factor_returns)
    with _cov_lock:
        if len(_cov_cache) >= _MAX_ENTRIES:
            _cov_cache.pop(next(iter(_cov_cache)))
        _cov_cache[key] = (cov, delta)
    return cov, delta


def get_regime_indicators(
    *,
    lookback_weeks: int = 52,
    fetch_fn: Callable[..., pd.DataFrame] | None = None,
) -> pd.DataFrame | None:
    """Date-keyed in-process cache for live regime indicators (^VIX, ^VIX3M, ^TNX).

    When callers inject a custom/monkeypatched `fetch_fn` (unit tests), bypasses
    the memo and delegates directly so test stubs stay observable.
    """
    effective_fn = _REAL_FETCH_WEEKLY_PRICES if fetch_fn is None else fetch_fn
    if effective_fn is not _REAL_FETCH_WEEKLY_PRICES:
        return fetch_regime_indicators(
            end=None, lookback_weeks=lookback_weeks, fetch_fn=effective_fn
        )

    cache_key = (lookback_weeks, latest_market_date())
    with _regime_lock:
        hit = _regime_cache.get(cache_key)
    if hit is not None:
        return hit

    with _regime_fetch_lock:
        with _regime_lock:
            hit = _regime_cache.get(cache_key)
        if hit is not None:
            return hit
        prices = fetch_regime_indicators(
            end=None, lookback_weeks=lookback_weeks, fetch_fn=_REAL_FETCH_WEEKLY_PRICES
        )
        if prices is not None and not prices.empty:
            with _regime_lock:
                _regime_cache.clear()
                _regime_cache[cache_key] = prices
        return prices


DISPLAY_FX_CURRENCIES: tuple[str, ...] = ("JPY", "EUR", "GBP")
_DISPLAY_FX_SOURCE = "yfinance (USDJPY=X, EURUSD=X, GBPUSD=X)"


def get_display_fx_rates(
    *,
    as_of: date | None = None,
    fetch_fn: Callable[..., dict[str, tuple[float, date]]] | None = None,
) -> dict[str, Any]:
    """Return cached free T-1 display FX rates (USD base, units per 1 USD).

    Uses `app.data.marking.fetch_fx_to_usd` for JPY, EUR, and GBP backed by free
    yfinance FX pairs + the 24h GCS market cache. Fails closed per currency (and
    with empty `rates` on full outage) without memoizing degraded empty results.
    """
    from app.data.marking import fetch_fx_to_usd as real_fetch_fx

    target_day = as_of or latest_market_date()
    effective_fn = real_fetch_fx if fetch_fn is None else fetch_fn
    if effective_fn is not real_fetch_fx:
        return _build_display_fx_payload(target_day, effective_fn)

    with _fx_display_lock:
        hit = _fx_display_cache.get(target_day)
    if hit is not None:
        return hit

    with _fx_display_fetch_lock:
        with _fx_display_lock:
            hit = _fx_display_cache.get(target_day)
        if hit is not None:
            return hit
        payload = _build_display_fx_payload(target_day, real_fetch_fx)
        if payload["rates"]:
            with _fx_display_lock:
                _fx_display_cache.clear()
                _fx_display_cache[target_day] = payload
        return payload


def _build_display_fx_payload(
    target_day: date,
    fetch_fn: Callable[..., dict[str, tuple[float, date]]],
) -> dict[str, Any]:
    rates: dict[str, float] = {}
    as_of_map: dict[str, str] = {}
    try:
        fx = fetch_fn(set(DISPLAY_FX_CURRENCIES), as_of=target_day)
    except Exception as batch_exc:  # noqa: BLE001 — degrade to per-currency probe
        fx = {}
        for ccy in DISPLAY_FX_CURRENCIES:
            try:
                single = fetch_fn({ccy}, as_of=target_day)
                if ccy in single:
                    fx[ccy] = single[ccy]
            except Exception:  # noqa: BLE001 — fail closed for unavailable pair
                continue
        if not fx:
            logger.warning(
                "Display FX rate fetch unavailable for %s: %s",
                target_day.isoformat(),
                batch_exc,
            )

    for ccy in DISPLAY_FX_CURRENCIES:
        entry = fx.get(ccy)
        if entry is not None and entry[0] > 0:
            usd_per_unit, fx_date = entry
            rates[ccy] = round(1.0 / float(usd_per_unit), 4)
            as_of_map[ccy] = fx_date.isoformat()

    return {
        "base": "USD",
        "rates": rates,
        "as_of": as_of_map,
        "source": _DISPLAY_FX_SOURCE,
    }


def get_cached_benchmark_betas(
    benchmark_ticker: str,
    *,
    market_date: date,
    lookback_weeks: int,
    alpha: float,
) -> pd.DataFrame | None:
    key = (benchmark_ticker.upper(), market_date, lookback_weeks, float(alpha))
    with _bench_lock:
        hit = _bench_betas_cache.get(key)
        if hit is not None:
            _bench_betas_cache.move_to_end(key)
        return hit


def remember_benchmark_betas(
    benchmark_ticker: str,
    *,
    market_date: date,
    lookback_weeks: int,
    alpha: float,
    betas: pd.DataFrame,
) -> None:
    key = (benchmark_ticker.upper(), market_date, lookback_weeks, float(alpha))
    with _bench_lock:
        _bench_betas_cache[key] = betas
        _bench_betas_cache.move_to_end(key)
        while len(_bench_betas_cache) > _MAX_BENCH_ENTRIES:
            _bench_betas_cache.popitem(last=False)


def get_hot_scenario(key: str) -> dict[str, Any] | None:
    now = time.monotonic()
    with _hot_scenario_lock:
        entry = _hot_scenario_cache.get(key)
        if entry is None:
            return None
        expires_at, payload = entry
        if now >= expires_at:
            del _hot_scenario_cache[key]
            return None
        _hot_scenario_cache.move_to_end(key)
        return payload


def put_hot_scenario(key: str, payload: dict[str, Any]) -> None:
    expires_at = time.monotonic() + _HOT_SCENARIO_TTL_SECONDS
    with _hot_scenario_lock:
        _hot_scenario_cache[key] = (expires_at, payload)
        _hot_scenario_cache.move_to_end(key)
        while len(_hot_scenario_cache) > _HOT_SCENARIO_MAX:
            _hot_scenario_cache.popitem(last=False)


def warm(lookback_weeks: int | None = None) -> None:
    """Optional startup hook — pre-populate the cache before the first scenario.

    `lookback_weeks` MUST match what requests ask for or the warm populates a key
    nothing reads. Requests pass `config.beta_lookback_weeks`
    (`app/llm/scenario.py`), so `None` resolves from config rather than assuming
    the 156 default — the two coincide only while `BETA_LOOKBACK_WEEKS` is unset,
    and setting it would otherwise turn this into a silent ~2-minute no-op.

    FastAPI lifespan example:

        @asynccontextmanager
        async def lifespan(app):
            warm()
            yield
    """
    # Warming must never break startup.
    with contextlib.suppress(Exception):
        if lookback_weeks is None:
            from app.config import load_config

            lookback_weeks = load_config().beta_lookback_weeks
        get_factor_returns_with_history(lookback_weeks=lookback_weeks)


def clear() -> None:
    """Test helper — drop the in-process caches."""
    with _lock:
        _cache.clear()
    with _cov_lock:
        _cov_cache.clear()
    with _events_lock:
        _events_matrix_cache.clear()
    with _regime_lock:
        _regime_cache.clear()
    with _fx_display_lock:
        _fx_display_cache.clear()
    with _bench_lock:
        _bench_betas_cache.clear()
    with _hot_scenario_lock:
        _hot_scenario_cache.clear()
