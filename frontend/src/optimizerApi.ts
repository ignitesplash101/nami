/** Admin-only portfolio optimizer API client (SSE with JSON fallback).
 * Kept in a dedicated lazy-only module so it adds 0 bytes to the initial JS bundle. */
import { ApiError } from "./api";
import type { PortfolioOptimizePayload, PortfolioOptimizeResponse } from "./types";

const OPTIMIZE_IDLE_TIMEOUT_MS = 120_000;

export async function optimizePortfolioStream(
  payload: PortfolioOptimizePayload,
  onStage?: (stage: string, status: string) => void,
  signal?: AbortSignal
): Promise<PortfolioOptimizeResponse> {
  const controller = new AbortController();
  const onAbort = () => controller.abort();
  signal?.addEventListener("abort", onAbort, { once: true });

  let timer: ReturnType<typeof setTimeout> | null = null;
  let timedOut = false;
  const resetTimer = () => {
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, OPTIMIZE_IDLE_TIMEOUT_MS);
  };

  try {
    resetTimer();
    let response: Response;
    try {
      response = await fetch("/api/portfolios/optimize-stream", {
        method: "POST",
        credentials: "same-origin",
        headers: {
          "Content-Type": "application/json",
          Accept: "text/event-stream, application/json"
        },
        body: JSON.stringify(payload),
        signal: controller.signal
      });
    } catch (exc) {
      if (timedOut) {
        throw new ApiError({
          status: 504,
          detail: "Optimization stream timed out.",
          kind: "timeout"
        });
      }
      if (signal?.aborted) {
        const abortErr = new Error("Aborted");
        abortErr.name = "AbortError";
        throw abortErr;
      }
      throw ApiError.network(exc);
    }

    if (!response.ok) {
      throw await ApiError.fromResponse(response);
    }

    const contentType = response.headers.get("content-type") ?? "";
    if (!contentType.includes("text/event-stream") || !response.body) {
      return (await response.json()) as PortfolioOptimizeResponse;
    }

    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let result: PortfolioOptimizeResponse | null = null;

    const handleFrame = (rawFrame: string) => {
      const dataLines: string[] = [];
      for (const line of rawFrame.split("\n")) {
        if (line.startsWith("data:")) {
          dataLines.push(line.slice(5).trimStart());
        }
      }
      if (dataLines.length === 0) return;
      const parsed = JSON.parse(dataLines.join("\n")) as {
        stage?: string;
        status?: string;
        result?: PortfolioOptimizeResponse;
        message?: string;
        code?: string | null;
      };
      if (parsed.stage === "done" && parsed.result) {
        result = parsed.result;
      } else if (parsed.stage === "error") {
        throw new ApiError({
          status: 500,
          detail: parsed.message || "Portfolio optimization failed.",
          kind: parsed.code === "validation" ? "validation" : "unknown"
        });
      } else if (parsed.stage && parsed.status) {
        onStage?.(parsed.stage, parsed.status);
      }
    };

    try {
      while (true) {
        resetTimer();
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true }).replace(/\r\n/g, "\n");
        let sep = buffer.indexOf("\n\n");
        while (sep !== -1) {
          const frame = buffer.slice(0, sep);
          buffer = buffer.slice(sep + 2);
          handleFrame(frame);
          sep = buffer.indexOf("\n\n");
        }
      }
    } catch (exc) {
      if (exc instanceof ApiError) throw exc;
      if (timedOut) {
        throw new ApiError({
          status: 504,
          detail: "Optimization stream timed out.",
          kind: "timeout"
        });
      }
      if (signal?.aborted) {
        const abortErr = new Error("Aborted");
        abortErr.name = "AbortError";
        throw abortErr;
      }
      throw ApiError.network(exc);
    } finally {
      void reader.cancel().catch(() => undefined);
    }
    if (buffer.trim()) {
      handleFrame(buffer);
    }
    if (!result) {
      throw new ApiError({
        status: 502,
        detail: "Optimization stream ended before returning a result.",
        kind: "unavailable"
      });
    }
    return result;
  } finally {
    if (timer) clearTimeout(timer);
    signal?.removeEventListener("abort", onAbort);
  }
}
