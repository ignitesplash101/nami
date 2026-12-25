import { Suspense, lazy } from "react";
import { CollapsibleCard } from "../CollapsibleCard";
import { SavedScenariosPanel } from "../SavedScenariosPanel";
import { holdingsFromRows } from "../holdings";
import type { HoldingRow, HoldingUnits, PortfolioMode } from "../holdings";
import { useLanguage } from "../i18n";
import type {
  AdminReportingCurrency,
  PortfolioGroupRecord,
  PortfolioSnapshotRecord,
  PortfolioValuationResponse,
  SavedPortfolioRecord,
  ScenarioRunResponse,
  UnifiedPortfolioSelector
} from "../types";

const AdminPortfolioManager = lazy(() =>
  import("./AdminPortfolioManager").then((m) => ({ default: m.AdminPortfolioManager }))
);
const PortfolioHistoryPanel = lazy(() =>
  import("../PortfolioHistoryPanel").then((m) => ({ default: m.PortfolioHistoryPanel }))
);
const AdminPerformanceTab = lazy(() =>
  import("./AdminPerformanceTab").then((m) => ({ default: m.AdminPerformanceTab }))
);

export interface AdminLibraryAreaProps {
  isAdmin: boolean;
  adminDataEpoch: number;
  savedPortfoliosEpoch: number;
  groupsEpoch: number;
  savedReloadKey: number;
  savedPortfolios: SavedPortfolioRecord[];
  portfolioGroups: PortfolioGroupRecord[];
  booksLoadFailed: boolean;
  adminCurrency: AdminReportingCurrency;
  activeMtmValuation: PortfolioValuationResponse | null;
  activePortfolioDisplayName: string;
  activeWealthSelector: UnifiedPortfolioSelector | null;
  activeSavedPortfolio: SavedPortfolioRecord | null;
  portfolioMode: PortfolioMode;
  customUnits: HoldingUnits;
  customRows: HoldingRow[];
  customBenchmark: string;
  isDeleteConfirmOpen: boolean;
  onSelectGroupAndViewOverview: (groupId: string) => void;
  onSelectPortfolioAndViewOverview: (portfolioId: string) => void;
  onInspectInRisk: (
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
  ) => void;
  onGroupsChanged: () => void;
  onPortfoliosChanged: () => void;
  onEditSavedPortfolio: (rec: SavedPortfolioRecord) => void;
  onLoadSnapshot: (snap: PortfolioSnapshotRecord) => void;
  onOpenSavedScenario: (env: ScenarioRunResponse) => void;
  onOpenDeleteConfirm: () => void;
  onCloseDeleteConfirm: () => void;
  onForbidden: () => void;
}

export function AdminLibraryArea({
  isAdmin,
  adminDataEpoch,
  savedPortfoliosEpoch,
  groupsEpoch,
  savedReloadKey,
  savedPortfolios,
  portfolioGroups,
  booksLoadFailed,
  adminCurrency,
  activeMtmValuation,
  activePortfolioDisplayName,
  activeWealthSelector,
  activeSavedPortfolio,
  portfolioMode,
  customUnits,
  customRows,
  customBenchmark,
  isDeleteConfirmOpen,
  onSelectGroupAndViewOverview,
  onSelectPortfolioAndViewOverview,
  onInspectInRisk,
  onGroupsChanged,
  onPortfoliosChanged,
  onEditSavedPortfolio,
  onLoadSnapshot,
  onOpenSavedScenario,
  onOpenDeleteConfirm,
  onCloseDeleteConfirm,
  onForbidden
}: AdminLibraryAreaProps) {
  const { lang, t } = useLanguage();

  return (
    <section
      className="library-area"
      aria-label={lang === "ja" ? "ポートフォリオ・グループ・ライブラリ" : "Portfolios & Library"}
    >
      <h2 id="library-area-heading" className="visually-hidden">
        {lang === "ja" ? "ポートフォリオ・グループ・ライブラリ" : "Portfolios & Library"}
      </h2>
      {isAdmin ? (
        <div className="result-card" style={{ marginBottom: 16 }}>
          <Suspense fallback={null}>
            <AdminPortfolioManager
              key={`wealth-mgr-${adminDataEpoch}-${savedPortfoliosEpoch}-${groupsEpoch}`}
              savedPortfolios={savedPortfolios}
              groups={portfolioGroups}
              loadFailed={booksLoadFailed}
              reportingCurrency={adminCurrency}
              valuation={activeMtmValuation}
              activeScopeLabel={activePortfolioDisplayName}
              onSelectGroup={onSelectGroupAndViewOverview}
              onSelectPortfolio={onSelectPortfolioAndViewOverview}
              onInspectInRisk={onInspectInRisk}
              onGroupsChanged={onGroupsChanged}
              onPortfoliosChanged={onPortfoliosChanged}
              onForbidden={onForbidden}
            />
          </Suspense>
        </div>
      ) : null}

      <CollapsibleCard
        className="panel-shell"
        defaultOpen={false}
        title={t("Saved portfolios & snapshots")}
        summary={t("named books · dated snapshots")}
      >
        <Suspense fallback={null}>
          <PortfolioHistoryPanel
            key={`portfolio-history-${adminDataEpoch}-${savedPortfoliosEpoch}`}
            onForbidden={onForbidden}
            currentHoldings={
              portfolioMode === "custom" && customUnits === "weights"
                ? holdingsFromRows(customRows)
                : activeSavedPortfolio && activeSavedPortfolio.holdings_mode !== "shares"
                  ? activeSavedPortfolio.holdings ?? {}
                  : {}
            }
            currentQuantities={
              portfolioMode === "custom" && customUnits === "shares"
                ? holdingsFromRows(customRows)
                : activeSavedPortfolio?.holdings_mode === "shares"
                  ? activeSavedPortfolio.position_quantities ?? {}
                  : null
            }
            currentMode={
              portfolioMode === "custom"
                ? customUnits
                : activeSavedPortfolio?.holdings_mode === "shares"
                  ? "shares"
                  : "weights"
            }
            currentBenchmark={customBenchmark}
            onLoadPortfolio={(rec) => onSelectPortfolioAndViewOverview(rec.id)}
            onEditPortfolio={onEditSavedPortfolio}
            onPortfoliosChanged={onPortfoliosChanged}
            onLoadSnapshot={onLoadSnapshot}
          />
        </Suspense>
      </CollapsibleCard>

      {isAdmin && activeWealthSelector ? (
        <CollapsibleCard
          className="panel-shell"
          defaultOpen={false}
          title={lang === "ja" ? "取引台帳・パフォーマンス履歴" : "Transactions & performance ledger"}
          summary={activePortfolioDisplayName}
        >
          <Suspense fallback={null}>
            <AdminPerformanceTab
              selector={activeWealthSelector}
              portfolioId={activeSavedPortfolio?.id ?? null}
              currency={activeMtmValuation?.reporting_currency ?? adminCurrency}
              onForbidden={onForbidden}
            />
          </Suspense>
        </CollapsibleCard>
      ) : null}

      <CollapsibleCard
        className="panel-shell"
        title={t("Saved scenarios")}
        summary={t("browse, reopen, tag-filter")}
      >
        <SavedScenariosPanel
          key={`saved-${adminDataEpoch}`}
          reloadKey={savedReloadKey}
          onOpen={onOpenSavedScenario}
          onForbidden={onForbidden}
          isDeleteConfirmOpen={isDeleteConfirmOpen}
          onOpenDeleteConfirm={onOpenDeleteConfirm}
          onCloseDeleteConfirm={onCloseDeleteConfirm}
        />
      </CollapsibleCard>
    </section>
  );
}
