import { useEffect, useRef } from "react";
import { useLanguage } from "../i18n";
import { KnowYourBook } from "../KnowYourBook";
import type { CustomStressPackSpec } from "./StressPackBody";
import type {
  BookProfile,
  EventReplayRow,
  EventsReplay,
  FactorMetadataMap,
  SamplePortfolio,
  SavedPortfolioRecord,
  StressPackResponse,
  StressPackScenarioRow
} from "../types";

export function BookArea({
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
  onOpenOptimize
}: {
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
}) {
  const { lang, ja, t } = useLanguage();
  const isSavedBook = Boolean(savedPortfolio);
  const jaPort =
    !isCustomBook && !isSavedBook && selectedPortfolio && lang === "ja"
      ? ja?.portfolios[selectedPortfolio.key]
      : undefined;
  const name = isSavedBook
    ? savedPortfolio?.name ?? "—"
    : isCustomBook
      ? customName || (lang === "ja" ? "カスタム・ポートフォリオ" : "Custom book")
      : jaPort?.name ?? selectedPortfolio?.name ?? "—";
  const description = isSavedBook
    ? savedPortfolio?.description ||
      (lang === "ja"
        ? "保存済みの管理者ポートフォリオ（サイドバーまたはLibraryで編集できます）。"
        : "Saved admin portfolio — edit holdings or snapshots from the sidebar or Library.")
    : isCustomBook
      ? lang === "ja"
        ? "カスタム保有銘柄 — サイドバーのポートフォリオ設定から編集できます。"
        : "Your custom holdings — edit them in the portfolio setup."
      : jaPort?.description ?? selectedPortfolio?.description ?? "";
  const benchmark = isSavedBook
    ? savedPortfolio?.benchmark ?? null
    : isCustomBook
      ? customBenchmark?.trim() || null
      : selectedPortfolio?.benchmark ?? null;

  // Seamless UX: auto-load Book profile the first time the user lands on Your book
  // (or switches books / edits custom holdings while here), so they never stare at an empty shell.
  const customHoldingsSig = isCustomBook
    ? Object.entries(customHoldings ?? {})
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([k, v]) => `${k}:${v}`)
        .join(",")
    : "";
  const bookSig = isSavedBook
    ? `saved:${savedPortfolio?.id ?? ""}:${savedPortfolio?.updated_at ?? ""}`
    : isCustomBook
      ? `custom:${customName}:${customHoldingsSig}`
      : `sample:${selectedPortfolio?.key ?? ""}`;
  const autoRequestedRef = useRef<string | null>(null);
  useEffect(() => {
    if (unavailableReason || profile) return;
    if (!isCustomBook && !isSavedBook && !selectedPortfolio) return;
    if (autoRequestedRef.current === bookSig) return;
    autoRequestedRef.current = bookSig;
    onProfile();
  }, [
    bookSig,
    unavailableReason,
    profile,
    isCustomBook,
    isSavedBook,
    selectedPortfolio,
    onProfile
  ]);
  return (
    <section className="book-area" aria-label={t("Your book")}>
      <h2 className="area-heading">{t("Your book")}</h2>
      <KnowYourBook
        bookName={name}
        bookDescription={description}
        benchmark={benchmark}
        profile={profile}
        replay={replay}
        stressPack={stressPack ?? null}
        profileBusy={profileBusy}
        replayBusy={replayBusy}
        stressPackBusy={stressPackBusy ?? false}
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
      />
    </section>
  );
}
