import { useCallback, useEffect, useRef, useState } from "react";
import { profileBook, replayEvents, runStressPack } from "../api";
import { holdingsFromRows } from "../holdings";
import type { HoldingRow, HoldingUnits, PortfolioMode } from "../holdings";
import { createRunLifecycle } from "../runLifecycle";
import type { BookProfile, EventsReplay, StressPackResponse } from "../types";

/** Free pre-scenario surfaces (zero LLM). Cleared and aborted whenever the book
 * selection or custom holdings change so stale analytics can never overwrite another book. */
export function useFreeAnalytics(opts: {
  portfolioKey: string;
  portfolioMode: PortfolioMode;
  savedPortfolioId?: string | null;
  groupId?: string | null;
  customRows: HoldingRow[];
  customUnits: HoldingUnits;
  customName: string;
  customBenchmark?: string;
  onError: (exc: unknown, action: "profile" | "replay" | "stressPack") => void;
  clearError: () => void;
}) {
  const {
    portfolioKey,
    portfolioMode,
    savedPortfolioId,
    groupId,
    customRows,
    customUnits,
    customName,
    customBenchmark
  } = opts;
  const [bookProfile, setBookProfile] = useState<BookProfile | null>(null);
  const [profileBusy, setProfileBusy] = useState(false);
  const [eventsReplay, setEventsReplay] = useState<EventsReplay | null>(null);
  const [replayBusy, setReplayBusy] = useState(false);
  const [stressPack, setStressPack] = useState<StressPackResponse | null>(null);
  const [scoredBook, setScoredBook] = useState<{ name: string; holdings: Record<string, number> } | null>(null);
  const [stressPackBusy, setStressPackBusy] = useState(false);

  const profileLifeRef = useRef(createRunLifecycle());
  const replayLifeRef = useRef(createRunLifecycle());
  const stressLifeRef = useRef(createRunLifecycle());

  const cancelAllFreeAnalytics = useCallback(() => {
    profileLifeRef.current.cancel();
    replayLifeRef.current.cancel();
    stressLifeRef.current.cancel();
    setProfileBusy(false);
    setReplayBusy(false);
    setStressPackBusy(false);
  }, []);

  useEffect(() => {
    cancelAllFreeAnalytics();
    setBookProfile(null);
    setEventsReplay(null);
    setStressPack(null);
    setScoredBook(null);
  }, [portfolioKey, portfolioMode, savedPortfolioId, groupId, customRows, customUnits, customName, customBenchmark, cancelAllFreeAnalytics]);

  useEffect(() => {
    return () => cancelAllFreeAnalytics();
  }, [cancelAllFreeAnalytics]);

  function freeEnginePayload() {
    if (portfolioMode === "saved") {
      if (groupId) return { group_id: groupId };
      if (savedPortfolioId) return { saved_portfolio_id: savedPortfolioId };
      return null;
    }
    return portfolioMode === "sample"
      ? { portfolio_key: portfolioKey }
      : {
          portfolio_holdings: holdingsFromRows(customRows),
          portfolio_name: customName || undefined,
          benchmark: customBenchmark?.trim() || undefined
        };
  }

  async function handleProfileBook() {
    const payload = freeEnginePayload();
    if (!payload) return;
    const run = profileLifeRef.current.begin();
    setProfileBusy(true);
    opts.clearError();
    try {
      const next = await profileBook(payload, { signal: run.signal });
      if (profileLifeRef.current.isCurrent(run.seq) && !run.signal.aborted) {
        setBookProfile(next);
      }
    } catch (exc) {
      if (profileLifeRef.current.isCurrent(run.seq) && !run.signal.aborted) {
        opts.onError(exc, "profile");
      }
    } finally {
      if (profileLifeRef.current.isCurrent(run.seq)) {
        setProfileBusy(false);
      }
    }
  }

  async function handleEventsReplay() {
    const payload = freeEnginePayload();
    if (!payload) return;
    const run = replayLifeRef.current.begin();
    setReplayBusy(true);
    opts.clearError();
    try {
      const next = await replayEvents(payload, { signal: run.signal });
      if (replayLifeRef.current.isCurrent(run.seq) && !run.signal.aborted) {
        setEventsReplay(next);
      }
    } catch (exc) {
      if (replayLifeRef.current.isCurrent(run.seq) && !run.signal.aborted) {
        opts.onError(exc, "replay");
      }
    } finally {
      if (replayLifeRef.current.isCurrent(run.seq)) {
        setReplayBusy(false);
      }
    }
  }

  async function handleStressPack(customOverride?: {
    name: string;
    holdings: Record<string, number>;
  }) {
    const payload = customOverride
      ? {
          portfolio_holdings: customOverride.holdings,
          portfolio_name: customOverride.name
        }
      : freeEnginePayload();
    if (!payload) return;
    const run = stressLifeRef.current.begin();
    setStressPackBusy(true);
    opts.clearError();
    try {
      const next = await runStressPack(payload, { signal: run.signal });
      if (stressLifeRef.current.isCurrent(run.seq) && !run.signal.aborted) {
        setStressPack(next);
        setScoredBook(customOverride ?? null);
      }
    } catch (exc) {
      if (stressLifeRef.current.isCurrent(run.seq) && !run.signal.aborted) {
        opts.onError(exc, "stressPack");
      }
    } finally {
      if (stressLifeRef.current.isCurrent(run.seq)) {
        setStressPackBusy(false);
      }
    }
  }

  return {
    bookProfile,
    profileBusy,
    eventsReplay,
    replayBusy,
    stressPack,
    scoredBook,
    stressPackBusy,
    handleProfileBook,
    handleEventsReplay,
    handleStressPack,
    cancelAllFreeAnalytics
  };
}
