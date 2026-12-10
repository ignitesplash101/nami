"""Cloud Storage cache for both parquet (market data) and JSON (LLM scenario responses).

TTL is enforced on read via the blob's `updated` timestamp. Two instances are typically
constructed: one with prefix="market_data" for parquet, one with prefix="scenario_cache"
for JSON.
"""

from __future__ import annotations

import io
import json
import threading
from datetime import UTC, datetime, timedelta
from typing import Any, Protocol

import pandas as pd
from google.cloud import storage
from google.cloud.storage.retry import DEFAULT_RETRY

_REAL_STORAGE_CLIENT = storage.Client
_CLIENT_LOCK = threading.Lock()
_SHARED_CLIENT: storage.Client | None = None
_GCS_TIMEOUT_SECONDS = 15.0
_GCS_RETRY = DEFAULT_RETRY.with_deadline(20.0)


def shared_storage_client() -> storage.Client:
    """Return a process-wide pooled `storage.Client` in production.

    Constructing a fresh `storage.Client()` on every cache miss/hit repeats ADC
    discovery and builds a cold urllib3 connection pool (80-200ms per call).
    When tests monkeypatch `app.data.cache.storage.Client`, construct the fake
    directly so tests stay isolated from each other.
    """
    global _SHARED_CLIENT
    if storage.Client is not _REAL_STORAGE_CLIENT:
        return storage.Client()
    if _SHARED_CLIENT is not None:
        return _SHARED_CLIENT
    with _CLIENT_LOCK:
        if _SHARED_CLIENT is None:
            _SHARED_CLIENT = _REAL_STORAGE_CLIENT()
        return _SHARED_CLIENT


class CacheProtocol(Protocol):
    """Minimal contract used by `app.llm.scenario.run_scenario`.

    The orchestrator only needs JSON I/O; tests pass an in-memory fake matching this
    Protocol instead of constructing a real `storage.Client()`.
    """

    def get_json(self, key: str, ttl_hours: int = ...) -> dict[str, Any] | None: ...

    def put_json(self, key: str, data: dict[str, Any]) -> None: ...


class CloudStorageCache:
    def __init__(self, bucket_name: str, prefix: str = "market_data") -> None:
        self._is_real_client = storage.Client is _REAL_STORAGE_CLIENT
        self._client = shared_storage_client()
        self._bucket = self._client.bucket(bucket_name)
        self._prefix = prefix.strip("/")

    def _gcs_kwargs(self) -> dict[str, Any]:
        # Real GCS clients get bounded per-request timeouts + transient retries;
        # monkeypatched test doubles keep zero-kwarg calls.
        if not self._is_real_client:
            return {}
        return {"timeout": _GCS_TIMEOUT_SECONDS, "retry": _GCS_RETRY}

    def _path(self, key: str, ext: str = "parquet") -> str:
        return f"{self._prefix}/{key}.{ext}"

    def _read_with_ttl(self, path: str, ttl_hours: int) -> bytes | None:
        """Blob bytes if the object exists and is inside its TTL, else None.

        `get_blob` returns a METADATA-POPULATED blob (or None when absent) in a
        single round trip, where the previous `exists()` + `reload()` pair took
        two. Every cache read goes through here — scenario hits, each market
        parquet, the event matrix — so this removes a third of the network calls
        on the hot path for identical semantics: `blob.updated` is populated by
        `get_blob`, so the TTL comparison is unchanged.
        """
        kwargs = self._gcs_kwargs()
        blob = self._bucket.get_blob(path, **kwargs)
        if blob is None or blob.updated is None:
            return None
        if datetime.now(UTC) - blob.updated > timedelta(hours=ttl_hours):
            return None
        return blob.download_as_bytes(**kwargs)

    def get(self, key: str, ttl_hours: int = 24) -> pd.DataFrame | None:
        data = self._read_with_ttl(self._path(key, ext="parquet"), ttl_hours)
        if data is None:
            return None
        return pd.read_parquet(io.BytesIO(data))

    def put(self, key: str, df: pd.DataFrame) -> None:
        buf = io.BytesIO()
        df.to_parquet(buf, index=True)
        buf.seek(0)
        blob = self._bucket.blob(self._path(key, ext="parquet"))
        blob.upload_from_file(buf, content_type="application/octet-stream", **self._gcs_kwargs())

    def get_json(self, key: str, ttl_hours: int = 24 * 7) -> dict[str, Any] | None:
        data = self._read_with_ttl(self._path(key, ext="json"), ttl_hours)
        if data is None:
            return None
        return json.loads(data)

    def put_json(self, key: str, data: dict[str, Any]) -> None:
        blob = self._bucket.blob(self._path(key, ext="json"))
        blob.upload_from_string(
            json.dumps(data, sort_keys=True),
            content_type="application/json",
            **self._gcs_kwargs(),
        )

    def delete(self, key: str) -> None:
        for ext in ("parquet", "json"):
            blob = self._bucket.blob(self._path(key, ext=ext))
            if blob.exists(self._client):
                blob.delete()
