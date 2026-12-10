"""Vertex AI Gemini wrapper for the scenario LLM calls.

Call 1 (`select_analogs`): structured output, no grounding; picks event_ids from the registry.
Call 2a (`_grounded_narrative`): free-form text, Google Search grounding, no schema.
Call 2b (`_extract_structured_shocks`): structured output, no grounding tools.

The split avoids the Gemini failure mode where `response_schema` is honored but the
Google Search tool is not invoked, producing valid JSON with no grounding metadata.
"""

from __future__ import annotations

import logging
import random
import threading
import time
from dataclasses import dataclass
from datetime import date
from typing import Any

import pandas as pd

from app.config import Config
from app.data.sample_portfolios import Portfolio
from app.factors.analogs import HistoricalEvent
from app.llm.grounding import extract_citations
from app.llm.prompts import (
    ANALOG_GROUNDED_NARRATIVE_PROMPT,
    ANALOG_SELECTION_PROMPT,
    DECOMPOSITION_PROMPT,
    GROUNDED_NARRATIVE_PROMPT,
    SHOCK_EDIT_PROMPT,
    SHOCK_EXTRACTION_PROMPT,
    format_analog_grounded_narrative_user_message,
    format_analog_selection_user_message,
    format_decomposition_user_message,
    format_grounded_narrative_user_message,
    format_shock_edit_user_message,
    format_shock_extraction_user_message,
)
from app.llm.schemas import (
    AnalogSelectionOutput,
    Citation,
    DecompositionOutput,
    ShockEditPatch,
    ShockProposalOutput,
)
from app.llm.validation import validate_shock_proposal

logger = logging.getLogger(__name__)

# Per-chunk / request timeout on Gemini streaming calls, in MILLISECONDS (the
# HttpOptions unit). With `generate_content_stream`, this bounds silence between
# chunks rather than total generation wall-clock, so long thinking-heavy calls
# stream cleanly while dead sockets still fail closed and retry.
GEMINI_CALL_TIMEOUT_MS = 120_000
_GEMINI_RETRY_DELAYS = (0.8, 2.0)
_TRANSIENT_HTTP_CODES = frozenset({408, 429, 500, 502, 503, 504})
_TRANSIENT_GRPC_STATUSES = frozenset(
    {"UNAVAILABLE", "DEADLINE_EXCEEDED", "INTERNAL", "RESOURCE_EXHAUSTED"}
)


def usage_tokens(response: object) -> tuple[int, int, int]:
    """`(tokens_in, tokens_out, thinking)` from a response's `usage_metadata`.

    `tokens_out` INCLUDES thinking: Google bills response and reasoning tokens at
    the same output rate, so the budget breaker must count both or it under-books
    real spend. `thinking` is returned separately for telemetry only — it is a
    component of `tokens_out`, never an addition to it.
    """
    meta = getattr(response, "usage_metadata", None)
    if meta is None:
        return 0, 0, 0
    tokens_in = int(getattr(meta, "prompt_token_count", 0) or 0)
    thinking = int(getattr(meta, "thoughts_token_count", 0) or 0)
    tokens_out = int(getattr(meta, "candidates_token_count", 0) or 0) + thinking
    return tokens_in, tokens_out, thinking


def call_shape(config: object) -> str:
    """Coarse call classifier for telemetry, read off the request config.

    Distinguishes the three kinds of call nami makes without threading a label
    through the chokepoint: `grounded` (Google Search), `structured` (response
    schema, no tools), `plain` (neither). Enough to attribute thinking-token spend
    per call site, which is what any thinking-level tuning has to be based on.
    """
    if getattr(config, "tools", None):
        return "grounded"
    if getattr(config, "response_schema", None) is not None:
        return "structured"
    return "plain"


class GeminiTransientError(RuntimeError):
    """Retryable upstream Gemini timeout or transport failure.

    Subclasses RuntimeError so existing callers catching RuntimeError keep
    working, while `adjust-shocks` can distinguish a Gemini timeout/connection
    glitch (503 `unavailable`) from a semantic `rerun_required` rejection (422).
    """


def _is_timeout_error(exc: Exception) -> bool:
    """True for request-timeout failures anywhere in the genai/httpx stack."""
    if isinstance(exc, TimeoutError):
        return True
    # The Vertex API reports a server-side generation deadline through the SDK's
    # generic ServerError, not an httpx timeout type. Treat HTTP 504 and its
    # canonical status as the same retryable timeout contract.
    if getattr(exc, "code", None) == 504 or getattr(exc, "status", None) == "DEADLINE_EXCEEDED":
        return True
    try:
        import httpx
    except ImportError:  # pragma: no cover — httpx ships with google-genai
        return False
    if isinstance(exc, httpx.TimeoutException):
        return True
    return "timeout" in type(exc).__name__.lower()


def _is_transient_gemini_error(exc: Exception) -> bool:
    """True for retryable Vertex transport drops, rate limits, and 5xx glitches."""
    if _is_timeout_error(exc):
        return True
    if isinstance(exc, (ConnectionError, OSError)):
        return True
    code = getattr(exc, "code", None)
    status = getattr(exc, "status", None)
    if code in _TRANSIENT_HTTP_CODES or status in _TRANSIENT_GRPC_STATUSES:
        return True
    try:
        import httpx
    except ImportError:  # pragma: no cover
        return False
    return isinstance(exc, httpx.TransportError)


@dataclass
class _AggregatedGroundingMetadata:
    grounding_chunks: list[Any]


@dataclass
class _AggregatedCandidate:
    grounding_metadata: _AggregatedGroundingMetadata | None


@dataclass
class _StreamedResponse:
    """Unified response aggregated from `generate_content_stream` chunks.

    Exposes the exact `.text`, `.usage_metadata`, and `.candidates[0].grounding_metadata`
    contract consumed by `GeminiClient`, `usage_tokens`, and `extract_citations`.
    """

    text: str | None
    usage_metadata: Any
    candidates: list[Any]


def _collect_stream(stream: Any) -> _StreamedResponse:
    """Drain a Vertex `generate_content_stream` iterator into one response object."""
    text_parts: list[str] = []
    usage_metadata: Any = None
    grounding_chunks: list[Any] = []
    seen_uris: set[tuple[str | None, str | None]] = set()

    for chunk in stream:
        chunk_text = getattr(chunk, "text", None)
        if isinstance(chunk_text, str):
            text_parts.append(chunk_text)
        chunk_usage = getattr(chunk, "usage_metadata", None)
        if chunk_usage is not None:
            usage_metadata = chunk_usage
        candidates = getattr(chunk, "candidates", None) or ()
        if candidates:
            gm = getattr(candidates[0], "grounding_metadata", None)
            gm_chunks = getattr(gm, "grounding_chunks", None) if gm is not None else None
            if gm_chunks:
                for gchunk in gm_chunks:
                    web = getattr(gchunk, "web", None)
                    key = (getattr(web, "uri", None), getattr(web, "title", None))
                    if key not in seen_uris:
                        seen_uris.add(key)
                        grounding_chunks.append(gchunk)

    joined_text = "".join(text_parts) if text_parts else None
    candidates_out = (
        [_AggregatedCandidate(_AggregatedGroundingMetadata(grounding_chunks))]
        if grounding_chunks
        else []
    )
    return _StreamedResponse(
        text=joined_text,
        usage_metadata=usage_metadata,
        candidates=candidates_out,
    )


_GENAI_CLIENTS_LOCK = threading.Lock()
_GENAI_CLIENTS: dict[tuple[str, str, int], Any] = {}


def _shared_genai_client(project: str, location: str, timeout_ms: int) -> tuple[Any, Any]:
    """Return a process-wide pooled `(genai.Client, types)` for Vertex AI.

    Previously `GeminiClient.__init__` imported `google.genai` (~2-6s cold) and
    constructed a fresh `genai.Client` (ADC + httpx pool) on EVERY request —
    even 100% cache hits that never invoke the model. Deferring and pooling here
    eliminates cold-hit stalls and reuses HTTP/2 keep-alive connections across
    paid calls.
    """
    from google import genai
    from google.genai import types as _types

    key = (project, location, timeout_ms)
    client = _GENAI_CLIENTS.get(key)
    if client is not None:
        return client, _types
    with _GENAI_CLIENTS_LOCK:
        client = _GENAI_CLIENTS.get(key)
        if client is None:
            retry_opts_cls = getattr(_types, "HttpRetryOptions", None)
            http_kwargs: dict[str, Any] = {"api_version": "v1", "timeout": timeout_ms}
            if retry_opts_cls is not None:
                http_kwargs["retry_options"] = retry_opts_cls(
                    attempts=3,
                    initial_delay=1.0,
                    max_delay=10.0,
                    http_status_codes=[408, 429, 500, 502, 503, 504],
                )
            client = genai.Client(
                vertexai=True,
                project=project,
                location=location,
                http_options=_types.HttpOptions(**http_kwargs),
            )
            _GENAI_CLIENTS[key] = client
        return client, _types


def _require_json_text(response: object, label: str) -> str:
    """Return non-empty JSON text from a structured Gemini response or raise RuntimeError."""
    text = getattr(response, "text", None)
    if not isinstance(text, str) or not text.strip():
        raise RuntimeError(f"Gemini returned an empty response during {label}; please retry.")
    return text


class GeminiClient:
    def __init__(self, config: Config) -> None:
        self._project = config.google_cloud_project
        self._location = config.vertex_ai_location
        self._model = config.vertex_model_id
        self._structured_thinking_level = config.structured_thinking_level
        self._selection_thinking_level = config.selection_thinking_level
        # Lazily populated on first model call (or `verify_ready()`), so cache
        # hits pay zero SDK import or ADC setup cost.
        self._client: Any = None
        self._types: Any = None
        self._structured_thinking: Any = None
        self._selection_thinking: Any = None
        self._thinking_initialized = False

    def _ensure_sdk(self) -> tuple[Any, Any]:
        """Ensure `_types` and thinking configs are initialized."""
        existing_client = getattr(self, "_client", None)
        existing_types = getattr(self, "_types", None)
        if existing_client is not None and existing_types is not None:
            pass
        elif not hasattr(self, "_project"):
            # Unit tests constructing via `__new__` with partial stub attributes.
            return existing_client, existing_types
        elif existing_types is None:
            client, _types = _shared_genai_client(
                self._project, self._location, GEMINI_CALL_TIMEOUT_MS
            )
            self._client = client
            self._types = _types
        elif existing_client is None:
            client, _ = _shared_genai_client(self._project, self._location, GEMINI_CALL_TIMEOUT_MS)
            self._client = client

        if not getattr(self, "_thinking_initialized", True):
            _types = self._types
            self._structured_thinking = (
                _types.ThinkingConfig(thinking_level=self._structured_thinking_level)
                if self._structured_thinking_level
                else None
            )
            self._selection_thinking = (
                _types.ThinkingConfig(thinking_level=self._selection_thinking_level)
                if self._selection_thinking_level
                else self._structured_thinking
            )
            self._thinking_initialized = True
        return getattr(self, "_client", None), getattr(self, "_types", None)

    def verify_ready(self) -> None:
        """Eagerly construct the pooled Vertex AI client (ADC + config check, no paid call)."""
        self._ensure_sdk()

    def _invoke_model(self, client: Any, *, contents: object, config: object) -> object:
        """Invoke Vertex AI using `generate_content_stream` when available.

        Streaming keeps bytes flowing across NATs/proxies during long thinking
        chains and turns the HTTP timeout into a per-chunk liveness window.
        Falls back to unary `generate_content` for legacy unit-test stubs.
        """
        stream_fn = getattr(client.models, "generate_content_stream", None)
        if callable(stream_fn):
            stream = stream_fn(model=self._model, contents=contents, config=config)
            return _collect_stream(stream)
        return client.models.generate_content(model=self._model, contents=contents, config=config)

    def _generate_content(self, *, contents: object, config: object) -> object:
        """Single chokepoint for every paid Gemini call.

        All 6 `generate_content` call sites route through here so a metered subclass
        (see `app/observability/metering.py`) can reserve budget, count tokens, and
        reconcile actual usage in ONE place — catching internal fan-out (retries,
        decomposition subset reruns) that an outer method wrapper would miss.

        Uses the Vertex streaming API (`generate_content_stream`) with bounded
        retries on transient transport/5xx/timeout errors, and maps exhausted
        transient failures to RuntimeError so the endpoint error ladders return
        coded 503 `unavailable` / SSE error events instead of bare 500s.
        """
        client, _ = self._ensure_sdk()
        max_attempts = 1 + len(_GEMINI_RETRY_DELAYS)
        for attempt in range(max_attempts):
            try:
                response = self._invoke_model(client, contents=contents, config=config)
                tokens_in, tokens_out, thinking = usage_tokens(response)
                # Thinking is the majority of output cost on a thinking-capable model
                # and is otherwise invisible (it is folded into tokens_out for billing).
                # Logging it per call shape is what makes a thinking-level decision
                # evidence-based rather than a guess.
                logger.info(
                    "gemini call shape=%s tokens_in=%d tokens_out=%d thinking=%d",
                    call_shape(config),
                    tokens_in,
                    tokens_out,
                    thinking,
                )
                return response
            except Exception as exc:
                is_transient = _is_transient_gemini_error(exc)
                if is_transient and attempt < len(_GEMINI_RETRY_DELAYS):
                    base_delay = _GEMINI_RETRY_DELAYS[attempt]
                    jitter = random.uniform(0.0, base_delay * 0.25)
                    logger.warning(
                        "Transient Gemini stream error (attempt %d/%d, %s): %s; retrying in %.2fs",
                        attempt + 1,
                        max_attempts,
                        type(exc).__name__,
                        exc,
                        base_delay + jitter,
                    )
                    time.sleep(base_delay + jitter)
                    continue
                if _is_timeout_error(exc):
                    raise GeminiTransientError(
                        "Gemini request timed out after "
                        f"{GEMINI_CALL_TIMEOUT_MS // 1000}s — the model call was cut off; retry."
                    ) from exc
                if is_transient:
                    raise GeminiTransientError(
                        f"Gemini service connection interrupted ({type(exc).__name__}); "
                        "please retry."
                    ) from exc
                raise
        raise AssertionError("unreachable")  # pragma: no cover

    def decompose(self, scenario_text: str, *, language: str = "en") -> DecompositionOutput:
        """Split a scenario into 2-4 self-contained sub-narratives. No grounding.

        Used by `compute_narrative_shapley` to enumerate 2^N subset evaluations for
        per-sub-narrative Shapley attribution.
        """
        _, _types = self._ensure_sdk()
        user_msg = format_decomposition_user_message(scenario_text, language=language)
        response = self._generate_content(
            contents=user_msg,
            config=_types.GenerateContentConfig(
                system_instruction=DECOMPOSITION_PROMPT,
                response_mime_type="application/json",
                response_schema=DecompositionOutput,
                thinking_config=self._structured_thinking,
            ),
        )
        return DecompositionOutput.model_validate_json(
            _require_json_text(response, "decomposition")
        )

    def select_analogs(
        self,
        scenario_text: str,
        event_summaries: list[dict],
        *,
        market_context: dict[str, Any] | None = None,
        language: str = "en",
    ) -> AnalogSelectionOutput:
        _, _types = self._ensure_sdk()
        user_msg = format_analog_selection_user_message(
            scenario_text,
            event_summaries,
            market_context=market_context,
            language=language,
        )
        response = self._generate_content(
            contents=user_msg,
            config=_types.GenerateContentConfig(
                system_instruction=ANALOG_SELECTION_PROMPT,
                response_mime_type="application/json",
                response_schema=AnalogSelectionOutput,
                thinking_config=self._selection_thinking,
            ),
        )
        return AnalogSelectionOutput.model_validate_json(
            _require_json_text(response, "analog selection")
        )

    def propose_shocks_with_retry(
        self,
        *,
        scenario_text: str,
        portfolio: Portfolio,
        factor_universe_descriptions: list[dict],
        envelope: pd.DataFrame,
        events_registry: dict[str, HistoricalEvent],
        max_retries: int = 1,
        analog_grounded: bool = False,
        as_of_date: date | None = None,
        selected_analog_events: list[dict] | None = None,
        per_event_returns: list[dict] | None = None,
        market_context: dict[str, Any] | None = None,
        language: str = "en",
    ) -> tuple[ShockProposalOutput, list[Citation]]:
        del events_registry  # currently unused; reserved for future cross-checks

        if analog_grounded:
            # Backdated path: no Google Search, narrative grounded in analog
            # events only. as_of_date + selected_analog_events are required.
            if as_of_date is None or selected_analog_events is None:
                raise ValueError(
                    "analog_grounded=True requires as_of_date and selected_analog_events"
                )
            narrative, citations = self._analog_grounded_narrative(
                scenario_text=scenario_text,
                as_of_date=as_of_date,
                selected_analog_events=selected_analog_events,
                envelope=envelope,
                factor_universe_descriptions=factor_universe_descriptions,
                portfolio=portfolio,
                market_context=market_context,
                language=language,
            )
        else:
            narrative, citations = self._grounded_narrative(
                scenario_text=scenario_text,
                envelope=envelope,
                factor_universe_descriptions=factor_universe_descriptions,
                portfolio=portfolio,
                market_context=market_context,
                language=language,
            )
            if not citations:
                raise RuntimeError(
                    "Grounded narrative call returned no citations. Gemini did not invoke "
                    "Google Search, so current-market stress context cannot be returned."
                )

        prior_errors: list[str] = []
        for attempt in range(max_retries + 1):
            shock_output = self._extract_structured_shocks(
                narrative=narrative,
                envelope=envelope,
                factor_universe_descriptions=factor_universe_descriptions,
                portfolio=portfolio,
                prior_errors=prior_errors if attempt > 0 else None,
                per_event_returns=per_event_returns,
                market_context=market_context,
                language=language,
            )
            shock_output = shock_output.model_copy(update={"narrative": narrative})

            errors = validate_shock_proposal(shock_output, envelope=envelope, portfolio=portfolio)
            if not errors:
                return shock_output, citations

            prior_errors = errors

        raise RuntimeError(
            f"Shock proposal failed validation after {max_retries + 1} attempts: {prior_errors}"
        )

    def _analog_grounded_narrative(
        self,
        *,
        scenario_text: str,
        as_of_date: date,
        selected_analog_events: list[dict],
        envelope: pd.DataFrame,
        factor_universe_descriptions: list[dict],
        portfolio: Portfolio,
        market_context: dict[str, Any] | None = None,
        language: str = "en",
    ) -> tuple[str, list[Citation]]:
        """Backdated narrative path: NO Google Search. Narrative is grounded
        in the selected analog events and the envelope only. Returns empty
        citations list — `analogs_selected` on the result is the audit trail.
        """
        _, _types = self._ensure_sdk()
        user_msg = format_analog_grounded_narrative_user_message(
            scenario_text=scenario_text,
            as_of_date=as_of_date,
            selected_analog_events=selected_analog_events,
            envelope=envelope,
            factor_universe_descriptions=factor_universe_descriptions,
            portfolio_holdings=portfolio.holdings,
            market_context=market_context,
            language=language,
        )
        response = self._generate_content(
            contents=user_msg,
            config=_types.GenerateContentConfig(
                system_instruction=ANALOG_GROUNDED_NARRATIVE_PROMPT,
                # NO tools= — Google Search must not be invoked for backdated runs.
            ),
        )
        return response.text or "", []

    def _grounded_narrative(
        self,
        *,
        scenario_text: str,
        envelope: pd.DataFrame,
        factor_universe_descriptions: list[dict],
        portfolio: Portfolio,
        market_context: dict[str, Any] | None = None,
        language: str = "en",
    ) -> tuple[str, list[Citation]]:
        """Call 2a: current-market narrative with Google Search grounding, no schema."""
        _, _types = self._ensure_sdk()
        user_msg = format_grounded_narrative_user_message(
            scenario_text=scenario_text,
            envelope=envelope,
            factor_universe_descriptions=factor_universe_descriptions,
            portfolio_holdings=portfolio.holdings,
            market_context=market_context,
            language=language,
        )
        response = self._generate_content(
            contents=user_msg,
            config=_types.GenerateContentConfig(
                system_instruction=GROUNDED_NARRATIVE_PROMPT,
                tools=[_types.Tool(google_search=_types.GoogleSearch())],
            ),
        )
        return response.text or "", extract_citations(response)

    def propose_shock_edit(
        self,
        *,
        prior_factor_shocks: list[dict],
        adjustment_text: str,
        envelope: pd.DataFrame,
        factor_universe_descriptions: list[dict],
        language: str = "en",
    ) -> ShockEditPatch:
        """Patch-only adjustment call: returns a ShockEditPatch, no Google Search.

        Caller is responsible for re-validating the patch against the canonical
        scenario's envelope and factor-name set (see `validate_factor_overrides`).
        """
        _, _types = self._ensure_sdk()
        user_msg = format_shock_edit_user_message(
            prior_factor_shocks=prior_factor_shocks,
            adjustment_text=adjustment_text,
            envelope=envelope,
            factor_universe_descriptions=factor_universe_descriptions,
            language=language,
        )
        response = self._generate_content(
            contents=user_msg,
            config=_types.GenerateContentConfig(
                system_instruction=SHOCK_EDIT_PROMPT,
                response_mime_type="application/json",
                response_schema=ShockEditPatch,
                thinking_config=self._structured_thinking,
            ),
        )
        return ShockEditPatch.model_validate_json(_require_json_text(response, "shock edit"))

    def _extract_structured_shocks(
        self,
        *,
        narrative: str,
        envelope: pd.DataFrame,
        factor_universe_descriptions: list[dict],
        portfolio: Portfolio,
        prior_errors: list[str] | None = None,
        per_event_returns: list[dict] | None = None,
        market_context: dict[str, Any] | None = None,
        language: str = "en",
    ) -> ShockProposalOutput:
        """Call 2b: schema-bound shock extraction from the grounded narrative, no tools."""
        _, _types = self._ensure_sdk()
        user_msg = format_shock_extraction_user_message(
            narrative=narrative,
            envelope=envelope,
            factor_universe_descriptions=factor_universe_descriptions,
            portfolio_holdings=portfolio.holdings,
            prior_errors=prior_errors,
            per_event_returns=per_event_returns,
            market_context=market_context,
            language=language,
        )
        response = self._generate_content(
            contents=user_msg,
            config=_types.GenerateContentConfig(
                system_instruction=SHOCK_EXTRACTION_PROMPT,
                response_mime_type="application/json",
                response_schema=ShockProposalOutput,
                thinking_config=self._structured_thinking,
            ),
        )
        return ShockProposalOutput.model_validate_json(
            _require_json_text(response, "shock extraction")
        )
