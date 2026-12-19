import type { RefObject } from "react";
import { formatCurrency, formatPercent } from "../numberFormat";
import { useLanguage } from "../i18n";

export interface EmptyBookSummary {
  name: string;
  scopeKindLabel: string;
  isPrivate: boolean;
  currency: string;
  nav: number | null;
  holdingsCount: number;
  topHoldings: Array<{ ticker: string; weight: number; account?: string | null }>;
  asOfDate?: string;
  benchmark?: string | null;
}

export function EmptyResults({
  isRunning,
  scrollRef,
  onOpenBook,
  bookSummary
}: {
  isRunning: boolean;
  scrollRef?: RefObject<HTMLElement>;
  onOpenBook?: () => void;
  bookSummary?: EmptyBookSummary | null;
}) {
  const { lang, t } = useLanguage();
  if (isRunning) {
    // First-run shimmer skeleton (reduced motion freezes it to a two-tone block).
    return (
      <section
        ref={scrollRef}
        className="empty-results results-skeleton"
        aria-label={t("Scenario results")}
        aria-busy="true"
      >
        <span className="visually-hidden">{t("Running pipeline...")}</span>
        <div className="skeleton-block" style={{ height: 96 }} />
        <div className="skeleton-block" style={{ height: 48 }} />
        <div className="skeleton-block" style={{ height: 320 }} />
        <div className="skeleton-block" style={{ height: 180 }} />
      </section>
    );
  }
  return (
    <section ref={scrollRef} className="empty-results onboarding-empty" aria-label={t("Scenario results")}>
      <div className="empty-results-main">
        <h3>{lang === "ja" ? "結果の見方" : "What will move this portfolio?"}</h3>
        <p className="empty-invite">
          {lang === "ja" ? "実行すると、損益の試算、主な要因、過去の類似事例を確認できます。" : "Run a scenario to see modeled gains or losses, the main drivers and comparable events."}
        </p>
        {onOpenBook ? (
          <button type="button" className="ghost-button empty-book-cta" onClick={onOpenBook}>
            {lang === "ja" ? "保有銘柄と過去の危機を調べる" : "Explore holdings and past crises"}
          </button>
        ) : null}
      </div>
      {bookSummary && (
        <figure className="empty-book-preview" aria-label={lang === "ja" ? "選択中ポートフォリオ概要" : "Selected portfolio preview"}>
          <figcaption>
            <span>{bookSummary.scopeKindLabel}</span>
            <strong>{bookSummary.name}</strong>
            {bookSummary.nav != null && (
              <b className="num">{formatCurrency(bookSummary.nav, bookSummary.currency)}</b>
            )}
            <span>
              {bookSummary.holdingsCount} {lang === "ja" ? "銘柄" : "holdings"}
              {bookSummary.benchmark ? ` · vs ${bookSummary.benchmark}` : ""}
              {bookSummary.asOfDate ? ` · ${bookSummary.asOfDate}` : ""}
            </span>
          </figcaption>
          {bookSummary.topHoldings.length > 0 && (
            <ul aria-label={lang === "ja" ? "主な保有比率" : "Largest weights"}>
              {bookSummary.topHoldings.map(({ ticker, weight, account }, index) => (
                <li key={index}>
                  <span>{ticker}{account ? ` · ${account}` : ""}</span>
                  <i aria-hidden="true">
                    <i style={{ width: `${Math.min(100, Math.abs(weight) * 100)}%` }} />
                  </i>
                  <span className="num">{formatPercent(weight, 1)}</span>
                </li>
              ))}
            </ul>
          )}
        </figure>
      )}
    </section>
  );
}
