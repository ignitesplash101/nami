import { ArrowUpRight, Download, RotateCcw, Search, Sparkles, Wand2 } from "lucide-react";
import { Suspense, lazy, useEffect, useMemo, useRef, useState } from "react";
import { completeShocks } from "./api";
import {
  bookExposureSortMagnitude,
  buildBookProfileRows,
  formatCurrency,
  formatPercent,
  formatSignedCurrency,
  signedPercent
} from "./charts";
import { ChoiceGroup } from "./ChoiceGroup";
import { GLOSSARY } from "./copy/glossary";
import { InfoTip } from "./copy/InfoTip";
import { csvFilename, downloadCsv } from "./csv";
import { factorDisplayName, factorUnit, formatFactorShock } from "./factors";
import { FullscreenButton } from "./FullscreenButton";
import { useLanguage } from "./i18n";
import { StressPackBody } from "./panels/StressPackBody";
import type { CustomStressPackSpec } from "./panels/StressPackBody";
import { TableScroll } from "./TableScroll";
import type {
  BookProfile,
  EventReplayRow,
  EventsReplay,
  FactorMetadataMap,
  SamplePortfolio,
  ShockCompletionResponse,
  StressPackResponse,
  StressPackScenarioRow,
  UnifiedPortfolioSelector
} from "./types";
import { useFullscreen } from "./useFullscreen";

const MonteCarloStudio = lazy(() =>
  import("./panels/MonteCarloStudio").then((m) => ({ default: m.MonteCarloStudio }))
);

type BookTab = "profile" | "stressPack" | "events" | "sandbox" | "monteCarlo";

const SANDBOX_PRESETS: Array<{ key: string; label: string; shocks: Record<string, number> }> = [
  { key: "crash", label: "Equity Crash", shocks: { SPY: -0.15, XLK: -0.2, VIX: 0.5, HYG: -0.08 } },
  { key: "rates", label: "Rates Surge", shocks: { TNX: 0.01, XLK: -0.12, XLRE: -0.14, HYG: -0.06 } },
  { key: "oil", label: "Oil & Inflation", shocks: { OIL: 0.3, TNX: 0.006, SPY: -0.08, XLE: 0.14 } },
  { key: "flight", label: "Flight to Quality", shocks: { SPY: -0.12, GLD: 0.1, SHY: 0.02, HYG: -0.1 } }
];

/** The pre-run "know this book" card: free engine-only analytics (book profile,
 * all-events replay with search/tag filtering, and instant client-side factor
 * stress sandbox using the profiled portfolio betas). */
export function KnowYourBook({
  bookName,
  bookDescription,
  benchmark,
  profile,
  replay,
  stressPack = null,
  profileBusy,
  replayBusy,
  stressPackBusy = false,
  onProfile,
  onReplay,
  onStressPack,
  unavailableReason,
  factorMeta,
  nav = null,
  currency = "USD",
  canCustomPortfolio = false,
  onSeedFromEvent,
  onSeedFromStressPack,
  onOpenOptimize,
  mcSelector = null,
  mcSampleKey = null,
  mcBaseHoldings = null,
  samplePortfolios = [],
  onForbidden
}: {
  bookName?: string;
  bookDescription?: string;
  benchmark?: string | null;
  profile: BookProfile | null;
  replay: EventsReplay | null;
  stressPack?: StressPackResponse | null;
  profileBusy: boolean;
  replayBusy: boolean;
  stressPackBusy?: boolean;
  onProfile: () => void;
  onReplay: () => void;
  onStressPack?: (customOverride?: CustomStressPackSpec) => void;
  unavailableReason: string | null;
  factorMeta: FactorMetadataMap;
  nav?: number | null;
  currency?: string;
  canCustomPortfolio?: boolean;
  onSeedFromEvent?: (event: EventReplayRow) => void;
  onSeedFromStressPack?: (row: StressPackScenarioRow) => void;
  onOpenOptimize?: () => void;
  mcSelector?: UnifiedPortfolioSelector | null;
  mcSampleKey?: string | null;
  mcBaseHoldings?: Record<string, number> | null;
  samplePortfolios?: SamplePortfolio[];
  onForbidden?: () => void;
}) {
  const { lang, t } = useLanguage();
  const [tab, setTab] = useState<BookTab>("profile");
  const busy = tab === "events" ? replayBusy : profileBusy;
  const hasData =
    tab === "stressPack" || tab === "monteCarlo"
      ? true
      : tab === "events"
        ? replay != null
        : profile != null;
  const fetchActive = tab === "events" ? onReplay : onProfile;
  const ctaLabel =
    tab === "events" ? t("Replay every historical event") : t("Profile this book");
  const ref = useRef<HTMLElement>(null);
  const fs = useFullscreen(ref, { surface: "book analytics" });

  return (
    <section
      className="result-card know-book fullscreen-surface"
      ref={ref}
      aria-label={lang === "ja" ? "このポートフォリオを分析" : "Understand this book"}
    >
      {bookName ? (
        <div className="book-context">
          <div className="book-context-identity">
            <span className="eyebrow">{t("Current book")}</span>
            <strong>{bookName}</strong>
          </div>
          {bookDescription ? (
            <p className="muted book-context-description">{bookDescription}</p>
          ) : null}
          {benchmark ? (
            <p className="muted book-context-benchmark">
              {t("Benchmark:")} <code>{benchmark}</code>
            </p>
          ) : null}
          {canCustomPortfolio && onOpenOptimize ? (
            <button
              type="button"
              className="ghost-button book-optimize-bridge"
              onClick={onOpenOptimize}
            >
              <Wand2 size={14} aria-hidden="true" />
              <span>{lang === "ja" ? "このブックを最適化 →" : "Optimize this book →"}</span>
            </button>
          ) : null}
        </div>
      ) : null}
      <div className="card-heading">
        <div>
          <p className="eyebrow">{t("Free, no LLM")}</p>
          <h3>{t("Pre-run analytics")}</h3>
          <p className="muted card-subtitle">{t("Pure engine math, no LLM call.")}</p>
        </div>
        <div className="card-heading-actions">
          <ChoiceGroup<BookTab>
            ariaLabel={lang === "ja" ? "事前分析メニュー" : "Pre-run analytic"}
            className="segmented"
            value={tab}
            onChange={setTab}
            options={[
              { key: "profile", label: t("Book profile") },
              { key: "events", label: t("Event replay") },
              { key: "sandbox", label: t("Stress sandbox") },
              { key: "stressPack", label: t("Stress pack") },
              { key: "monteCarlo", label: lang === "ja" ? "モンテカルロ" : "Monte Carlo" }
            ]}
          />
          <FullscreenButton controller={fs} surface="book analytics" />
        </div>
      </div>

      {!hasData ? (
        <div className="know-book-cta">
          <button
            type="button"
            className="ghost-button"
            onClick={fetchActive}
            disabled={busy || Boolean(unavailableReason)}
          >
            {busy && tab === "events"
              ? t("Loading historical events…")
              : busy
                ? t("Computing…")
                : ctaLabel}
          </button>
          {tab === "sandbox" ? (
            <span className="field-note">
              {t(
                "Run Book profile first to load this portfolio's factor betas for instant stress testing."
              )}
            </span>
          ) : null}
          {unavailableReason ? <span className="field-note">{unavailableReason}</span> : null}
          {tab === "events" && replayBusy ? (
            <span className="field-note">
              {lang === "ja"
                ? "初回ロードは1〜2分かかることがあります。2回目以降は共有キャッシュを再利用します。"
                : "The first load can take a couple of minutes. Later replays reuse the shared cache."}
            </span>
          ) : null}
        </div>
      ) : null}

      {tab === "profile" && profile ? (
        <ProfileBody profile={profile} bookName={bookName} factorMeta={factorMeta} />
      ) : null}
      {tab === "stressPack" ? (
        <StressPackBody
          bookName={bookName}
          pack={stressPack}
          busy={stressPackBusy}
          unavailableReason={unavailableReason}
          factorMeta={factorMeta}
          nav={nav}
          currency={currency}
          canCustomPortfolio={canCustomPortfolio}
          onRunActiveBook={() => onStressPack?.()}
          onRunCustomHoldings={(spec) => onStressPack?.(spec)}
          onSeedScenario={onSeedFromStressPack}
        />
      ) : null}
      {tab === "events" && replay ? (
        <EventsBody replay={replay} bookName={bookName} onSeedFromEvent={onSeedFromEvent} />
      ) : null}
      {tab === "sandbox" && profile ? (
        <SandboxBody profile={profile} factorMeta={factorMeta} nav={nav} currency={currency} />
      ) : null}
      {tab === "monteCarlo" ? (
        <Suspense fallback={null}>
          <MonteCarloStudio
            selector={mcSelector}
            samplePortfolioKey={mcSampleKey}
            baseHoldings={mcBaseHoldings}
            samplePortfolios={samplePortfolios}
            activeBookLabel={bookName || (lang === "ja" ? "現在のブック" : "Active portfolio")}
            currency={currency}
            initialNav={nav}
            isAdmin={canCustomPortfolio}
            unavailableReason={unavailableReason}
            onForbidden={onForbidden}
          />
        </Suspense>
      ) : null}
    </section>
  );
}

function ProfileBody({
  profile,
  bookName,
  factorMeta
}: {
  profile: BookProfile;
  bookName?: string;
  factorMeta: FactorMetadataMap;
}) {
  const { lang, ja, t } = useLanguage();
  const rows = useMemo(
    () =>
      buildBookProfileRows(
        profile.factor_exposures,
        (key) => {
          const jaFactor = lang === "ja" ? ja?.factors[key] : undefined;
          return jaFactor ? `${jaFactor.full} (${key})` : factorDisplayName(factorMeta, key);
        },
        10
      ),
    [profile.factor_exposures, lang, ja, factorMeta]
  );
  const maxAbs = useMemo(
    () => Math.max(...rows.map((row) => bookExposureSortMagnitude(row.key, row.exposure)), 1e-9),
    [rows]
  );
  const betaGlossary = (lang === "ja" && ja?.glossary.portfolioBeta) || GLOSSARY.portfolioBeta;
  const r2Glossary = (lang === "ja" && ja?.glossary.rSquaredAdj) || GLOSSARY.rSquaredAdj;
  const idioGlossary = (lang === "ja" && ja?.glossary.idioVolWeekly) || GLOSSARY.idioVolWeekly;
  const displayBookName = bookName || profile.portfolio_name;
  return (
    <div
      className="know-book-body book-profile-layout"
      aria-label={lang === "ja" ? "ブック分析" : "Book profile"}
    >
      <div className="book-profile-summary">
        <p className="muted book-profile-asof">
          {lang === "ja"
            ? `${displayBookName} · 基準日 ${profile.as_of} · ${profile.n_factors} ファクター`
            : `${displayBookName} · as of ${profile.as_of} · ${profile.n_factors} factors`}
        </p>
        <div className="exposure-axis-row" aria-hidden="true">
          <div className="exposure-axis-legend">
            <span>{lang === "ja" ? "← 負（−）" : "← Negative (−)"}</span>
            <span>0</span>
            <span>{lang === "ja" ? "正（+）→" : "Positive (+) →"}</span>
          </div>
        </div>
        <div
          className="exposure-bars"
          role="list"
          aria-label={lang === "ja" ? "ポートフォリオのファクター感応度" : "Portfolio factor exposures"}
        >
          {rows.map((row) => {
            const isYield = factorUnit(factorMeta, row.key) === "yield_change";
            const mag = bookExposureSortMagnitude(row.key, row.exposure);
            const halfPct = Math.min(50, (mag / maxAbs) * 50);
            const isNeg = row.exposure < 0;
            const sign = row.exposure > 0 ? "+" : isNeg ? "−" : "";
            const valText = isYield
              ? `${sign}${Math.abs(row.exposure).toFixed(2)}% / +100bp`
              : `${sign}${Math.abs(row.exposure).toFixed(2)}`;
            const dirLabel = isNeg
              ? lang === "ja"
                ? "負の感応度"
                : "negative sensitivity"
              : row.exposure > 0
                ? lang === "ja"
                  ? "正の感応度"
                  : "positive sensitivity"
                : lang === "ja"
                  ? "中立"
                  : "neutral";
            return (
              <div
                key={row.key}
                className="exposure-bar-row"
                role="listitem"
                aria-label={`${row.label}: ${valText} (${dirLabel})`}
              >
                <span className="exposure-bar-label">{row.label}</span>
                <span className="exposure-bar-track" aria-hidden="true">
                  <span className="exposure-bar-zero" />
                  <span
                    className={`exposure-bar-fill ${isNeg ? "neg" : "pos"}`}
                    style={
                      isNeg
                        ? { right: "50%", width: `${halfPct}%` }
                        : { left: "50%", width: `${halfPct}%` }
                    }
                  />
                </span>
                <span className={`exposure-bar-value ${isNeg ? "neg" : row.exposure > 0 ? "pos" : ""}`}>
                  {valText}
                </span>
              </div>
            );
          })}
        </div>
        <p className="hint">
          {lang === "ja"
            ? `各ファクター感応度（株式・マクロは+1%あたり、金利TNXは+100bpsあたり・同等変動幅で上位 ${rows.length} / ${profile.n_factors} を表示）`
            : `Sensitivity per +1% factor move (yields per +100 bps; top ${rows.length} of ${profile.n_factors} ranked on comparable move scale)`}
          <InfoTip label="About portfolio beta">
            {betaGlossary.detail} ±{formatPercent(profile.idio_band_weekly)}{" "}
            {lang === "ja"
              ? "（週次固有リスク分散フロア — 信頼区間ではありません）"
              : "weekly idio — a dispersion floor, not a confidence interval."}
          </InfoTip>
        </p>
      </div>
      <div className="book-profile-diagnostics">
        <TableScroll>
          <table>
            <thead>
              <tr>
                <th>{t("Ticker")}</th>
                <th className="num">{t("Weight")}</th>
                <th className="num">
                  R² adj
                  <InfoTip label="About adjusted R-squared">{r2Glossary.plain}</InfoTip>
                </th>
                <th className="num">{lang === "ja" ? "週数" : "Weeks"}</th>
                <th className="num">
                  {lang === "ja" ? "固有ボラ(週)" : "Idio vol (wk)"}
                  <InfoTip label="About idiosyncratic volatility">{idioGlossary.plain}</InfoTip>
                </th>
              </tr>
            </thead>
            <tbody>
              {profile.per_name.map((row) => (
                <tr key={row.ticker}>
                  <td>{row.ticker}</td>
                  <td className="num">{formatPercent(row.weight, 1)}</td>
                  <td className="num">{row.r2_adj != null ? row.r2_adj.toFixed(2) : "—"}</td>
                  <td className="num">{row.n_obs ?? "—"}</td>
                  <td className="num">
                    {row.idio_vol_weekly != null ? formatPercent(row.idio_vol_weekly) : "—"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </TableScroll>
      </div>
    </div>
  );
}

function SandboxBody({
  profile,
  factorMeta,
  nav,
  currency = "USD"
}: {
  profile: BookProfile;
  factorMeta: FactorMetadataMap;
  nav: number | null;
  currency?: string;
}) {
  const { lang, ja, t } = useLanguage();
  const topFactors = useMemo(
    () =>
      buildBookProfileRows(
        profile.factor_exposures,
        (key) => {
          const jaFactor = lang === "ja" ? ja?.factors[key] : undefined;
          return jaFactor ? `${jaFactor.short} (${key})` : factorDisplayName(factorMeta, key, "short");
        },
        8
      ),
    [profile.factor_exposures, factorMeta, lang, ja]
  );
  const [shocks, setShocks] = useState<Record<string, number>>({});
  const [completion, setCompletion] = useState<ShockCompletionResponse | null>(null);
  const [completing, setCompleting] = useState(false);
  const [completeError, setCompleteError] = useState<string | null>(null);
  const completeGenRef = useRef(0);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      completeGenRef.current += 1;
    };
  }, []);
  useEffect(() => {
    completeGenRef.current += 1;
    setCompleting(false);
  }, [profile]);

  const totalPnl = useMemo(() => {
    let sum = 0;
    for (const [key, shock] of Object.entries(shocks)) {
      const beta = profile.factor_exposures[key] ?? 0;
      sum += beta * shock;
    }
    return sum;
  }, [shocks, profile.factor_exposures]);

  const completionSplit = useMemo(() => {
    if (!completion) return null;
    let stated = 0;
    let implied = 0;
    for (const [key, shock] of Object.entries(shocks)) {
      const beta = profile.factor_exposures[key] ?? 0;
      if (Object.prototype.hasOwnProperty.call(completion.anchors, key)) {
        stated += beta * shock;
      } else {
        implied += beta * shock;
      }
    }
    return { stated, implied };
  }, [completion, shocks, profile.factor_exposures]);

  const activeKeys = useMemo(() => {
    const keys = new Set(topFactors.map((row) => row.key));
    for (const key of Object.keys(shocks)) {
      if (key in profile.factor_exposures) keys.add(key);
    }
    return Array.from(keys);
  }, [topFactors, shocks, profile.factor_exposures]);

  const hasShocks = Object.values(shocks).some((v) => Math.abs(v) > 1e-6);
  const tone = totalPnl < 0 ? "down" : totalPnl > 0 ? "up" : "";

  async function handleCompleteCorrelated() {
    const anchors: Record<string, number> = {};
    for (const [k, v] of Object.entries(shocks)) {
      if (Math.abs(v) > 1e-6) anchors[k] = v;
    }
    if (!Object.keys(anchors).length) return;
    const gen = ++completeGenRef.current;
    setCompleting(true);
    setCompleteError(null);
    try {
      const resp = await completeShocks({
        anchors,
        horizon_weeks: 4,
        as_of_date: profile.as_of,
        exposures: profile.factor_exposures
      });
      if (!mountedRef.current || completeGenRef.current !== gen) return;
      setCompletion(resp);
      // Retain low-vol factor moves (SHY, TNX in bps) rather than dropping <0.5%.
      const next: Record<string, number> = {};
      for (const [k, v] of Object.entries(resp.completed_shocks)) {
        if (!(k in profile.factor_exposures) || Math.abs(v) < 1e-4) continue;
        const unit = factorUnit(factorMeta, k);
        if (unit === "yield_change") {
          const roundedBps = Math.round((v * 10_000) / 5) * 5;
          if (roundedBps !== 0) next[k] = roundedBps / 10_000;
        } else {
          const rounded = Math.round(v * 1000) / 1000;
          if (Math.abs(rounded) >= 1e-4) next[k] = rounded;
        }
      }
      setShocks(next);
    } catch (exc) {
      if (!mountedRef.current || completeGenRef.current !== gen) return;
      setCompleteError(exc instanceof Error ? exc.message : String(exc));
    } finally {
      if (mountedRef.current && completeGenRef.current === gen) setCompleting(false);
    }
  }

  return (
    <div className="know-book-body sandbox-body" aria-label={t("Instant factor stress sandbox")}>
      <div className="sandbox-head">
        <div>
          <h4>{t("Instant factor stress sandbox")}</h4>
          <p className="muted">
            {t(
              "Dial hypothetical shocks against this book's estimated factor betas. Zero LLM calls, unbanded inputs."
            )}
          </p>
        </div>
        <div className="sandbox-readout">
          <span className="sandbox-readout-label">{t("Estimated factor P&L")}</span>
          <strong className={`sandbox-readout-value ${tone}`}>{signedPercent(totalPnl)}</strong>
          {nav != null ? (
            <span className="muted">
              {formatSignedCurrency(totalPnl * nav, currency)} →{" "}
              {formatCurrency(nav * (1 + totalPnl), currency)}
            </span>
          ) : null}
          {completion && completionSplit ? (
            <span className="sandbox-readout-split">
              <span>
                {t("Stated")}{" "}
                <strong
                  className={
                    completionSplit.stated < 0 ? "down" : completionSplit.stated > 0 ? "up" : ""
                  }
                >
                  {signedPercent(completionSplit.stated, 1)}
                </strong>
              </span>
              {" · "}
              <span>
                {t("Implied")}{" "}
                <strong
                  className={
                    completionSplit.implied < 0 ? "down" : completionSplit.implied > 0 ? "up" : ""
                  }
                >
                  {signedPercent(completionSplit.implied, 1)}
                </strong>
              </span>
            </span>
          ) : null}
          {completion ? (
            <span className={`plausibility-pill is-${completion.plausibility_band}`}>
              {lang === "ja"
                ? completion.plausibility_band === "typical"
                  ? "通常レンジ"
                  : completion.plausibility_band === "stressed"
                    ? "ストレス圏"
                    : completion.plausibility_band === "extreme"
                      ? "極端イベント"
                      : "テール領域"
                : completion.plausibility_band}{" "}
              · d = {completion.mahalanobis_distance.toFixed(1)} ·{" "}
              {completion.student_t_tail_prob != null ? "p(t₅)" : "p"}{" "}
              {(completion.student_t_tail_prob ?? completion.chi2_tail_prob) < 0.001
                ? "<0.1%"
                : formatPercent(
                    completion.student_t_tail_prob ?? completion.chi2_tail_prob,
                    1
                  )}
            </span>
          ) : null}
        </div>
      </div>

      <div className="sandbox-presets">
        {SANDBOX_PRESETS.map((preset) => (
          <button
            key={preset.key}
            type="button"
            className="ghost-button sandbox-preset-btn"
            onClick={() => {
              setShocks({ ...preset.shocks });
              setCompletion(null);
              setCompleteError(null);
            }}
          >
            {t(preset.label)}
          </button>
        ))}
        {hasShocks ? (
          <>
            <button
              type="button"
              className="ghost-button sandbox-preset-btn sandbox-complete-btn"
              onClick={() => void handleCompleteCorrelated()}
              disabled={completing}
            >
              <Sparkles size={13} aria-hidden="true" />{" "}
              {completing ? t("Completing…") : t("Complete correlated factors")}
            </button>
            <button
              type="button"
              className="ghost-button sandbox-preset-btn"
              onClick={() => {
                setShocks({});
                setCompletion(null);
                setCompleteError(null);
              }}
            >
              <RotateCcw size={13} aria-hidden="true" /> {t("Clear shocks")}
            </button>
          </>
        ) : null}
      </div>
      {completeError ? <p className="field-note stress-pack-error">{completeError}</p> : null}
      {completion?.tensioned_shocks && completion.tensioned_shocks.length > 0 ? (
        <div className="coherence-implied">
          <span className="coherence-implied-label">
            {t("Largest conditional tensions (proposed vs. covariance-implied):")}
          </span>
          <div className="coherence-implied-chips">
            {completion.tensioned_shocks.slice(0, 5).map((item) => {
              const jaF = lang === "ja" ? ja?.factors[item.factor] : undefined;
              const fLabel = jaF
                ? `${jaF.short} (${item.factor})`
                : factorDisplayName(factorMeta, item.factor, "short");
              return (
                <span key={item.factor} className="stress-pack-driver-chip">
                  {fLabel} {formatFactorShock(item.factor, item.proposed_shock, factorMeta, 1)}{" "}
                  {lang === "ja" ? "vs 推計" : "vs"}{" "}
                  {formatFactorShock(item.factor, item.conditional_expected, factorMeta, 1)} (
                  <strong className="coherence-tension-z">
                    {item.conditional_z > 0 ? "+" : ""}
                    {item.conditional_z.toFixed(1)}σ
                  </strong>
                  )
                </span>
              );
            })}
          </div>
        </div>
      ) : null}

      <div className="sandbox-grid">
        {activeKeys.map((key) => {
          const beta = profile.factor_exposures[key] ?? 0;
          const shock = shocks[key] ?? 0;
          const contrib = beta * shock;
          const jaFactor = lang === "ja" ? ja?.factors[key] : undefined;
          const label = jaFactor
            ? `${jaFactor.short} (${key})`
            : factorDisplayName(factorMeta, key, "short");
          const unit = factorUnit(factorMeta, key);
          const isBps = unit === "yield_change";
          const isHighVolMacro = key === "VIX" || key === "OIL";
          const isShy = key === "SHY";
          const sliderMin = isBps ? -200 : isShy ? -5 : isHighVolMacro ? -50 : -40;
          const sliderMax = isBps ? 200 : isShy ? 5 : isHighVolMacro ? 100 : 40;
          const sliderStep = isBps ? 5 : 0.1;
          const sliderValue = isBps ? Math.round(shock * 10_000) : Number((shock * 100).toFixed(1));
          const isActive = Math.abs(shock) > 1e-6;
          const origin: "anchor" | "implied" | null =
            completion && isActive
              ? Object.prototype.hasOwnProperty.call(completion.anchors, key)
                ? "anchor"
                : "implied"
              : null;
          return (
            <div
              key={key}
              className={`sandbox-row${isActive ? " is-active" : ""}${
                origin ? ` is-${origin}` : ""
              }`}
            >
              <div className="sandbox-row-top">
                <span className="sandbox-factor-name">{label}</span>
                <span className="sandbox-row-tags">
                  {origin ? (
                    <span className={`sandbox-origin-badge is-${origin}`}>
                      {origin === "anchor" ? t("You set") : t("Implied")}
                    </span>
                  ) : null}
                  <span className="sandbox-factor-meta">β {beta.toFixed(2)}</span>
                </span>
              </div>
              <input
                type="range"
                min={sliderMin}
                max={sliderMax}
                step={sliderStep}
                value={sliderValue}
                aria-label={`${label} shock ${isBps ? "bps" : "percent"}`}
                onChange={(event) => {
                  const raw = Number(event.target.value);
                  setShocks((prev) => ({
                    ...prev,
                    [key]: isBps ? raw / 10_000 : raw / 100
                  }));
                  setCompletion(null);
                  setCompleteError(null);
                }}
              />
              <div className="sandbox-row-bottom">
                <span>
                  {t("Shock")}: <strong>{formatFactorShock(key, shock, factorMeta, 2)}</strong>
                </span>
                <span className={contrib < 0 ? "loss" : contrib > 0 ? "gain" : "muted"}>
                  {signedPercent(contrib)}
                </span>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}

function EventsBody({
  replay,
  bookName,
  onSeedFromEvent
}: {
  replay: EventsReplay;
  bookName?: string;
  onSeedFromEvent?: (event: EventReplayRow) => void;
}) {
  const { lang, ja, t } = useLanguage();
  const [activeTag, setActiveTag] = useState<string>("__all__");
  const [query, setQuery] = useState("");

  const allTags = useMemo(() => {
    const set = new Set<string>();
    for (const row of replay.per_event) {
      for (const tag of row.tags) set.add(tag);
    }
    return Array.from(set).sort();
  }, [replay.per_event]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return replay.per_event.filter((row) => {
      if (activeTag !== "__all__" && !row.tags.includes(activeTag)) return false;
      if (!q) return true;
      return (
        row.name.toLowerCase().includes(q) ||
        (ja?.events[row.event_id] ?? "").toLowerCase().includes(q) ||
        row.event_id.toLowerCase().includes(q) ||
        row.tags.some((tag) => `${tag} ${ja?.tags[tag] ?? ""}`.toLowerCase().includes(q))
      );
    });
  }, [replay.per_event, activeTag, query, ja]);

  const exportCsv = () =>
    downloadCsv(
      csvFilename(replay.portfolio_name, "all-events", replay.as_of, "events-replay"),
      ["event", "start", "end", "days", "modeled_pnl", "factors_covered", "tags"],
      filtered.map((row) => [
        row.name,
        row.start_date,
        row.end_date,
        row.window_calendar_days,
        row.replay_pnl,
        row.n_factors_covered,
        row.tags.join("|")
      ])
    );

  const { lo, span } = useMemo(() => {
    const values = replay.per_event.map((row) => row.replay_pnl).filter(Number.isFinite);
    const minVal = Math.min(0, ...values);
    const maxVal = Math.max(0, ...values);
    return { lo: minVal, span: maxVal - minVal || 1 };
  }, [replay.per_event]);
  const pctOf = (value: number) => ((value - lo) / span) * 100;
  const zeroPct = pctOf(0);

  const displayBookName = bookName || replay.portfolio_name;
  return (
    <div
      className="know-book-body events-replay"
      aria-label={lang === "ja" ? "歴史イベント再現" : "Historical event replay"}
    >
      <div className="know-book-subhead">
        <p className="muted book-profile-asof">
          {filtered.length}/{replay.per_event.length}{" "}
          {lang === "ja"
            ? `件の歴史イベント × ${displayBookName} · ${replay.as_of} 時点（損失が大きい順）`
            : `historical events × ${displayBookName} · as of ${replay.as_of}, worst first`}
        </p>
        <button
          type="button"
          className="ghost-button table-export-btn"
          onClick={exportCsv}
          aria-label={lang === "ja" ? "イベント再現結果をCSVで書き出し" : "Export event replay as CSV"}
          title={lang === "ja" ? "イベント再現結果をCSVで書き出し" : "Export event replay as CSV"}
        >
          <Download size={13} /> CSV
        </button>
      </div>

      <div className="events-filter-bar">
        <label className="events-search">
          <Search size={14} aria-hidden="true" />
          <input
            type="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder={t("Filter events by keyword…")}
            aria-label={t("Filter events by keyword…")}
          />
        </label>
        {allTags.length ? (
          <div className="events-tag-strip" role="group" aria-label={t("Event tags")}>
            <button
              type="button"
              className={`events-tag-pill${activeTag === "__all__" ? " is-active" : ""}`}
              onClick={() => setActiveTag("__all__")}
            >
              {t("All tags")}
            </button>
            {allTags.map((tag) => (
              <button
                key={tag}
                type="button"
                className={`events-tag-pill${activeTag === tag ? " is-active" : ""}`}
                onClick={() => setActiveTag(activeTag === tag ? "__all__" : tag)}
              >
                {lang === "ja" && ja?.tags[tag] ? ja.tags[tag] : tag}
              </button>
            ))}
          </div>
        ) : null}
      </div>

      <TableScroll>
        <table>
          <thead>
            <tr>
              <th>{t("Event")}</th>
              <th>{t("Window")}</th>
              <th className="num">{t("Days")}</th>
              <th className="num">{t("Modeled P&L")}</th>
              <th className="num">{t("Coverage")}</th>
              {onSeedFromEvent ? <th /> : null}
            </tr>
          </thead>
          <tbody>
            {filtered.length === 0 ? (
              <tr>
                <td colSpan={onSeedFromEvent ? 7 : 6} className="muted">
                  {lang === "ja" ? "条件に一致するイベントはありません。" : "No events match this filter."}
                </td>
              </tr>
            ) : null}
            {filtered.map((row) => (
              <tr key={row.event_id}>
                <td>{lang === "ja" ? ja?.events[row.event_id] ?? row.name : row.name}</td>
                <td className="events-replay-window">
                  {row.start_date} → {row.end_date}
                </td>
                <td className="num">{row.window_calendar_days}</td>
                <td className={`num ${row.replay_pnl < 0 ? "loss" : "gain"}`}>
                  <span className="replay-pnl">
                    <span className="replay-pnl-track" aria-hidden="true">
                      <span className="replay-pnl-zero" style={{ left: `${zeroPct}%` }} />
                      {Number.isFinite(row.replay_pnl) ? (
                        <span
                          className={`replay-pnl-bar ${row.replay_pnl < 0 ? "down" : "up"}`}
                          style={{
                            left: `${Math.min(zeroPct, pctOf(row.replay_pnl))}%`,
                            width: `${Math.max(Math.abs(pctOf(row.replay_pnl) - zeroPct), 0.5)}%`
                          }}
                        />
                      ) : null}
                    </span>
                    <span className="replay-pnl-value">{formatPercent(row.replay_pnl)}</span>
                  </span>
                </td>
                <td className="num">
                  {row.n_factors_covered}/{replay.n_factors}
                </td>
                {onSeedFromEvent ? (
                  <td className="num">
                    <button
                      type="button"
                      className="ghost-button event-seed-btn"
                      onClick={() => onSeedFromEvent(row)}
                      title={t("Explore similar")}
                    >
                      <ArrowUpRight size={13} aria-hidden="true" /> {t("Explore similar")}
                    </button>
                  </td>
                ) : null}
              </tr>
            ))}
          </tbody>
        </table>
      </TableScroll>
      <p className="hint">
        {lang === "ja"
          ? "各過去イベントの実現ファクター変動を現在のベータに通した試算です。ファクターモデルのみ（個別銘柄ショックなし）。バックテストや予測ではなく深刻度スクリーニングとしてご参照ください。"
          : "Each event's realized factor moves pushed through this book's current betas. Factor-model only — no idiosyncratic or periphery effects, current betas on historical windows. A severity screen, not a backtest and not a forecast."}
      </p>
    </div>
  );
}
