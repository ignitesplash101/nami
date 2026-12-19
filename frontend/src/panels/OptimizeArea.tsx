import { ArrowRight } from "lucide-react";
import { formatCurrency } from "../charts";
import { useLanguage } from "../i18n";
import OptimizePortfolioBody from "./OptimizePortfolioBody";
import type {
  FactorMetadataMap,
  PortfolioGroupRecord,
  PortfolioValuationResponse,
  SamplePortfolio,
  SavedPortfolioRecord
} from "../types";

export interface OptimizeAreaProps {
  selectedPortfolio?: SamplePortfolio;
  savedPortfolio?: SavedPortfolioRecord | null;
  activeGroup?: PortfolioGroupRecord | null;
  liveMtmValuation?: PortfolioValuationResponse | null;
  isCustomBook: boolean;
  customName: string;
  customBenchmark?: string;
  customHoldings?: Record<string, number> | null;
  unavailableReason: string | null;
  factorMeta: FactorMetadataMap;
  /** Unscaled USD portfolio notional passed to backend and storage (never FX-multiplied). */
  navUsd?: number | null;
  /** Display currency multiplier (1.0 for USD, T-1 FX rate for non-USD). */
  fxScale?: number;
  currency?: string;
  onApplyOptimizedHoldings?: (
    holdings: Record<string, number>,
    name: string,
    benchmark?: string | null
  ) => void;
  onPortfoliosChanged?: () => void;
  onForbidden?: () => void;
  onOpenBook?: () => void;
}

/** First-class admin-only top-level studio for zero-LLM factor-risk & stress-aware
 * portfolio optimization. Lazy-loaded so visitors download zero optimizer bytes. */
export function OptimizeArea({
  selectedPortfolio,
  savedPortfolio,
  activeGroup = null,
  liveMtmValuation = null,
  isCustomBook,
  customName,
  customBenchmark,
  customHoldings = null,
  unavailableReason,
  factorMeta,
  navUsd = null,
  fxScale = 1,
  currency = "USD",
  onApplyOptimizedHoldings,
  onPortfoliosChanged,
  onForbidden,
  onOpenBook
}: OptimizeAreaProps) {
  const { lang, ja, t } = useLanguage();
  const isGroupBook = Boolean(activeGroup);
  const isSavedBook = !isGroupBook && Boolean(savedPortfolio);
  const jaPort =
    !isGroupBook && !isCustomBook && !isSavedBook && selectedPortfolio && lang === "ja"
      ? ja?.portfolios[selectedPortfolio.key]
      : undefined;
  const bookName = isGroupBook
    ? activeGroup?.name ?? "—"
    : isSavedBook
      ? savedPortfolio?.name ?? "—"
      : isCustomBook
        ? customName || (lang === "ja" ? "カスタム・ポートフォリオ" : "Custom book")
        : jaPort?.name ?? selectedPortfolio?.name ?? "—";
  const description = isGroupBook
    ? activeGroup?.description ||
      (lang === "ja"
        ? "ポートフォリオ・グループ全体を統合MTM評価し、仮説リバランス株数を試算します（発注しません）。"
        : "Optimizing your consolidated portfolio group using live MTM valuations and hypothetical rounded share estimates (no orders).")
    : isSavedBook
      ? savedPortfolio?.description ||
        (lang === "ja"
          ? "保存済みの管理者ポートフォリオを最適化します（MTM株数ブックも自動で時価評価）。"
          : "Optimizing your saved admin portfolio (MTM share books mark to market automatically).")
      : isCustomBook
        ? lang === "ja"
          ? "カスタム保有銘柄を最適化します。サイドバーから保有銘柄を編集できます。"
          : "Optimizing your custom holdings — adjust weights anytime in the portfolio rail."
        : jaPort?.description ?? selectedPortfolio?.description ?? "";
  const benchmark = isGroupBook
    ? activeGroup?.benchmark ?? null
    : isSavedBook
      ? savedPortfolio?.benchmark ?? null
      : isCustomBook
        ? customBenchmark?.trim() || null
        : selectedPortfolio?.benchmark ?? null;
  const holdingsCount = liveMtmValuation
    ? liveMtmValuation.positions.length
    : isSavedBook
      ? savedPortfolio?.holdings_mode === "shares"
        ? Object.keys(savedPortfolio.position_quantities ?? {}).length
        : Object.keys(savedPortfolio?.holdings ?? {}).length
      : isCustomBook
        ? Object.keys(customHoldings ?? {}).length
        : Object.keys(selectedPortfolio?.holdings ?? {}).length;
  const effectiveCcy = liveMtmValuation?.reporting_currency || currency;
  const displayNav =
    liveMtmValuation != null && Number.isFinite(liveMtmValuation.nav) && liveMtmValuation.nav > 0
      ? liveMtmValuation.nav
      : navUsd != null && Number.isFinite(navUsd)
        ? navUsd * fxScale
        : null;

  return (
    <section
      className="optimize-area"
      aria-label={lang === "ja" ? "ポートフォリオ最適化" : "Optimize portfolio"}
    >
      <h2 className="visually-hidden">{t("Optimize")}</h2>
      <section className="result-card optimize-studio-card">
        <div className="book-context optimize-context">
          <div className="book-context-identity">
            <span className="eyebrow">{t("Current book")}</span>
            <strong>{bookName}</strong>
            <span className="opt-context-meta">
              {holdingsCount > 0
                ? lang === "ja"
                  ? `${holdingsCount}銘柄`
                  : `${holdingsCount} holdings`
                : null}
              {benchmark ? (
                <>
                  {" · "}
                  {t("Benchmark:")} <code>{benchmark}</code>
                </>
              ) : null}
              {displayNav != null ? (
                <>
                  {" · "}
                  {liveMtmValuation
                    ? lang === "ja"
                      ? "時価MTM NAV"
                      : "Live MTM NAV"
                    : lang === "ja"
                      ? "想定NAV"
                      : "Notional"}{" "}
                  <code>{formatCurrency(displayNav, effectiveCcy)}</code>
                </>
              ) : null}
            </span>
          </div>
          {description ? (
            <p className="muted book-context-description">{description}</p>
          ) : null}
          {onOpenBook ? (
            <button
              type="button"
              className="ghost-button opt-book-link"
              onClick={onOpenBook}
            >
              <span>{lang === "ja" ? "ブック分析を見る" : "Inspect book profile"}</span>
              <ArrowRight size={14} aria-hidden="true" />
            </button>
          ) : null}
        </div>

        <div className="card-heading">
          <div>
            <p className="eyebrow">
              {lang === "ja" ? "管理者専用 · $0 LLM · 28ファクター共分散" : "Admin studio · $0 LLM · 28-factor covariance"}
            </p>
            <h3>
              {lang === "ja"
                ? "ファクターリスク & ストレス耐性オプティマイザー"
                : "Factor-risk & stress-aware optimizer"}
            </h3>
            <p className="muted card-subtitle">
              {lang === "ja"
                ? "目的を選び、ヘッジ候補や制約を指定するだけで最適ウェイト・フロンティア曲線・売買リストを即時算出します。"
                : "Pick a goal, add optional hedge sleeves or guardrails, and explore the Risk-vs-Turnover frontier interactively."}
            </p>
          </div>
        </div>

        <OptimizePortfolioBody
          key={
            activeGroup
              ? `group:${activeGroup.id}:${activeGroup.updated_at}:${liveMtmValuation?.run_manifest?.input_pin_hash ?? ""}:${effectiveCcy}`
              : savedPortfolio
                ? JSON.stringify([
                    savedPortfolio.id,
                    savedPortfolio.updated_at,
                    savedPortfolio.holdings,
                    savedPortfolio.position_quantities,
                    savedPortfolio.positions?.length ?? 0,
                    liveMtmValuation?.run_manifest?.input_pin_hash ?? null,
                    effectiveCcy
                  ])
                : isCustomBook
                  ? JSON.stringify(["custom", customName, customHoldings ?? {}, effectiveCcy])
                  : `sample:${selectedPortfolio?.key ?? ""}:${effectiveCcy}`
          }
          bookName={bookName}
          benchmark={benchmark}
          savedPortfolioId={isGroupBook ? null : savedPortfolio?.id ?? null}
          groupId={activeGroup?.id ?? null}
          liveMtmValuation={liveMtmValuation}
          portfolioKey={selectedPortfolio?.key ?? null}
          customHoldings={customHoldings}
          isCustomBook={isCustomBook}
          unavailableReason={unavailableReason}
          factorMeta={factorMeta}
          navUsd={navUsd}
          fxScale={fxScale}
          currency={effectiveCcy}
          onApplyOptimizedHoldings={onApplyOptimizedHoldings}
          onPortfoliosChanged={onPortfoliosChanged}
          onForbidden={onForbidden}
        />
      </section>
    </section>
  );
}
