"""HTTP middleware: per-request correlation id + structured access logging.

Also exposes `client_ip`, the single trusted-IP function shared by the rate
limiter and the durable auth lockout so a spoofed header can't reset either.
"""

from __future__ import annotations

import ipaddress
import logging
import time
from collections.abc import Awaitable, Callable

from fastapi import Request, Response
from starlette.types import ASGIApp, Message, Receive, Scope, Send

from app.observability.context import (
    current_usage_tags,
    hash_ip,
    ip_hash_var,
    new_request_id,
    request_id_var,
    start_usage_tags,
    tag_request,
)

_access_logger = logging.getLogger("nami.access")

REQUEST_ID_HEADER = "X-Request-ID"
_REQUEST_ID_HEADER_LOWER = b"x-request-id"
_XFF_HEADER_LOWER = b"x-forwarded-for"

# Set by the scheduled pre-warm job so its ~16 weekday runs can be told apart from
# real visitors. Without it the warm is indistinguishable from traffic and would
# dominate every usage metric. Purely a reporting label — it grants nothing.
SYNTHETIC_HEADER = "X-Nami-Synthetic"
_SYNTHETIC_HEADER_LOWER = b"x-nami-synthetic"


def _is_routable(ip: str) -> bool:
    try:
        addr = ipaddress.ip_address(ip)
    except ValueError:
        return False
    return not (addr.is_private or addr.is_loopback or addr.is_link_local)


def _client_ip_from_values(forwarded: str | None, peer_host: str | None) -> str:
    if forwarded:
        for hop in reversed([h.strip() for h in forwarded.split(",") if h.strip()]):
            if _is_routable(hop):
                return hop
    if peer_host:
        return peer_host
    return "unknown"


def client_ip(request: Request) -> str:
    """Best-effort trusted client IP.

    `X-Forwarded-For` is client-controllable, so we read the chain RIGHT-TO-LEFT
    and return the first publicly-routable address. On Cloud Run the real client
    address is appended by Google's front end (its own hops are private ranges),
    while any attacker-prepended fake IPs sit on the LEFT and are ignored. Falls
    back to the direct peer. The durable Firestore lockout + daily budget cap are
    the authoritative backstops; this per-IP key is a coarse first layer.
    """
    peer = request.client.host if request.client is not None else None
    return _client_ip_from_values(request.headers.get("X-Forwarded-For"), peer)


class RequestContextMiddleware:
    """Pure-ASGI correlation-id + structured access-logging middleware.

    Using pure ASGI instead of Starlette's `BaseHTTPMiddleware` avoids wrapping
    every static asset and SSE stream in an extra task-group stream copy AND
    defers the `nami.access` log until streaming bodies actually finish — so
    `/api/scenarios/run-stream` captures `cache_hit` set inside the worker.
    """

    def __init__(self, app: ASGIApp) -> None:
        self._app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self._app(scope, receive, send)
            return

        req_id_val: str | None = None
        xff_val: str | None = None
        synthetic_val: str | None = None
        for raw_key, raw_val in scope.get("headers") or ():
            lower = raw_key.lower()
            if lower == _REQUEST_ID_HEADER_LOWER and req_id_val is None:
                req_id_val = raw_val.decode("latin-1")
            elif lower == _XFF_HEADER_LOWER and xff_val is None:
                xff_val = raw_val.decode("latin-1")
            elif lower == _SYNTHETIC_HEADER_LOWER and synthetic_val is None:
                synthetic_val = raw_val.decode("latin-1")

        client = scope.get("client")
        peer_host = client[0] if client else None

        request_id = req_id_val or new_request_id()
        ip_hash = hash_ip(_client_ip_from_values(xff_val, peer_host))
        request_id_var.set(request_id)
        ip_hash_var.set(ip_hash)
        start_usage_tags()
        if synthetic_val:
            tag_request(synthetic=True)

        start = time.perf_counter()
        status_code = 500
        req_id_bytes = request_id.encode("latin-1")

        async def send_wrapper(message: Message) -> None:
            nonlocal status_code
            if message["type"] == "http.response.start":
                status_code = int(message["status"])
                headers = list(message.get("headers") or ())
                headers = [(k, v) for (k, v) in headers if k.lower() != _REQUEST_ID_HEADER_LOWER]
                headers.append((_REQUEST_ID_HEADER_LOWER, req_id_bytes))
                message = {**message, "headers": headers}
            await send(message)

        try:
            await self._app(scope, receive, send_wrapper)
        finally:
            latency_ms = round((time.perf_counter() - start) * 1000, 1)
            _access_logger.info(
                "request",
                extra={
                    "path": scope.get("path", ""),
                    "method": scope.get("method", ""),
                    "status": status_code,
                    "latency_ms": latency_ms,
                    "ip_hash": ip_hash,
                    # Handler-supplied dimensions (access mode, sample keys, cache hit).
                    # This is the ONLY place they are recorded — nothing is persisted.
                    **current_usage_tags(),
                },
            )


async def request_context_middleware(
    request: Request, call_next: Callable[[Request], Awaitable[Response]]
) -> Response:
    """Back-compat functional helper for direct middleware callers."""
    request_id = request.headers.get(REQUEST_ID_HEADER) or new_request_id()
    ip_hash = hash_ip(client_ip(request))
    request_id_var.set(request_id)
    ip_hash_var.set(ip_hash)
    start_usage_tags()
    if request.headers.get(SYNTHETIC_HEADER):
        tag_request(synthetic=True)

    start = time.perf_counter()
    response: Response | None = None
    try:
        response = await call_next(request)
        response.headers[REQUEST_ID_HEADER] = request_id
        return response
    finally:
        latency_ms = round((time.perf_counter() - start) * 1000, 1)
        _access_logger.info(
            "request",
            extra={
                "path": request.url.path,
                "method": request.method,
                "status": response.status_code if response is not None else 500,
                "latency_ms": latency_ms,
                "ip_hash": ip_hash,
                **current_usage_tags(),
            },
        )
