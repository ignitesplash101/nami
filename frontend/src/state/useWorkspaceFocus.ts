/** Cross-destination exposure focus continuity (Overview -> Risk -> Stress -> Return).
 * Keeps exact selected position/account distinct from whole-book calculation scope and
 * chains `parentOrigin` so multi-hop back navigation returns step by step. */
import { useCallback, type Dispatch, type MutableRefObject, type SetStateAction } from "react";
import type { PortfolioMode, ScenarioDraftMode } from "../holdings";
import type { WorkspaceFocusState } from "../types";
import type { AreaKey, RiskSubTabKey } from "./locationView";

export interface UseWorkspaceFocusActionsArgs {
  workspaceFocus: WorkspaceFocusState | null;
  setWorkspaceFocus: Dispatch<SetStateAction<WorkspaceFocusState | null>>;
  currentActiveScopeKey: string;
  activeSavedPortfolioId: string | null;
  activeGroupId: string | null;
  currentSnapshotVersion: string | null;
  portfolioMode: PortfolioMode;
  activePortfolioDisplayName: string;
  activeArea: AreaKey;
  riskSubTab: RiskSubTabKey | undefined;
  stressSubView: "scenarios" | "horizons";
  t: (english: string, params?: Record<string, string | number>) => string;
  pendingRestoreRef: MutableRefObject<{ scrollY?: number; triggerId?: string | null } | null>;
  setVarMounted: (mounted: boolean) => void;
  setScenarioDraftMode: (mode: ScenarioDraftMode) => void;
  setScenarioDraftSource: (
    source: "auto" | "sample" | "exposure_handoff" | "user_custom"
  ) => void;
  setScenarioText: (text: string) => void;
  prepareProgrammaticNavigation: (target: AreaKey) => void;
  navigateArea: (
    next: AreaKey,
    opts?: { riskSub?: RiskSubTabKey; stressSub?: "scenarios" | "horizons" }
  ) => void;
}

export function useWorkspaceFocusActions({
  workspaceFocus,
  setWorkspaceFocus,
  currentActiveScopeKey,
  activeSavedPortfolioId,
  activeGroupId,
  currentSnapshotVersion,
  portfolioMode,
  activePortfolioDisplayName,
  activeArea,
  riskSubTab,
  stressSubView,
  t,
  pendingRestoreRef,
  setVarMounted,
  setScenarioDraftMode,
  setScenarioDraftSource,
  setScenarioText,
  prepareProgrammaticNavigation,
  navigateArea
}: UseWorkspaceFocusActionsArgs) {
  const handleInspectInRisk = useCallback(
    (
      ticker: string,
      account?: string | null,
      positionId?: string | null,
      meta?: {
        instrumentId?: string | null;
        portfolioId?: string | null;
        weightPct?: number | null;
        dailyPnlText?: string | null;
        triggerId?: string | null;
      }
    ) => {
      const scrollY = typeof window !== "undefined" ? window.scrollY : 0;
      setWorkspaceFocus({
        selection: {
          scopeKey: currentActiveScopeKey,
          portfolioId: meta?.portfolioId ?? activeSavedPortfolioId,
          groupId: activeGroupId,
          snapshotVersion: currentSnapshotVersion,
          positionId: positionId ?? null,
          instrumentId: meta?.instrumentId ?? null,
          accountId: account ?? null,
          accountLabel: account ?? null,
          ticker,
          weightPct: meta?.weightPct ?? null,
          dailyPnlText: meta?.dailyPnlText ?? null,
          isPrivate: portfolioMode !== "sample"
        },
        calculationScope: {
          kind: "combined_instrument_risk",
          portfolioLabel: activePortfolioDisplayName
        },
        origin: {
          area: activeArea,
          riskSubTab,
          stressSubView,
          positionId: positionId ?? null,
          scrollY,
          triggerId: meta?.triggerId ?? (positionId ? `overview-driver-${positionId}` : null)
        }
      });
      setVarMounted(true);
      prepareProgrammaticNavigation("var");
      navigateArea("var", { riskSub: "drivers" });
    },
    [
      setWorkspaceFocus,
      currentActiveScopeKey,
      activeSavedPortfolioId,
      activeGroupId,
      currentSnapshotVersion,
      portfolioMode,
      activePortfolioDisplayName,
      activeArea,
      riskSubTab,
      stressSubView,
      setVarMounted,
      prepareProgrammaticNavigation,
      navigateArea
    ]
  );

  const handleStressExposure = useCallback(
    (
      ticker: string,
      account?: string | null,
      meta?: {
        positionId?: string | null;
        instrumentId?: string | null;
        portfolioId?: string | null;
        weightPct?: number | null;
        dailyPnlText?: string | null;
        combinedAccountsLabel?: string | null;
        fromRisk?: boolean;
        triggerId?: string | null;
      }
    ) => {
      const scrollY = typeof window !== "undefined" ? window.scrollY : 0;
      setWorkspaceFocus((prev) => {
        const keepExactSelection =
          Boolean(meta?.fromRisk) &&
          prev != null &&
          prev.selection.scopeKey === currentActiveScopeKey &&
          prev.selection.ticker.toUpperCase() === ticker.toUpperCase();
        const selection = keepExactSelection
          ? prev.selection
          : {
              scopeKey: currentActiveScopeKey,
              portfolioId: meta?.portfolioId ?? activeSavedPortfolioId,
              groupId: activeGroupId,
              snapshotVersion: currentSnapshotVersion,
              positionId: meta?.positionId ?? null,
              instrumentId: meta?.instrumentId ?? null,
              accountId: account ?? null,
              accountLabel: account ?? null,
              ticker,
              weightPct: meta?.weightPct ?? null,
              dailyPnlText: meta?.dailyPnlText ?? null,
              isPrivate: portfolioMode !== "sample"
            };
        return {
          selection,
          calculationScope: {
            kind: "whole_book_stress",
            accountsLabel: meta?.combinedAccountsLabel ?? (keepExactSelection ? account ?? null : null),
            portfolioLabel: activePortfolioDisplayName
          },
          origin:
            keepExactSelection && prev.origin.area === activeArea
              ? prev.origin
              : {
                  area: activeArea,
                  riskSubTab,
                  stressSubView,
                  positionId: keepExactSelection ? prev.selection.positionId : meta?.positionId ?? null,
                  scrollY,
                  triggerId:
                    meta?.triggerId ??
                    (meta?.positionId ? `overview-driver-${meta.positionId}` : null),
                  parentOrigin: keepExactSelection ? prev.origin : null
                }
        };
      });
      setScenarioDraftMode("custom");
      setScenarioDraftSource("exposure_handoff");
      setScenarioText(
        t(
          "Targeted stress on {ticker} exposure: sharp sector drawdown, higher volatility, and cross-asset repricing",
          { ticker }
        )
      );
      prepareProgrammaticNavigation("scenario");
      navigateArea("scenario", { stressSub: "scenarios" });
    },
    [
      setWorkspaceFocus,
      currentActiveScopeKey,
      activeSavedPortfolioId,
      activeGroupId,
      currentSnapshotVersion,
      portfolioMode,
      activePortfolioDisplayName,
      activeArea,
      riskSubTab,
      stressSubView,
      t,
      setScenarioDraftMode,
      setScenarioDraftSource,
      setScenarioText,
      prepareProgrammaticNavigation,
      navigateArea
    ]
  );

  const handleReturnToFocusSource = useCallback(() => {
    if (!workspaceFocus?.origin?.area) return;
    const {
      area,
      riskSubTab: origRiskSub,
      stressSubView: origStressSub,
      scrollY,
      triggerId,
      parentOrigin
    } = workspaceFocus.origin;
    pendingRestoreRef.current = { scrollY, triggerId };
    if (parentOrigin) {
      setWorkspaceFocus((prev) =>
        prev
          ? {
              ...prev,
              calculationScope:
                area === "var"
                  ? {
                      kind: "combined_instrument_risk",
                      accountsLabel: prev.calculationScope?.accountsLabel ?? null,
                      portfolioLabel: prev.calculationScope?.portfolioLabel ?? null
                    }
                  : prev.calculationScope,
              origin: parentOrigin
            }
          : prev
      );
    }
    prepareProgrammaticNavigation(area);
    navigateArea(area, {
      ...(origRiskSub ? { riskSub: origRiskSub } : {}),
      ...(origStressSub ? { stressSub: origStressSub } : {})
    });
  }, [workspaceFocus, setWorkspaceFocus, pendingRestoreRef, prepareProgrammaticNavigation, navigateArea]);

  return {
    handleInspectInRisk,
    handleStressExposure,
    handleReturnToFocusSource
  };
}
