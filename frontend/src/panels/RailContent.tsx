import { memo } from "react";
import type { ReactNode, RefObject } from "react";
import { Activity } from "lucide-react";
import { AccessPanel } from "./AccessPanel";
import { PortfolioPanel } from "./PortfolioPanel";
import type { HoldingRow, HoldingUnits, PortfolioMode } from "../holdings";
import { useLanguage } from "../i18n";
import type {
  AccessResponse,
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  SamplePortfolio,
  SavedPortfolioRecord
} from "../types";

export const RailContent = memo(function RailContent({
  access,
  navSlot,
  valuation,
  compactRail = false,
  onAccessChange,
  passcodeInputRef,
  portfolioSelectRef,
  portfolios,
  portfolioKey,
  setPortfolioKey,
  portfolioMode,
  setPortfolioMode,
  customName,
  setCustomName,
  customRows,
  setCustomRows,
  customUnits,
  setCustomUnits,
  customBenchmark,
  setCustomBenchmark,
  savedPortfolios,
  savedPortfolioId,
  portfolioGroups,
  activeGroupId,
  onSelectSavedPortfolio,
  onSelectGroup,
  onEditSavedPortfolio,
  onCreateNewPortfolio,
  onManageLibrary,
  editingSavedPortfolio,
  onSavedPortfolioSaved,
  onUnlinkEditingPortfolio,
  navInput,
  onForbidden,
  onOpenOperations
}: {
  access: AccessResponse | null;
  navSlot?: ReactNode;
  valuation?: PortfolioValuationResponse | null;
  compactRail?: boolean;
  onAccessChange: (access: AccessResponse, opts?: { intentional?: boolean }) => void;
  passcodeInputRef?: RefObject<HTMLInputElement>;
  portfolioSelectRef?: RefObject<HTMLSelectElement>;
  portfolios: SamplePortfolio[];
  portfolioKey: string;
  setPortfolioKey: (key: string) => void;
  portfolioMode: PortfolioMode;
  setPortfolioMode: (mode: PortfolioMode) => void;
  customName: string;
  setCustomName: (name: string) => void;
  customRows: HoldingRow[];
  setCustomRows: (rows: HoldingRow[]) => void;
  customUnits: HoldingUnits;
  setCustomUnits: (units: HoldingUnits) => void;
  customBenchmark: string;
  setCustomBenchmark: (ticker: string) => void;
  savedPortfolios?: SavedPortfolioRecord[];
  savedPortfolioId?: string | null;
  portfolioGroups?: PortfolioGroupRecord[];
  activeGroupId?: string | null;
  onSelectSavedPortfolio?: (id: string) => void;
  onSelectGroup?: (id: string) => void;
  onEditSavedPortfolio?: (rec: SavedPortfolioRecord) => void;
  onCreateNewPortfolio?: () => void;
  onManageLibrary?: () => void;
  editingSavedPortfolio?: SavedPortfolioRecord | null;
  onSavedPortfolioSaved?: (rec: SavedPortfolioRecord) => void;
  onUnlinkEditingPortfolio?: () => void;
  navInput?: string;
  onForbidden?: () => void;
  onOpenOperations?: () => void;
}) {
  const { t } = useLanguage();
  return (
    <>
      <div className="brand-block">
        <span className="brand-seal" aria-hidden="true" />
        <div>
          <div className="brand-title">nami</div>
          <p>{t("Hypothetical stress explorer")}</p>
        </div>
      </div>
      {navSlot ?? null}
      <PortfolioPanel
        access={access}
        portfolioSelectRef={portfolioSelectRef}
        portfolios={portfolios}
        portfolioKey={portfolioKey}
        setPortfolioKey={setPortfolioKey}
        portfolioMode={portfolioMode}
        setPortfolioMode={setPortfolioMode}
        customName={customName}
        setCustomName={setCustomName}
        customRows={customRows}
        setCustomRows={setCustomRows}
        customUnits={customUnits}
        setCustomUnits={setCustomUnits}
        customBenchmark={customBenchmark}
        setCustomBenchmark={setCustomBenchmark}
        savedPortfolios={savedPortfolios}
        savedPortfolioId={savedPortfolioId}
        portfolioGroups={portfolioGroups}
        activeGroupId={activeGroupId}
        valuation={valuation}
        compactRail={compactRail}
        onSelectSavedPortfolio={onSelectSavedPortfolio}
        onSelectGroup={onSelectGroup}
        onEditSavedPortfolio={onEditSavedPortfolio}
        onCreateNewPortfolio={onCreateNewPortfolio}
        onManageLibrary={onManageLibrary}
        editingSavedPortfolio={editingSavedPortfolio}
        onSavedPortfolioSaved={onSavedPortfolioSaved}
        onUnlinkEditingPortfolio={onUnlinkEditingPortfolio}
        navInput={navInput}
        onForbidden={onForbidden}
      />
      {access?.access_mode === "admin" && onOpenOperations ? (
        <button
          type="button"
          className="ghost-button rail-ops-button"
          onClick={onOpenOperations}
          aria-label="Open operations console"
        >
          <Activity size={15} /> {t("Operations console")}
        </button>
      ) : null}
      <AccessPanel
        access={access}
        onAccessChange={onAccessChange}
        passcodeInputRef={passcodeInputRef}
      />
    </>
  );
});
