import { Suspense, lazy, useEffect, useState } from "react";
import type { RefObject } from "react";
import { Table2 } from "lucide-react";
import { ChoiceGroup } from "../ChoiceGroup";
import type { HoldingRow, HoldingUnits, PortfolioMode } from "../holdings";
import { useLanguage } from "../i18n";
import { formatPercent } from "../numberFormat";
import type {
  AccessResponse,
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  SamplePortfolio,
  SavedPortfolioRecord
} from "../types";

const AdminSavedPortfolioView = lazy(() =>
  import("./AdminPortfolioControls").then((m) => ({ default: m.AdminSavedPortfolioView }))
);
const AdminCustomPortfolioEditor = lazy(() =>
  import("./AdminCustomPortfolioEditor").then((m) => ({ default: m.AdminCustomPortfolioEditor }))
);

export function PortfolioPanel({
  access,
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
  savedPortfolios = [],
  savedPortfolioId = null,
  portfolioGroups = [],
  activeGroupId = null,
  valuation = null,
  compactRail = false,
  onSelectSavedPortfolio,
  onSelectGroup,
  onEditSavedPortfolio,
  onCreateNewPortfolio,
  onManageLibrary,
  editingSavedPortfolio = null,
  onSavedPortfolioSaved,
  onUnlinkEditingPortfolio,
  navInput,
  onForbidden
}: {
  access: AccessResponse | null;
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
  valuation?: PortfolioValuationResponse | null;
  compactRail?: boolean;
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
}) {
  const { lang, ja, t } = useLanguage();
  const selected = portfolios.find((portfolio) => portfolio.key === portfolioKey);
  const selectedJa = selected && lang === "ja" ? ja?.portfolios[selected.key] : undefined;
  const admin = Boolean(access?.permissions.custom_portfolio);

  return (
    <section className="panel">
      <div className="panel-title">
        <Table2 size={16} />
        <span>{t("Portfolio")}</span>
      </div>
      {admin ? (
        <ChoiceGroup<PortfolioMode>
          ariaLabel={lang === "ja" ? "ポートフォリオ種別" : "Portfolio source"}
          className="segmented"
          value={portfolioMode}
          onChange={setPortfolioMode}
          options={[
            { key: "sample", label: t("Sample") },
            { key: "saved", label: t("My portfolios") },
            { key: "custom", label: t("Custom") }
          ]}
        />
      ) : null}

      {portfolioMode === "sample" || !admin ? (
        <>
          <label>
            {t("Sample book")}
            <select
              ref={portfolioSelectRef}
              value={portfolioKey}
              onChange={(event) => setPortfolioKey(event.target.value)}
            >
              {portfolios.map((portfolio) => (
                <option key={portfolio.key} value={portfolio.key}>
                  {(lang === "ja" && ja?.portfolios[portfolio.key]?.name) || portfolio.name}
                </option>
              ))}
            </select>
          </label>
          <p className="muted">{selectedJa?.description ?? selected?.description}</p>
          {selected?.benchmark ? (
            <p className="muted">
              {t("Benchmark:")} <code>{selected.benchmark}</code>
            </p>
          ) : null}
          <MiniHoldings holdings={selected?.holdings ?? {}} />
        </>
      ) : portfolioMode === "saved" ? (
        <Suspense fallback={null}>
          <AdminSavedPortfolioView
            portfolioSelectRef={portfolioSelectRef}
            savedPortfolios={savedPortfolios}
            savedPortfolioId={savedPortfolioId}
            portfolioGroups={portfolioGroups}
            activeGroupId={activeGroupId}
            valuation={valuation}
            compact={compactRail}
            onSelectSavedPortfolio={(id) => onSelectSavedPortfolio?.(id)}
            onSelectGroup={(id) => onSelectGroup?.(id)}
            onEditSavedPortfolio={(rec) => onEditSavedPortfolio?.(rec)}
            onCreateNewPortfolio={() =>
              onCreateNewPortfolio ? onCreateNewPortfolio() : setPortfolioMode("custom")
            }
            onManageLibrary={onManageLibrary}
          />
        </Suspense>
      ) : (
        <Suspense fallback={null}>
          <AdminCustomPortfolioEditor
            customName={customName}
            setCustomName={setCustomName}
            customRows={customRows}
            setCustomRows={setCustomRows}
            customUnits={customUnits}
            setCustomUnits={setCustomUnits}
            customBenchmark={customBenchmark}
            setCustomBenchmark={setCustomBenchmark}
            editingSavedPortfolio={editingSavedPortfolio}
            onSavedPortfolioSaved={onSavedPortfolioSaved}
            onUnlinkEditingPortfolio={onUnlinkEditingPortfolio}
            navInput={navInput}
            onForbidden={onForbidden}
          />
        </Suspense>
      )}
    </section>
  );
}

export interface TopHoldingsSummary {
  rows: Array<{ ticker: string; weight: number }>;
  coverage: number;
  remaining: number;
}

export function summarizeTopHoldings(
  holdings: Record<string, number>,
  limit: number
): TopHoldingsSummary {
  const rowLimit = Math.max(0, Math.floor(limit));
  const entries = Object.entries(holdings)
    .map(([ticker, weight]) => ({ ticker, weight: Number(weight) }))
    .sort((left, right) => {
      const byWeight = Math.abs(right.weight) - Math.abs(left.weight);
      if (byWeight !== 0) return byWeight;
      if (left.ticker < right.ticker) return -1;
      if (left.ticker > right.ticker) return 1;
      return 0;
    });
  const rows = entries.slice(0, rowLimit);

  return {
    rows,
    coverage: rows.reduce((total, row) => total + row.weight, 0),
    remaining: Math.max(0, entries.length - rows.length)
  };
}

function MiniHoldings({ holdings }: { holdings: Record<string, number> }) {
  const { lang, t } = useLanguage();
  const [expanded, setExpanded] = useState(false);
  useEffect(() => {
    setExpanded(false);
  }, [holdings]);
  const totalCount = Object.keys(holdings).length;
  const topSummary = summarizeTopHoldings(holdings, 8);
  const summary = expanded ? summarizeTopHoldings(holdings, totalCount) : topSummary;
  if (!summary.rows.length) {
    return <p className="muted mini-holdings-empty">{t("No holdings available.")}</p>;
  }

  const largest = Math.max(...summary.rows.map((row) => Math.abs(row.weight)), 0);
  return (
    <div className="mini-holdings">
      <p className="mini-holdings-summary">
        {t("Top {count} · {coverage} of book", {
          count: summary.rows.length,
          coverage: formatPercent(summary.coverage, 1)
        })}
      </p>
      <ol
        className={`mini-holdings-list${expanded ? " is-expanded" : ""}`}
        aria-label={lang === "ja" ? "主要保有銘柄" : "Largest holdings"}
      >
        {summary.rows.map((row) => (
          <li key={row.ticker}>
            <span className="mini-holding-ticker">{row.ticker}</span>
            <span className="mini-holding-bar" aria-hidden="true">
              <span style={{ width: `${largest > 0 ? (Math.abs(row.weight) / largest) * 100 : 0}%` }} />
            </span>
            <span className="mini-holding-weight">{formatPercent(row.weight, 1)}</span>
          </li>
        ))}
      </ol>
      {topSummary.remaining > 0 ? (
        <button
          type="button"
          className="mini-holdings-more mini-holdings-more-btn"
          aria-expanded={expanded}
          onClick={() => setExpanded((prev) => !prev)}
        >
          {expanded
            ? lang === "ja"
              ? "上位8件のみ表示"
              : "Show top 8"
            : t("+{count} more", { count: topSummary.remaining })}
        </button>
      ) : null}
    </div>
  );
}
