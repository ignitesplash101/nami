/** Unified Admin Risk destination: groups 1W Monte Carlo VaR & tail simulation
 * alongside Risk Contributions, Capital-vs-Risk scatter, Reverse Stress, and What-If
 * strictly for the single active scope (never silently substituting savedPortfolios[0]). */
import { Suspense, lazy, useEffect, useState } from "react";
import { useLanguage } from "../i18n";
import type {
  PortfolioGroupRecord,
  SamplePortfolio,
  SavedPortfolioRecord,
  UnifiedPortfolioSelector,
  WorkspacePositionSelection
} from "../types";

const AdminPredictiveStressTab = lazy(() =>
  import("./AdminPredictiveStressTab").then((m) => ({ default: m.AdminPredictiveStressTab }))
);
const MonteCarloStudio = lazy(() =>
  import("./MonteCarloStudio").then((m) => ({ default: m.MonteCarloStudio }))
);
const AdminRiskTab = lazy(() =>
  import("./AdminRiskTab").then((m) => ({ default: m.AdminRiskTab }))
);
const AdminWhatIfTab = lazy(() =>
  import("./AdminWhatIfTab").then((m) => ({ default: m.AdminWhatIfTab }))
);

export type RiskSubTab = "var" | "mc" | "drivers" | "whatif";

export interface AdminRiskAreaProps {
  /** Authoritative selector built strictly from the active scope (null if active scope is unsupported, e.g. unsaved custom shares). */
  varSelector: UnifiedPortfolioSelector | null;
  /** Selector for saved portfolio / group wealth risk & what-if endpoints (null for sample or unsaved custom books). */
  wealthSelector: UnifiedPortfolioSelector | null;
  unsupportedReason: string | null;
  currency: string;
  activeScopeLabel: string;
  activeMtmNav: number | null;
  predictiveStressEnabled: boolean;
  initialSubTab?: RiskSubTab;
  onChangeSubTab?: (tab: RiskSubTab) => void;
  savedPortfolios: SavedPortfolioRecord[];
  groups: PortfolioGroupRecord[];
  samplePortfolios?: SamplePortfolio[];
  samplePortfolioKey?: string | null;
  baseHoldings?: Record<string, number> | null;
  onSelectSavedPortfolio: (id: string) => void;
  onSelectGroup: (id: string) => void;
  onOpenOverview: () => void;
  onOpenOptimize: () => void;
  onStressExposure?: (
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
  ) => void;
  focusedTicker?: string | null;
  focusedSelection?: WorkspacePositionSelection | null;
  onForbidden?: () => void;
}

export function AdminRiskArea({
  varSelector,
  wealthSelector,
  unsupportedReason,
  currency,
  activeScopeLabel,
  activeMtmNav,
  predictiveStressEnabled,
  initialSubTab,
  onChangeSubTab,
  savedPortfolios,
  groups,
  samplePortfolios = [],
  samplePortfolioKey = null,
  baseHoldings = null,
  onSelectSavedPortfolio,
  onSelectGroup,
  onOpenOverview,
  onOpenOptimize,
  onStressExposure,
  focusedTicker,
  focusedSelection,
  onForbidden
}: AdminRiskAreaProps) {
  const { lang } = useLanguage();
  const defaultTab: RiskSubTab =
    initialSubTab ?? (predictiveStressEnabled ? "var" : "drivers");
  const [subTab, setSubTab] = useState<RiskSubTab>(defaultTab);
  const [driversHorizonWeeks, setDriversHorizonWeeks] = useState<number>(4);

  useEffect(() => {
    if (initialSubTab) {
      setSubTab(
        initialSubTab === "var" && !predictiveStressEnabled ? "drivers" : initialSubTab
      );
    }
  }, [initialSubTab, predictiveStressEnabled]);

  const effectiveTab: RiskSubTab =
    subTab === "var" && !predictiveStressEnabled ? "drivers" : subTab;

  const selectSubTab = (next: RiskSubTab) => {
    setSubTab(next);
    onChangeSubTab?.(next);
  };

  const driversHorizonHeading =
    driversHorizonWeeks === 1
      ? lang === "ja"
        ? "1週間 (1W) リスク分析・VaR"
        : "Risk Drivers & 1-Week (1W) VaR"
      : driversHorizonWeeks === 13
        ? lang === "ja"
          ? "3ヶ月 (13W) リスク分析・VaR"
          : "Risk Drivers & 3-Month (13W) VaR"
        : lang === "ja"
          ? "1ヶ月 (4W) リスク分析・VaR"
          : "Risk Drivers & 1-Month (4W) VaR";

  const activeHeading =
    effectiveTab === "var"
      ? lang === "ja"
        ? "1週間 予測VaR・テール試算"
        : "1-Week Predictive VaR & Tail Stress"
      : effectiveTab === "mc"
        ? lang === "ja"
          ? "モンテカルロ・シミュレーション ($0)"
          : "Monte Carlo Simulation Engine ($0)"
        : effectiveTab === "whatif"
          ? lang === "ja"
            ? "What-If 取引リスク検証"
            : "What-If Risk Sandbox"
          : driversHorizonHeading;

  const renderScopeSwitchCta = (reason: string) => (
    <div className="result-card" role="status">
      <h3>
        {lang === "ja"
          ? "選択中のスコープではこのリスク分析を実行できません"
          : "Current portfolio scope cannot run this risk module directly"}
      </h3>
      <p className="muted" style={{ marginBottom: 10 }}>
        {reason}
      </p>
      <p className="muted" style={{ fontSize: "0.82rem", marginBottom: 12 }}>
        {lang === "ja"
          ? "nami は別の保存済みポートフォリオに自動切替しません。対象にするポートフォリオまたはグループを明示的に選択してください。"
          : "nami never silently substitutes another account. Choose a saved portfolio or group explicitly:"}
      </p>
      <div className="wm-inline-row" style={{ gap: 8 }}>
        {groups.map((g) => (
          <button
            key={g.id}
            type="button"
            className="ghost-button"
            onClick={() => onSelectGroup(g.id)}
          >
            {g.name} ({lang === "ja" ? "グループ" : "Group"})
          </button>
        ))}
        {savedPortfolios.map((p) => (
          <button
            key={p.id}
            type="button"
            className="ghost-button"
            onClick={() => onSelectSavedPortfolio(p.id)}
          >
            {p.name}
          </button>
        ))}
        <button type="button" className="ghost-button" onClick={onOpenOverview}>
          {lang === "ja" ? "概要へ戻る" : "Return to Overview"}
        </button>
      </div>
    </div>
  );

  return (
    <section className="var-area" aria-label={lang === "ja" ? "リスク分析・VaR" : "Risk & VaR"}>
      <div className="wm-inline-row" style={{ justifyContent: "space-between", alignItems: "center", marginBottom: 12, gap: 8 }}>
        <div>
          <h2 className="area-heading" style={{ marginBottom: 2 }}>
            {activeHeading}
          </h2>
          <p className="muted" style={{ margin: 0, fontSize: "0.82rem" }}>
            {lang === "ja" ? "対象スコープ" : "Active scope"}:{" "}
            <strong>{activeScopeLabel}</strong> · {currency}
          </p>
        </div>
        <div className="wm-inline-row" style={{ gap: 6 }}>
          <button type="button" className="ghost-button" onClick={onOpenOverview}>
            {lang === "ja" ? "概要 →" : "Overview →"}
          </button>
          <button type="button" className="ghost-button" onClick={onOpenOptimize}>
            {lang === "ja" ? "最適化 →" : "Optimize →"}
          </button>
        </div>
      </div>

      <div className="wm-tabs" role="tablist" aria-label={lang === "ja" ? "リスクモジュール" : "Risk modules"}>
        {predictiveStressEnabled ? (
          <button
            type="button"
            role="tab"
            aria-selected={effectiveTab === "var"}
            className={`wm-tab${effectiveTab === "var" ? " is-active" : ""}`}
            onClick={() => selectSubTab("var")}
          >
            {lang === "ja" ? "1週間 VaR・テール試算" : "1W VaR & Tail Stress"}
          </button>
        ) : null}
        <button
          type="button"
          role="tab"
          aria-selected={effectiveTab === "mc"}
          className={`wm-tab${effectiveTab === "mc" ? " is-active" : ""}`}
          onClick={() => selectSubTab("mc")}
        >
          {lang === "ja" ? "モンテカルロ (4モデル)" : "Monte Carlo"}
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={effectiveTab === "drivers"}
          className={`wm-tab${effectiveTab === "drivers" ? " is-active" : ""}`}
          onClick={() => selectSubTab("drivers")}
        >
          {lang === "ja" ? "リスク寄与・相関・逆ストレス" : "Risk Drivers & Reverse Stress"}
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={effectiveTab === "whatif"}
          className={`wm-tab${effectiveTab === "whatif" ? " is-active" : ""}`}
          onClick={() => selectSubTab("whatif")}
        >
          {lang === "ja" ? "What-If 検証" : "What-If Sandbox"}
        </button>
      </div>

      {effectiveTab === "var" && predictiveStressEnabled ? (
        varSelector ? (
          <Suspense fallback={null}>
            <AdminPredictiveStressTab
              selector={varSelector}
              currency={currency}
              activeScopeLabel={activeScopeLabel}
              activeMtmNav={activeMtmNav}
              savedPortfolios={savedPortfolios}
              groups={groups}
              onForbidden={onForbidden}
            />
          </Suspense>
        ) : (
          renderScopeSwitchCta(
            unsupportedReason ||
              (lang === "ja"
                ? "未保存の株数ブックは直接シミュレーションできません。保存するか、ウェイトまたは保存済みブックを選択してください。"
                : "Unsaved share quantities cannot run 1W Monte Carlo VaR directly. Save the portfolio first, switch to weights, or select an existing saved portfolio/group.")
          )
        )
      ) : null}

      {effectiveTab === "mc" ? (
        <Suspense fallback={null}>
          <MonteCarloStudio
            selector={varSelector}
            samplePortfolioKey={samplePortfolioKey}
            baseHoldings={baseHoldings}
            samplePortfolios={samplePortfolios}
            activeBookLabel={activeScopeLabel}
            currency={currency}
            initialNav={activeMtmNav}
            isAdmin
            unavailableReason={!varSelector ? unsupportedReason : null}
            onForbidden={onForbidden}
          />
        </Suspense>
      ) : null}

      {effectiveTab === "drivers" ? (
        wealthSelector ? (
          <Suspense fallback={null}>
            <AdminRiskTab
              selector={wealthSelector}
              currency={currency}
              savedPortfolios={savedPortfolios}
              groups={groups}
              horizonWeeks={driversHorizonWeeks}
              onChangeHorizonWeeks={setDriversHorizonWeeks}
              focusedTicker={focusedTicker}
              focusedSelection={focusedSelection}
              onStressExposure={onStressExposure}
              onForbidden={onForbidden}
              onOpenVarStudio={predictiveStressEnabled ? () => selectSubTab("var") : undefined}
            />
          </Suspense>
        ) : (
          renderScopeSwitchCta(
            lang === "ja"
              ? "保有銘柄ベースのリスク寄与・相関・タグ別VaR分析には、保存済みポートフォリオまたはグループを選択してください。"
              : "Position-level risk contribution, correlation clustering, tag VaR, and reverse stress operate on a saved portfolio or portfolio group."
          )
        )
      ) : null}

      {effectiveTab === "whatif" ? (
        wealthSelector ? (
          <Suspense fallback={null}>
            <AdminWhatIfTab selector={wealthSelector} currency={currency} onForbidden={onForbidden} />
          </Suspense>
        ) : (
          renderScopeSwitchCta(
            lang === "ja"
              ? "What-If 取引シミュレーションには保存済みポートフォリオまたはグループを選択してください。"
              : "Select a saved portfolio or portfolio group to run non-destructive What-If trade simulations."
          )
        )
      ) : null}
    </section>
  );
}

export default AdminRiskArea;
