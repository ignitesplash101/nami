import type { ApiError, ApiErrorKind } from "./api";
import type { SupportedLanguage } from "./types";

// Presentation layer for ApiError: maps each error kind to user-facing copy and
// an optional call-to-action. Kept separate from the transport layer so it is
// unit-testable and importable by any component.

export type ErrorCta = "retry" | "unlock" | "rerun" | "reduce_size" | "wait_tomorrow" | null;

export interface ErrorPresentation {
  message: string;
  cta: ErrorCta;
  ctaLabel: string | null;
}

const PRESENTATIONS: Record<ApiErrorKind, (detail: string) => ErrorPresentation> = {
  rate_limited: (detail) => ({ message: detail, cta: "retry", ctaLabel: "Retry" }),
  budget_exhausted: () => ({
    message: "Daily LLM budget is exhausted. Runs resume tomorrow (00:00 UTC).",
    cta: "wait_tomorrow",
    ctaLabel: null
  }),
  run_cap: () => ({
    message: "Daily scenario run cap reached. Runs resume tomorrow (00:00 UTC).",
    cta: "wait_tomorrow",
    ctaLabel: null
  }),
  expired: () => ({
    message:
      "This scenario's server-side cache entry has expired. Re-run the scenario, then adjust again.",
    cta: "rerun",
    ctaLabel: "Re-run scenario"
  }),
  too_large: () => ({
    message:
      "This scenario is too large to save. Trim notes/tags, or save before running theme sensitivity.",
    cta: "reduce_size",
    ctaLabel: null
  }),
  validation: (detail) => ({ message: detail, cta: null, ctaLabel: null }),
  rerun_required: (detail) => ({
    message: `${detail} — this edit changes the scenario itself, so it needs a full re-run.`,
    cta: "rerun",
    ctaLabel: "Pre-fill re-run"
  }),
  marking_unavailable: () => ({
    message:
      "Live price/FX marks are unavailable, so the run failed closed rather than show " +
      "partial dollars. Retry shortly or switch the book to Weights.",
    cta: "retry",
    ctaLabel: "Retry"
  }),
  auth: (detail) => ({ message: detail, cta: null, ctaLabel: null }),
  forbidden: () => ({
    message: "This action requires admin mode — your session may have expired.",
    cta: "unlock",
    ctaLabel: "Unlock"
  }),
  network: (detail) => ({
    message:
      detail.startsWith("Connection dropped") ||
      detail.startsWith("Connection was interrupted while loading")
      ? detail
      : "Network error — check your connection and retry.",
    cta: "retry",
    ctaLabel: "Retry"
  }),
  timeout: (detail) => ({ message: detail, cta: "retry", ctaLabel: "Retry" }),
  cancelled: () => ({ message: "Run cancelled.", cta: null, ctaLabel: null }),
  unavailable: (detail) => ({
    message: /^\d{3}\s/.test(detail)
      ? "Service temporarily unavailable — retry shortly."
      : detail,
    cta: "retry",
    ctaLabel: "Retry"
  }),
  unknown: (detail) => ({ message: detail, cta: "retry", ctaLabel: "Retry" })
};

const PRESENTATIONS_JA: Record<ApiErrorKind, (detail: string) => ErrorPresentation> = {
  rate_limited: () => ({
    message: "リクエストが集中しています。少し時間をおいて再試行してください。",
    cta: "retry",
    ctaLabel: "再試行"
  }),
  budget_exhausted: () => ({
    message: "1日のLLM予算上限に達しました。翌日（00:00 UTC）に再開します。",
    cta: "wait_tomorrow",
    ctaLabel: null
  }),
  run_cap: () => ({
    message: "1日のシナリオ実行上限に達しました。翌日（00:00 UTC）に再開します。",
    cta: "wait_tomorrow",
    ctaLabel: null
  }),
  expired: () => ({
    message:
      "このシナリオのサーバーキャッシュ有効期限が切れました。シナリオを再実行してから再度調整してください。",
    cta: "rerun",
    ctaLabel: "シナリオを再実行"
  }),
  too_large: () => ({
    message:
      "保存データが大きすぎます。メモやタグを減らすか、テーマ感応度を実行する前に保存してください。",
    cta: "reduce_size",
    ctaLabel: null
  }),
  validation: (detail) => ({ message: detail, cta: null, ctaLabel: null }),
  rerun_required: (detail) => ({
    message: `${detail} — この編集はシナリオ本体を変更するため、新規の再実行が必要です。`,
    cta: "rerun",
    ctaLabel: "再実行フォームに入力"
  }),
  marking_unavailable: () => ({
    message:
      "最新の終値または為替レートを取得できないため安全側で中断しました。しばらく待ってから再試行するか、「ウェイト」モードに切り替えてください。",
    cta: "retry",
    ctaLabel: "再試行"
  }),
  auth: (detail) => ({ message: detail, cta: null, ctaLabel: null }),
  forbidden: () => ({
    message: "この操作には管理者モードが必要です（セッション期限切れの可能性があります）。",
    cta: "unlock",
    ctaLabel: "解除"
  }),
  network: (detail) => ({
    message: detail.startsWith("Connection dropped")
      ? "実行中に接続が途切れました。サーバー側で計算が完了してキャッシュに保存されている場合、再試行は即座に完了します。"
      : detail.startsWith("Connection was interrupted while loading")
        ? "読み込み中に接続が中断されました。回線復帰またはタブ復帰時に自動再接続します。"
        : "ネットワークエラーが発生しました。接続をご確認のうえ再試行してください。",
    cta: "retry",
    ctaLabel: "再試行"
  }),
  timeout: () => ({
    message:
      "応答がタイムアウトしました。サーバー側で処理が継続している可能性があるため、少し待って再試行してください。",
    cta: "retry",
    ctaLabel: "再試行"
  }),
  cancelled: () => ({ message: "実行をキャンセルしました。", cta: null, ctaLabel: null }),
  unavailable: (detail) => ({
    message: /^\d{3}\s/.test(detail)
      ? "サービスが一時的に利用できません。しばらくしてから再試行してください。"
      : detail,
    cta: "retry",
    ctaLabel: "再試行"
  }),
  unknown: (detail) => ({ message: detail, cta: "retry", ctaLabel: "再試行" })
};

export function presentApiError(
  error: ApiError,
  lang: SupportedLanguage = "en"
): ErrorPresentation {
  return (lang === "ja" ? PRESENTATIONS_JA : PRESENTATIONS)[error.kind](error.detail);
}
