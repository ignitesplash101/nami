import { Suspense, lazy, useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import type { AdminWealthDashboardProps } from "./AdminWealthDashboard";
import type { CustomStressPackSpec } from "./StressPackBody";
import type {
  BookProfile,
  EventReplayRow,
  EventsReplay,
  FactorMetadataMap,
  SamplePortfolio,
  SavedPortfolioRecord,
  StressPackResponse,
  StressPackScenarioRow,
  UnifiedPortfolioSelector
} from "../types";

const KnowYourBook = lazy(() =>
  import("../KnowYourBook").then((m) => ({ default: m.KnowYourBook }))
);
const AdminWealthDashboard = lazy(() =>
  import("./AdminWealthDashboard").then((m) => ({ default: m.AdminWealthDashboard }))
);

export function BookArea({
  active = true,
  ready = true,
  selectedPortfolio,
  savedPortfolio,
  isCustomBook,
  customName,
  customBenchmark,
  profile,
  replay,
  stressPack,
  profileBusy,
  replayBusy,
  stressPackBusy,
  onProfile,
  onReplay,
  onStressPack,
  unavailableReason,
  factorMeta,
  nav = null,
  currency = "USD",
  canCustomPortfolio = false,
  customHoldings = null,
  onSeedFromEvent,
  onSeedFromStressPack,
  onOpenOptimize,
  adminWealth,
  headingOverride,
  mcSelector = null,
  samplePortfolios = [],
  onForbidden
}: {
  active?: boolean;
  ready?: boolean;
  selectedPortfolio?: SamplePortfolio;
  savedPortfolio?: SavedPortfolioRecord | null;
  isCustomBook: boolean;
  customName: string;
  customBenchmark?: string;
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
  customHoldings?: Record<string, number> | null;
  onSeedFromEvent?: (event: EventReplayRow) => void;
  onSeedFromStressPack?: (row: StressPackScenarioRow) => void;
  onOpenOptimize?: () => void;
  adminWealth?: AdminWealthDashboardProps | null;
  headingOverride?: string;
  mcSelector?: UnifiedPortfolioSelector | null;
  samplePortfolios?: SamplePortfolio[];
  onForbidden?: () => void;
}) {
  const { lang, ja, t } = useLanguage();
  const activeGroup = adminWealth?.activeGroup ?? null;
  const isSavedBook = Boolean(savedPortfolio);
  const jaPort =
    !activeGroup && !isCustomBook && !isSavedBook && selectedPortfolio && lang === "ja"
      ? ja?.portfolios[selectedPortfolio.key]
      : undefined;
  const name = activeGroup
    ? activeGroup.name
    : isSavedBook
      ? savedPortfolio?.name ?? "—"
      : isCustomBook
        ? customName || (lang === "ja" ? "カスタム・ポートフォリオ" : "Custom book")
        : jaPort?.name ?? selectedPortfolio?.name ?? "—";
  const description = activeGroup
    ? activeGroup.description ||
      (lang === "ja"
        ? "動的統合ポートフォリオ・グループ"
        : "Dynamic consolidated portfolio group.")
    : isSavedBook
      ? savedPortfolio?.description ||
        (lang === "ja"
          ? "保存済みの管理者ポートフォリオ（サイドバーまたはLibraryで編集できます）。"
          : "Saved admin portfolio — edit holdings or snapshots from the sidebar or Library.")
      : isCustomBook
        ? lang === "ja"
          ? "カスタム保有銘柄 — サイドバーのポートフォリオ設定から編集できます。"
          : "Your custom holdings — edit them in the portfolio setup."
        : jaPort?.description ?? selectedPortfolio?.description ?? "";
  const benchmark = activeGroup
    ? activeGroup.benchmark ?? null
    : isSavedBook
      ? savedPortfolio?.benchmark ?? null
      : isCustomBook
        ? customBenchmark?.trim() || null
        : selectedPortfolio?.benchmark ?? null;

  const [detailsOpen, setDetailsOpen] = useState(false);
  const [detailsVisited, setDetailsVisited] = useState(false);
  const showProfile = ready && active && (!adminWealth || detailsOpen);
  const customHoldingsSig = isCustomBook
    ? Object.entries(customHoldings ?? {})
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([k, v]) => `${k}:${v}`)
        .join(",")
    : "";
  const bookSig = activeGroup
    ? `group:${activeGroup.id}:${activeGroup.updated_at ?? ""}`
    : isSavedBook
      ? `saved:${savedPortfolio?.id ?? ""}:${savedPortfolio?.updated_at ?? ""}`
      : isCustomBook
        ? `custom:${customName}:${customHoldingsSig}`
        : `sample:${selectedPortfolio?.key ?? ""}`;
  const autoRequestedRef = useRef<string | null>(null);
  useEffect(() => {
    if (!showProfile || unavailableReason || profile) return;
    if (!activeGroup && !isCustomBook && !isSavedBook && !selectedPortfolio) return;
    if (autoRequestedRef.current === bookSig) return;
    autoRequestedRef.current = bookSig;
    onProfile();
  }, [
    bookSig,
    showProfile,
    unavailableReason,
    profile,
    activeGroup,
    isCustomBook,
    isSavedBook,
    selectedPortfolio,
    onProfile
  ]);
  const heading = headingOverride ?? t("Your book");
  const pending = <p role="status" className="muted">{lang === "ja" ? "読み込み中…" : "Loading portfolio…"}</p>;
  // A saved default can replace the sample during sign-in. Wait to mount its analytics.
  if (!ready) return pending;
  const analytics = (
    <Suspense fallback={pending}>
      <KnowYourBook
        bookName={name}
        bookDescription={description}
        benchmark={benchmark}
        profile={profile}
        replay={replay}
        stressPack={stressPack ?? null}
        profileBusy={profileBusy}
        replayBusy={replayBusy}
        stressPackBusy={stressPackBusy}
        onProfile={onProfile}
        onReplay={onReplay}
        onStressPack={onStressPack}
        unavailableReason={unavailableReason}
        factorMeta={factorMeta}
        nav={nav}
        currency={currency}
        canCustomPortfolio={canCustomPortfolio}
        onSeedFromEvent={onSeedFromEvent}
        onSeedFromStressPack={onSeedFromStressPack}
        onOpenOptimize={onOpenOptimize}
        mcSelector={mcSelector}
        mcSampleKey={!isSavedBook && !isCustomBook && !activeGroup ? selectedPortfolio?.key ?? null : null}
        mcBaseHoldings={isCustomBook ? customHoldings : selectedPortfolio?.holdings ?? null}
        samplePortfolios={samplePortfolios}
        onForbidden={onForbidden}
      />
    </Suspense>
  );
  return (
    <section className="book-area" aria-label={heading}>
      <h2 className="visually-hidden">{heading}</h2>
      {adminWealth ? (
        <Suspense fallback={pending}>
          <AdminWealthDashboard {...adminWealth} />
        </Suspense>
      ) : null}
      {adminWealth ? (
        <details
          className="overview-secondary-details"
          onToggle={(event) => {
            const open = event.currentTarget.open;
            setDetailsOpen(open);
            if (open) setDetailsVisited(true);
          }}
        >
          <summary className="overview-secondary-summary">
            <span>
              {lang === "ja"
                ? "ファクター感応度・過去の危機リプレイ・ストレステスト一覧"
                : "Factor exposures, historical crisis replay & Stress Pack"}
            </span>
            <span className="muted">
              {benchmark ? `${lang === "ja" ? "ベンチマーク" : "Benchmark"}: ${benchmark}` : ""}
            </span>
          </summary>
          {detailsVisited && <div className="overview-secondary-body">{analytics}</div>}
        </details>
      ) : analytics}
    </section>
  );
}
