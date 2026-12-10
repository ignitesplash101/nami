import { useLanguage } from "../i18n";
import { KnowYourBook } from "../KnowYourBook";
import type { CustomStressPackSpec } from "./StressPackBody";
import type {
  BookProfile,
  EventReplayRow,
  EventsReplay,
  FactorMetadataMap,
  SamplePortfolio,
  StressPackResponse,
  StressPackScenarioRow
} from "../types";

export function BookArea({
  selectedPortfolio,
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
  onSeedFromEvent,
  onSeedFromStressPack
}: {
  selectedPortfolio?: SamplePortfolio;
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
  onSeedFromEvent?: (event: EventReplayRow) => void;
  onSeedFromStressPack?: (row: StressPackScenarioRow) => void;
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
        onSeedFromEvent={onSeedFromEvent}
        onSeedFromStressPack={onSeedFromStressPack}
      />
    </section>
  );
}
