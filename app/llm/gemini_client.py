"""Vertex AI Gemini wrapper for the scenario LLM calls.

Call 1 (`select_analogs`): structured output, no grounding; picks event_ids from the registry.
Call 2a (`_grounded_narrative`): free-form text, Google Search grounding, no schema.
Call 2b (`_extract_structured_shocks`): structured output, no grounding tools.

The split avoids the Gemini failure mode where `response_schema` is honored but the
Google Search tool is not invoked, producing valid JSON with no grounding metadata.
"""

from __future__ import annotations

import logging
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

# Per-call bound on Gemini requests, in MILLISECONDS (the HttpOptions unit).
# Generous — grounded-narrative calls run 20-60s — but finite: an unbounded hung
# call used to stall the SSE stream until the client or Cloud Run severed it.
GEMINI_CALL_TIMEOUT_MS = 120_000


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


class GeminiClient:
    def __init__(self, config: Config) -> None:
        from google import genai
        from google.genai import types as _types

        self._types = _types
        self._client = genai.Client(
            vertexai=True,
            project=config.google_cloud_project,
            location=config.vertex_ai_location,
            http_options=_types.HttpOptions(api_version="v1", timeout=GEMINI_CALL_TIMEOUT_MS),
        )
        self._model = config.vertex_model_id
        # Applied to the SCHEMA-CONSTRAINED calls only (analog selection, shock
        # extraction, shock edit, decomposition) — never to the grounded narrative,
        # which is the one call whose job is actually synthesis. None means "leave
        # the server default alone", so an unset knob changes nothing.
        self._structured_thinking = (
            _types.ThinkingConfig(thinking_level=config.structured_thinking_level)
            if config.structured_thinking_level
            else None
        )
        # Analog selection can be capped independently of shock extraction: its
        # output is just 2-5 event ids. Falls back to the broader knob when unset,
        # so setting only STRUCTURED_THINKING_LEVEL still covers every schema call.
        self._selection_thinking = (
            _types.ThinkingConfig(thinking_level=config.selection_thinking_level)
            if config.selection_thinking_level
            else self._structured_thinking
        )

    def _generate_content(self, *, contents: object, config: object) -> object:
        """Single chokepoint for every paid Gemini call.

        All 6 `generate_content` call sites route through here so a metered subclass
        (see `app/observability/metering.py`) can reserve budget, count tokens, and
        reconcile actual usage in ONE place — catching internal fan-out (retries,
        decomposition subset reruns) that an outer method wrapper would miss.

        Timeouts re-raise as RuntimeError so the existing endpoint error ladders
        map them (SSE in-band error / coded 503 on /run / 422 rerun on adjust)
        instead of leaking an SDK exception as a bare 500.
        """
        try:
            response = self._client.models.generate_content(
                model=self._model, contents=contents, config=config
            )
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
            if _is_timeout_error(exc):
                raise RuntimeError(
                    "Gemini request timed out after "
                    f"{GEMINI_CALL_TIMEOUT_MS // 1000}s — the model call was cut off; retry."
                ) from exc
            raise

    def decompose(self, scenario_text: str, *, language: str = "en") -> DecompositionOutput:
        """Split a scenario into 2-4 self-contained sub-narratives. No grounding.

        Used by `compute_narrative_shapley` to enumerate 2^N subset evaluations for
        per-sub-narrative Shapley attribution.
        """
        user_msg = format_decomposition_user_message(scenario_text, language=language)
        response = self._generate_content(
            contents=user_msg,
            config=self._types.GenerateContentConfig(
                system_instruction=DECOMPOSITION_PROMPT,
                response_mime_type="application/json",
                response_schema=DecompositionOutput,
                thinking_config=self._structured_thinking,
            ),
        )
        return DecompositionOutput.model_validate_json(response.text)

    def select_analogs(
        self,
        scenario_text: str,
        event_summaries: list[dict],
        *,
        market_context: dict[str, Any] | None = None,
        language: str = "en",
    ) -> AnalogSelectionOutput:
        user_msg = format_analog_selection_user_message(
            scenario_text,
            event_summaries,
            market_context=market_context,
            language=language,
        )
        response = self._generate_content(
            contents=user_msg,
            config=self._types.GenerateContentConfig(
                system_instruction=ANALOG_SELECTION_PROMPT,
                response_mime_type="application/json",
                response_schema=AnalogSelectionOutput,
                thinking_config=self._selection_thinking,
            ),
        )
        return AnalogSelectionOutput.model_validate_json(response.text)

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
            config=self._types.GenerateContentConfig(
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
            config=self._types.GenerateContentConfig(
                system_instruction=GROUNDED_NARRATIVE_PROMPT,
                tools=[self._types.Tool(google_search=self._types.GoogleSearch())],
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
        user_msg = format_shock_edit_user_message(
            prior_factor_shocks=prior_factor_shocks,
            adjustment_text=adjustment_text,
            envelope=envelope,
            factor_universe_descriptions=factor_universe_descriptions,
            language=language,
        )
        response = self._generate_content(
            contents=user_msg,
            config=self._types.GenerateContentConfig(
                system_instruction=SHOCK_EDIT_PROMPT,
                response_mime_type="application/json",
                response_schema=ShockEditPatch,
                thinking_config=self._structured_thinking,
            ),
        )
        return ShockEditPatch.model_validate_json(response.text)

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
            config=self._types.GenerateContentConfig(
                system_instruction=SHOCK_EXTRACTION_PROMPT,
                response_mime_type="application/json",
                response_schema=ShockProposalOutput,
                thinking_config=self._structured_thinking,
            ),
        )
        return ShockProposalOutput.model_validate_json(response.text)
