"""yfinance wrapper returning adjusted close prices at weekly or daily granularity.

Wraps `yf.download` with a process-wide `CloudStorageCache` parquet layer (TTL 24h)
so the same ticker × window combination round-trips through GCS instead of yfinance
on subsequent calls. The cache is best-effort — any cache failure (missing GCS
credentials, parquet schema mismatch, etc.) silently falls back to yfinance.
"""

from __future__ import annotations

import contextlib
import logging
import random
import threading
import time
from collections.abc import Iterable
from datetime import date, datetime

import pandas as pd
import yfinance as yf

from app.data.market_cache import (
    MARKET_CACHE_TTL_HOURS,
    MarketCacheProtocol,
    get_market_cache,
    market_cache_key,
)

logger = logging.getLogger(__name__)

# Per-request network timeout (seconds) for the yfinance HTTP fetch. Bounds the
# request so a stalled yfinance call cannot hang `run_scenario` /
# `adjust_scenario_shocks` / `compute_envelope` indefinitely — those wrap this
# helper in a ThreadPoolExecutor whose `with`-block shutdown(wait=True) would
# otherwise re-block on the hung worker. yfinance forwards `timeout=` to its
# requests session.
_YF_DOWNLOAD_TIMEOUT_SECONDS = 30
# Bound concurrent live yfinance downloads across the process: yfinance's
# internal multitasking pool shares a global semaphore and singleton session, so
# unbounded concurrent fan-outs (events replay + scenario + concurrent visitors)
# thrash cookies/crumbs and trigger Yahoo 429 rate limits.
_YF_DOWNLOAD_SEMAPHORE = threading.BoundedSemaphore(4)
_YF_RETRY_DELAYS = (0.6, 1.6)
_YF_TRANSIENT_MARKERS = (
    "timed out",
    "timeout",
    "curl:",
    "rate limit",
    "yfratelimiterror",
    "too many requests",
    "429",
    "connection",
    "reset by peer",
    "temporarily unavailable",
    "ssl",
    "500",
    "502",
    "503",
    "504",
)


def _is_transient_yf_error_text(message: object) -> bool:
    if not message:
        return False
    lower = str(message).lower()
    if "no price data found" in lower and "timed out" not in lower and "curl:" not in lower:
        return False
    return any(marker in lower for marker in _YF_TRANSIENT_MARKERS)


def _yf_shared_errors() -> dict[str, object]:
    try:
        import yfinance.shared as yf_shared

        errs = getattr(yf_shared, "_ERRORS", None)
        return dict(errs) if isinstance(errs, dict) else {}
    except Exception:  # noqa: BLE001
        return {}


def _extract_closes(raw: pd.DataFrame | None, sorted_tickers: list[str]) -> pd.DataFrame:
    if raw is None or raw.empty:
        return pd.DataFrame()
    if isinstance(raw.columns, pd.MultiIndex):
        closes = raw["Close"]
    else:
        closes = raw[["Close"]].rename(columns={"Close": sorted_tickers[0]})
    closes = closes.dropna(how="all").sort_index()
    # A ticker yfinance fails on (rate limit, transient outage) comes back as an
    # all-NaN COLUMN, which the row-wise dropna above keeps. Drop it so the
    # documented "failed tickers are dropped" contract holds and downstream
    # membership checks (estimate_betas_for_portfolio) fail loudly instead of
    # the regression seeing an n=0 series.
    closes = closes.dropna(axis=1, how="all")
    closes.columns.name = None
    return closes


def _download_once(
    sorted_tickers: list[str],
    *,
    start: date | datetime | str | None,
    end: date | datetime | str | None,
    interval: str,
    auto_adjust: bool,
) -> tuple[pd.DataFrame | None, dict[str, object]]:
    with _YF_DOWNLOAD_SEMAPHORE:
        try:
            raw = yf.download(
                tickers=sorted_tickers,
                start=start,
                end=end,
                interval=interval,
                auto_adjust=auto_adjust,
                progress=False,
                # Single-ticker fetches (benchmark, FX) avoid multitasking thread
                # spawn + 10ms polling overhead when run inline.
                threads=len(sorted_tickers) > 1,
                timeout=_YF_DOWNLOAD_TIMEOUT_SECONDS,
            )
            return raw, _yf_shared_errors()
        finally:
            _prune_multitasking_tasks()


def _prune_multitasking_tasks() -> None:
    """Reclaim completed Thread objects from yfinance's multitasking.config['TASKS'].

    multitasking 0.0.12 appends every threaded download to a global list and
    never clears it, leaking Thread references for the container lifetime.
    """
    with contextlib.suppress(Exception):
        import multitasking

        tasks = multitasking.config.get("TASKS")
        if isinstance(tasks, list) and len(tasks) > 32:
            tasks[:] = [t for t in tasks if getattr(t, "is_alive", lambda: False)()]


def _fetch_prices(
    tickers: Iterable[str],
    *,
    interval: str,
    start: date | datetime | str | None,
    end: date | datetime | str | None,
    lookback_periods: int | None,
    period_unit: str,
    auto_adjust: bool = True,
    cache: MarketCacheProtocol | None | str = "default",
) -> pd.DataFrame:
    """Shared implementation for fetch_weekly_prices and fetch_daily_prices.

    `period_unit` is the pandas Timedelta unit for `lookback_periods` ("W" or "D").
    `end` follows yfinance's convention: exclusive of the next bar. Callers needing
    inclusive-end semantics must add the appropriate offset before calling.

    `cache` defaults to the process-wide market cache singleton. Pass `cache=None`
    to bypass the cache layer entirely (unit tests; explicit fresh fetches). Pass
    an explicit `MarketCacheProtocol` instance to inject a fake.
    """
    tickers = list(tickers)
    if not tickers:
        raise ValueError("tickers must be a non-empty iterable")

    if lookback_periods is not None and start is None:
        if end is not None:
            anchor = pd.Timestamp(end).normalize()
        else:
            anchor = pd.Timestamp.now(tz="UTC").tz_localize(None).normalize()
        start = (anchor - pd.Timedelta(value=lookback_periods, unit=period_unit)).date()

    sorted_tickers = sorted(tickers)

    cache_instance: MarketCacheProtocol | None = (
        get_market_cache() if cache == "default" else cache  # type: ignore[assignment]
    )

    cache_key = market_cache_key(
        sorted_tickers, interval=interval, start=start, end=end, auto_adjust=auto_adjust
    )

    if cache_instance is not None:
        try:
            hit = cache_instance.get(cache_key, ttl_hours=MARKET_CACHE_TTL_HOURS)
        except Exception:  # noqa: BLE001 — cache read failure must not break a fetch
            hit = None
        if hit is not None and not hit.empty:
            return hit

    raw: pd.DataFrame | None = None
    shared_errors: dict[str, object] = {}
    for attempt in range(1 + len(_YF_RETRY_DELAYS)):
        try:
            raw, shared_errors = _download_once(
                sorted_tickers,
                start=start,
                end=end,
                interval=interval,
                auto_adjust=auto_adjust,
            )
        except Exception as exc:
            if attempt < len(_YF_RETRY_DELAYS) and (
                isinstance(exc, (ConnectionError, TimeoutError, OSError))
                or _is_transient_yf_error_text(exc)
            ):
                delay = _YF_RETRY_DELAYS[attempt] + random.uniform(0.0, 0.25)
                logger.warning(
                    "Transient yfinance download error (%s); retrying in %.2fs",
                    exc,
                    delay,
                )
                time.sleep(delay)
                continue
            raise
        if raw is not None and not raw.empty:
            break
        if attempt < len(_YF_RETRY_DELAYS) and any(
            _is_transient_yf_error_text(shared_errors.get(t)) for t in sorted_tickers
        ):
            delay = _YF_RETRY_DELAYS[attempt] + random.uniform(0.0, 0.25)
            logger.warning(
                "yfinance returned empty batch with transient errors; retrying in %.2fs",
                delay,
            )
            time.sleep(delay)
            continue
        break

    if raw is None or raw.empty:
        raise RuntimeError(f"yfinance returned no data for {sorted_tickers!r}")

    closes = _extract_closes(raw, sorted_tickers)

    # Partial-batch recovery: yfinance's internal curl_cffi timeout (~10s) or
    # Yahoo 429s frequently drop 1-2 tickers from a 26-ticker batch. Retry ONLY
    # tickers whose recorded error is transient (never wasting retries on
    # legitimate pre-launch ETF gaps), then merge before the cache-completeness
    # gate so healthy batches still land in GCS.
    pending = [
        t
        for t in sorted_tickers
        if t not in closes.columns and _is_transient_yf_error_text(shared_errors.get(t))
    ]
    for delay_base in _YF_RETRY_DELAYS:
        if not pending:
            break
        time.sleep(delay_base + random.uniform(0.0, 0.25))
        try:
            retry_raw, retry_errors = _download_once(
                pending,
                start=start,
                end=end,
                interval=interval,
                auto_adjust=auto_adjust,
            )
        except Exception:  # noqa: BLE001 — preserve already-fetched columns
            continue
        recovered = _extract_closes(retry_raw, pending)
        if not recovered.empty:
            closes = (
                recovered.copy() if closes.empty else closes.combine_first(recovered).sort_index()
            )
            closes = closes[[t for t in sorted_tickers if t in closes.columns]]
        shared_errors = retry_errors
        pending = [
            t
            for t in pending
            if t not in closes.columns and _is_transient_yf_error_text(shared_errors.get(t))
        ]

    if closes.empty:
        raise RuntimeError(f"yfinance returned no usable data for {sorted_tickers!r}")

    if cache_instance is not None and set(closes.columns) == set(sorted_tickers):
        # Cache COMPLETE batches only: writing a batch with a flaked ticker
        # would poison every run on this window for the 24h TTL. Cache write
        # failure must not break a fetch.
        with contextlib.suppress(Exception):
            cache_instance.put(cache_key, closes)

    return closes


def fetch_weekly_prices(
    tickers: Iterable[str],
    start: date | datetime | str | None = None,
    end: date | datetime | str | None = None,
    lookback_weeks: int | None = None,
    *,
    cache: MarketCacheProtocol | None | str = "default",
) -> pd.DataFrame:
    """Fetch weekly adjusted close prices.

    Returns a DataFrame indexed by Monday-anchored week-START dates (yfinance's
    `1wk` convention — NOT week-ending Fridays), one column per ticker.
    Tickers yfinance fails to return are silently dropped — check the column set
    against the input if completeness matters.
    """
    return _fetch_prices(
        tickers,
        interval="1wk",
        start=start,
        end=end,
        lookback_periods=lookback_weeks,
        period_unit="W",
        cache=cache,
    )


def fetch_daily_prices(
    tickers: Iterable[str],
    start: date | datetime | str | None = None,
    end: date | datetime | str | None = None,
    lookback_days: int | None = None,
    *,
    auto_adjust: bool = True,
    cache: MarketCacheProtocol | None | str = "default",
) -> pd.DataFrame:
    """Fetch daily close prices.

    Returns a DataFrame indexed by trading-day date, with one column per ticker.
    `end` is exclusive (yfinance convention) — pass end+1 day to include the
    end_date's closing bar. Tickers yfinance fails to return are silently dropped.

    `auto_adjust=True` (default) returns split/dividend-adjusted close for return
    modeling. Pass `auto_adjust=False` to get the RAW close — required for
    mark-to-market valuation of share quantities (shares × raw close = position
    market value); the cache keeps raw and adjusted in separate keyspaces.
    """
    return _fetch_prices(
        tickers,
        interval="1d",
        start=start,
        end=end,
        lookback_periods=lookback_days,
        period_unit="D",
        auto_adjust=auto_adjust,
        cache=cache,
    )


def compute_weekly_returns(prices: pd.DataFrame) -> pd.DataFrame:
    """Simple percent-change weekly returns. First row is dropped."""
    return prices.pct_change(fill_method=None).dropna(how="all")
