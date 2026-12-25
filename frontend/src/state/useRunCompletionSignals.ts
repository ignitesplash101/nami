import { useEffect, useRef } from "react";
import type { ToastInput } from "../toast";

export interface RunCompletionSignals {
  /** Run-completion counter from useRunController. It bumps ONLY on a
   * successfully completed run — never on failures, cancellations, adjustments,
   * or decompositions — so every bump here is a fresh result worth surfacing.
   * (No extra success tracking is needed: the serial already guarantees it.) */
  runSerial: number;
  isScenarioArea: boolean;
  /** Pre-formatted headline P&L for the completion toast message. */
  headlinePnl: string;
  t: (english: string) => string;
  pushToast: (toast: ToastInput) => void;
  goToScenarioArea: () => void;
  scrollToResults: () => void;
}

/** Surfaces a completed run so it is never a silent no-op:
 *  - in the Scenario area → scroll the fresh results into view;
 *  - elsewhere → a VISUAL-ONLY completion toast (App owns the single polite
 *    live region for run lifecycle, so the toast must not re-announce it) plus a
 *    scroll deferred until the user returns to the Scenario area.
 *
 * The refs make each runSerial idempotent: React re-renders / dependency churn
 * must not replay a toast or a scroll. */
export function useRunCompletionSignals({
  runSerial,
  isScenarioArea,
  headlinePnl,
  t,
  pushToast,
  goToScenarioArea,
  scrollToResults
}: RunCompletionSignals): void {
  const lastHandledRunSerialRef = useRef(0);
  const pendingScrollSerialRef = useRef<number | null>(null);
  // Latest-props ref so the effects trigger strictly on runSerial /
  // isScenarioArea transitions without re-firing or cancelling a pending RAF
  // when parent callback identities churn between renders.
  const latestRef = useRef({
    isScenarioArea,
    headlinePnl,
    t,
    pushToast,
    goToScenarioArea,
    scrollToResults
  });
  latestRef.current = {
    isScenarioArea,
    headlinePnl,
    t,
    pushToast,
    goToScenarioArea,
    scrollToResults
  };

  useEffect(() => {
    // Serial 0 is the initial mount (no run yet); a repeated serial is a plain
    // re-render — neither is a fresh completion to surface.
    if (runSerial === 0 || runSerial === lastHandledRunSerialRef.current) return;
    lastHandledRunSerialRef.current = runSerial;
    const {
      isScenarioArea: inScenarioArea,
      headlinePnl: pnl,
      t: translate,
      pushToast: toast,
      goToScenarioArea: goToScenario,
      scrollToResults: scroll
    } = latestRef.current;
    if (inScenarioArea) {
      scroll();
    } else {
      pendingScrollSerialRef.current = runSerial;
      toast({
        variant: "success",
        silent: true,
        message: `${translate("Scenario complete")} — ${pnl}`,
        actionLabel: translate("View"),
        onAction: goToScenario
      });
    }
  }, [runSerial]);

  useEffect(() => {
    if (!isScenarioArea || pendingScrollSerialRef.current === null) return;
    pendingScrollSerialRef.current = null;
    // The Scenario tab panel just unhid — wait one frame so its layout exists
    // before scrolling the freshly revealed results into view.
    const frame = requestAnimationFrame(() => latestRef.current.scrollToResults());
    return () => cancelAnimationFrame(frame);
  }, [isScenarioArea]);
}
