import { useLanguage } from "./i18n";
import type { SsePipelineStage } from "./types";

const STAGE_LABELS: Record<Exclude<SsePipelineStage, "done" | "error" | "cache_hit">, string> = {
  cache_check: "Checking cache",
  market: "Fetching market data",
  analogs: "Selecting historical analogs",
  envelope: "Computing analog envelope",
  narrative: "Grounding narrative in recent news",
  betas: "Estimating factor betas",
  attribution: "Computing attribution"
};

/** Human label for a pipeline stage; used by the stepper AND the App-level
 * aria-live announcer so screen readers hear the same text the stepper shows. */
export function stageLabel(stage: SsePipelineStage): string | null {
  return stage in STAGE_LABELS ? STAGE_LABELS[stage as keyof typeof STAGE_LABELS] : null;
}

const STAGE_ORDER: (keyof typeof STAGE_LABELS)[] = [
  "cache_check",
  "market",
  "analogs",
  "envelope",
  "narrative",
  "betas",
  "attribution"
];

export interface RunProgressProps {
  currentStage: SsePipelineStage | null;
  stageStatus: "start" | "done" | null;
  completedStages: Set<SsePipelineStage>;
  cacheHit: boolean;
  reconnecting?: boolean;
  onCancel?: () => void;
}

export function RunProgress({
  currentStage,
  stageStatus,
  completedStages,
  cacheHit,
  reconnecting,
  onCancel
}: RunProgressProps) {
  const { t } = useLanguage();
  if (cacheHit) {
    return (
      <div className="run-progress cache-hit">
        <span className="badge">{t("Cache hit")}</span>
        <p className="muted">{t("Loaded a previously computed result for this scenario.")}</p>
      </div>
    );
  }
  return (
    <div className="run-progress">
      <ol>
        {STAGE_ORDER.map((stage) => {
          const isActive = currentStage === stage && stageStatus === "start";
          const isDone = completedStages.has(stage);
          const className = isActive ? "active" : isDone ? "done" : "pending";
          return (
            <li key={stage} className={className} aria-current={isActive ? "step" : undefined}>
              <span className="dot" />
              <span className="label">{t(STAGE_LABELS[stage])}</span>
            </li>
          );
        })}
      </ol>
      {reconnecting ? (
        <p className="muted">
          {t("Connection interrupted — reconnecting to the live run…")}
        </p>
      ) : null}
      {onCancel ? (
        <div className="run-cancel-row">
          <button type="button" className="ghost-button" onClick={onCancel}>
            {t("Cancel run")}
          </button>
          <span className="muted">
            {t(
              "Cancelling stops this view; the server may still finish and warm the cache, so retrying can be instant."
            )}
          </span>
        </div>
      ) : null}
    </div>
  );
}
