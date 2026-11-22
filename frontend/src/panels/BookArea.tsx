import { useLanguage } from "../i18n";
import { KnowYourBook } from "../KnowYourBook";
import type {
  BookProfile,
  EventReplayRow,
  EventsReplay,
  FactorMetadataMap,
  SamplePortfolio
} from "../types";

export function BookArea({
  selectedPortfolio,
  isCustomBook,
  customName,
  customBenchmark,
  profile,
  replay,
  profileBusy,
  replayBusy,
  onProfile,
  onReplay,
  unavailableReason,
  factorMeta,
  nav = null,
  onSeedFromEvent
}: {
  selectedPortfolio?: SamplePortfolio;
  isCustomBook: boolean;
  customName: string;
  customBenchmark?: string;
  profile: BookProfile | null;
  replay: EventsReplay | null;
  profileBusy: boolean;
  replayBusy: boolean;
  onProfile: () => void;
  onReplay: () => void;
  unavailableReason: string | null;
  factorMeta: FactorMetadataMap;
  nav?: number | null;
  onSeedFromEvent?: (event: EventReplayRow) => void;
}) {
  const { lang, ja, t } = useLanguage();
  const jaPort =
    !isCustomBook && selectedPortfolio && lang === "ja"
      ? ja?.portfolios[selectedPortfolio.key]
      : undefined;
  const name = isCustomBook
    ? customName || (lang === "ja" ? "カスタム・ポートフォリオ" : "Custom book")
    : jaPort?.name ?? selectedPortfolio?.name ?? "—";
  const description = isCustomBook
    ? lang === "ja"
      ? "カスタム保有銘柄 — サイドバーのポートフォリオ設定から編集できます。"
      : "Your custom holdings — edit them in the portfolio setup."
    : jaPort?.description ?? selectedPortfolio?.description ?? "";
  const benchmark = isCustomBook
    ? customBenchmark?.trim() || null
    : selectedPortfolio?.benchmark ?? null;
  return (
    <section className="book-area" aria-label={t("Your book")}>
      <h2 className="area-heading">{t("Your book")}</h2>
      <KnowYourBook
        bookName={name}
        bookDescription={description}
        benchmark={benchmark}
        profile={profile}
        replay={replay}
        profileBusy={profileBusy}
        replayBusy={replayBusy}
        onProfile={onProfile}
        onReplay={onReplay}
        unavailableReason={unavailableReason}
        factorMeta={factorMeta}
        nav={nav}
        onSeedFromEvent={onSeedFromEvent}
      />
    </section>
  );
}
