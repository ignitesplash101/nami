import type { RefObject } from "react";
import { BarChart3 } from "lucide-react";
import { formatCurrency, formatPercent } from "../numberFormat";
import { useLanguage } from "../i18n";

export interface EmptyBookSummary {
  name: string;
  scopeKindLabel: string;
  isPrivate: boolean;
  currency: string;
  nav: number | null;
  holdingsCount: number;
  topHoldings: Array<{ ticker: string; weight: number }>;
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
      <BarChart3 size={18} aria-hidden="true" />
      <div className="empty-results-main">
        <h3>{lang === "ja" ? "結果の見方" : "What will move this portfolio?"}</h3>
        <p className="empty-invite">
          {lang === "ja" ? "実行すると、損益の試算、主な要因、過去の類似事例を確認できます。" : "Run a scenario to see modeled gains or losses, the main drivers and comparable events."}
        </p>
        {bookSummary ? (
          <div className="empty-book-preview" aria-label={lang === "ja" ? "選択中ポートフォリオ概要" : "Selected portfolio preview"}>
            <div className="empty-book-preview-head">
              <span className="meta-pill">
                {bookSummary.isPrivate
                  ? lang === "ja"
                    ? `プライベート · ${bookSummary.scopeKindLabel}`
                    : `Private · ${bookSummary.scopeKindLabel}`
                  : lang === "ja"
                    ? `サンプル · ${bookSummary.scopeKindLabel}`
                    : `Sample · ${bookSummary.scopeKindLabel}`}
              </span>
              <strong>{bookSummary.name}</strong>
              {bookSummary.nav != null ? (
                <span className="num">{formatCurrency(bookSummary.nav, bookSummary.currency)}</span>
              ) : null}
              <span className="muted">
                {bookSummary.holdingsCount} {lang === "ja" ? "銘柄" : "holdings"}
                {bookSummary.benchmark ? ` · vs ${bookSummary.benchmark}` : ""}
                {bookSummary.asOfDate ? ` · ${bookSummary.asOfDate}` : ""}
              </span>
            </div>
            {bookSummary.topHoldings.length > 0 ? (
              <div className="empty-book-top-chips">
                {bookSummary.topHoldings.map((h) => (
                  <span key={h.ticker} className="wm-tag-pill">
                    <code>{h.ticker}</code> {formatPercent(h.weight, 1)}
                  </span>
                ))}
              </div>
            ) : null}
          </div>
        ) : null}
        {onOpenBook ? (
          <button type="button" className="ghost-button empty-book-cta" onClick={onOpenBook}>
            {lang === "ja" ? "保有銘柄と過去の危機を調べる →" : "Explore holdings and past crises →"}
          </button>
        ) : null}
      </div>
      <TransmissionPreview />
    </section>
  );
}

/** Number-free sketch of the Drivers chart for the empty state: teaches how a
 * result reads (scenario move against matched events → effect on the book)
 * before the first run. Decorative only — no values, so it can never be read
 * as a forecast; hidden on phones, where the empty state stays one sentence. */
function TransmissionPreview() {
  const { lang } = useLanguage();
  const rows = [
    { label: lang === "ja" ? "市場" : "Market", shock: 30, analogs: [18, 44, 62], range: [22, 58], effect: 78 },
    { label: lang === "ja" ? "セクター" : "Sector", shock: 38, analogs: [26, 52, 70], range: [30, 64], effect: 52 },
    { label: lang === "ja" ? "マクロ" : "Macro", shock: 72, analogs: [20, 48, 66], range: [36, 62], effect: 26 }
  ];
  return (
    <figure className="tx-preview" aria-hidden="true">
      <div className="tx-preview-rows">
        {rows.map((row) => (
          <div key={row.label} className="tx-preview-row">
            <span className="tx-preview-label">{row.label}</span>
            <span className="tx-strip">
              <span className="tx-strip-axis" />
              <span
                className="tx-strip-range"
                style={{ left: `${row.range[0]}%`, width: `${row.range[1] - row.range[0]}%` }}
              />
              {row.analogs.map((pct) => (
                <span key={pct} className="tx-strip-analog" style={{ left: `${pct}%` }} />
              ))}
              <span className="tx-strip-shock" style={{ left: `${row.shock}%` }} />
            </span>
            <span className="tx-bar-track">
              <span className="tx-bar-zero" style={{ left: "100%" }} />
              <span
                className="tx-bar down"
                style={{ left: `${100 - row.effect}%`, width: `${row.effect}%` }}
              />
            </span>
          </div>
        ))}
      </div>
      <figcaption>
        {lang === "ja" ? "点は市場の変動、バーは損益への影響を示します。" : "Dots show market moves. Bars show their effect on the portfolio."}
      </figcaption>
    </figure>
  );
}
