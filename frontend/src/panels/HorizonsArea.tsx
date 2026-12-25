import { AUTO_HORIZON_PROMPT_EN, AUTO_HORIZON_PROMPT_JA } from "../holdings";
import { scenarioLength } from "../scenarioInput";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Download,
  GitMerge,
  Layers,
  Play,
  RefreshCw,
  Save,
  SlidersHorizontal,
  Sparkles,
  X
} from "lucide-react";
import {
  ApiError,
  completeHorizonPath,
  runHorizonPathStream,
  toApiError
} from "../api";
import { formatCurrency, formatPercent, formatSignedCurrency, signedPercent as signedPct } from "../charts";
import { ChoiceGroup } from "../ChoiceGroup";
import { ErrorNotice } from "../ErrorNotice";
import {
  factorDisplayName,
  factorShockToInputValue,
  factorUnit,
  formatFactorShock,
  inputValueToFactorShock
} from "../factors";
import { safeHttpUrl } from "../format";
import { FullscreenButton } from "../FullscreenButton";
import { useLanguage } from "../i18n";
import { saveLocalHorizonPath, triggerJsonDownload } from "../localLibrary";
import type { LocalSavedScenario } from "../localLibrary";
import { NumberField } from "../numberField";
import { HorizonTrajectoryChart } from "../results/HorizonTrajectoryChart";
import { TableScroll } from "../TableScroll";
import type {
  DisplayCurrency,
  FactorMetadataMap,
  HorizonCheckpointInput,
  HorizonPathResponse,
  HorizonSlotInput,
  HorizonWeightMode,
  PlausibilityBand,
  SampleScenario,
  ScenarioResult
} from "../types";
import { useFullscreen } from "../useFullscreen";
import type { SessionRunEntry } from "./CompareArea";

type HorizonBuilderMode = "llm" | "sandbox" | "merge";
type HorizonPresetKey = "tactical" | "institutional";
type MatrixViewMode = "cumulative" | "leg";
/** What Retry repeats. It runs with the current inputs, never the ones captured at the failure. */
type HorizonRetryAction =
  | { kind: "ai" | "recalculate" | "merge" | "aiMerge" }
  | { kind: "preset"; preset: MacroSandboxPreset };
type AttributionRollupMode = "group" | "factor";

const HORIZON_GRID_PRESETS: Record<HorizonPresetKey, HorizonSlotInput[]> = {
  tactical: [
    { label: "1W", horizon_weeks: 1 },
    { label: "1M", horizon_weeks: 4 },
    { label: "3M", horizon_weeks: 13 },
    { label: "6M", horizon_weeks: 26 },
    { label: "1Y", horizon_weeks: 52 }
  ],
  institutional: [
    { label: "3M", horizon_weeks: 13 },
    { label: "1Y", horizon_weeks: 52 },
    { label: "2Y", horizon_weeks: 104 },
    { label: "3Y", horizon_weeks: 156 }
  ]
};

const AVAILABLE_HORIZON_SLOTS: HorizonSlotInput[] = [
  { label: "1W", horizon_weeks: 1 },
  { label: "1M", horizon_weeks: 4 },
  { label: "3M", horizon_weeks: 13 },
  { label: "6M", horizon_weeks: 26 },
  { label: "1Y", horizon_weeks: 52 },
  { label: "2Y", horizon_weeks: 104 },
  { label: "3Y", horizon_weeks: 156 }
];

const MACRO_FACTOR_KEYS = new Set([
  "TNX",
  "SHY",
  "HYG",
  "USDJPY",
  "DXY",
  "VIX",
  "OIL",
  "GLD"
]);

const MATRIX_CORE_FACTORS = [
  "TNX",
  "SHY",
  "HYG",
  "USDJPY",
  "DXY",
  "VIX",
  "OIL",
  "GLD",
  "SPY",
  "EWJ",
  "EFA",
  "XLK",
  "XLF",
  "XLE"
];

interface MacroSandboxPreset {
  key: string;
  labelEn: string;
  labelJa: string;
  narrativeEn: string;
  narrativeJa: string;
  assumptionsEn: string[];
  assumptionsJa: string[];
  notesJa: Record<string, string>;
  checkpoints: HorizonCheckpointInput[];
}

const MACRO_SANDBOX_PRESETS: MacroSandboxPreset[] = [
  {
    key: "boj_yen_carry",
    labelEn: "BoJ Hike & Yen Carry Unwind (1W→1Y)",
    labelJa: "日銀利上げ・円キャリー巻き戻し (1W→1Y)",
    narrativeEn:
      "Surprise BoJ policy tightening narrows the US–Japan rate differential and triggers acute yen carry-trade liquidation at 1W–1M, followed by exporter earnings pressure at 3M and gradual volatility normalization by 1Y.",
    narrativeJa:
      "日銀の想定外の金融引き締めにより日米金利差が縮小し、1週間〜1ヶ月で円キャリー取引の急速な巻き戻しが発生。3ヶ月にかけて輸出株の業績懸念が広がり、1年かけてボラティリティが正常化する想定推移。",
    assumptionsEn: [
      "BoJ policy rate +75 bps over 6M; JGB 10Y +55 bps",
      "USD/JPY sharp appreciation (-10% at 1M, stabilizing near -7% at 1Y)",
      "Acute VIX spike at 1W–1M mean-reverting toward baseline by 1Y"
    ],
    assumptionsJa: [
      "日銀政策金利 6ヶ月で+75bps・JGB10年金利 +55bps",
      "USD/JPY 1ヶ月で-10%の急激な円高、1年後は-7%水準で推移",
      "VIXは1W〜1Mで急騰後、1年にかけて平常水準へ平均回帰"
    ],
    notesJa: {
      "1W": "急激な円キャリー巻き戻しとインプライド・ボラティリティの急騰。",
      "1M": "グローバルなリスク資産と日本の輸出株全般にレバレッジ解消売りが波及。",
      "3M": "円高逆風が企業の業績下方修正として織り込まれる局面。",
      "6M": "ポジション調整が一巡し、国内銀行株の利ざや改善が下支え。",
      "1Y": "新たな国内金利水準のもとでボラティリティが平常化。"
    },
    checkpoints: [
      {
        label: "1W",
        horizon_weeks: 1,
        macro_anchors: { USDJPY: -0.05, VIX: 0.55, TNX: 0.002, HYG: -0.025 },
        overrides: { EWJ: -0.065 },
        periphery_shocks: {},
        narrative_note: "Acute FX carry liquidation and implied vol spike."
      },
      {
        label: "1M",
        horizon_weeks: 4,
        macro_anchors: { USDJPY: -0.1, VIX: 0.45, TNX: 0.0035, HYG: -0.05 },
        overrides: { EWJ: -0.11 },
        periphery_shocks: {},
        narrative_note: "Broad deleveraging across global risk assets and Japanese exporters."
      },
      {
        label: "3M",
        horizon_weeks: 13,
        macro_anchors: { USDJPY: -0.12, VIX: 0.22, TNX: 0.0015, HYG: -0.065 },
        overrides: { EWJ: -0.1 },
        periphery_shocks: {},
        narrative_note: "FX headwinds feed into corporate earnings revisions."
      },
      {
        label: "6M",
        horizon_weeks: 26,
        macro_anchors: { USDJPY: -0.09, VIX: 0.1, TNX: 0.0, HYG: -0.045 },
        overrides: { EWJ: -0.06 },
        periphery_shocks: {},
        narrative_note: "Positioning clears; domestic Japanese banks stabilize margins."
      },
      {
        label: "1Y",
        horizon_weeks: 52,
        macro_anchors: { USDJPY: -0.07, VIX: 0.04, TNX: -0.001, HYG: -0.025 },
        overrides: { EWJ: -0.03 },
        periphery_shocks: {},
        narrative_note: "Volatility normalizes under a higher Japanese rate regime."
      }
    ]
  },
  {
    key: "global_stagflation",
    labelEn: "Global Stagflation Cycle (3M→3Y)",
    labelJa: "グローバル・スタグフレーション (3M→3Y)",
    narrativeEn:
      "Persistent energy and supply shocks lift long-end yields and compress credit at 3M–1Y before policy tightness weighs on growth through 2Y and inflation gradually cools by 3Y.",
    narrativeJa:
      "エネルギー・供給制約の再燃で3M〜1Yにかけて長期金利上昇とクレジット悪化が進行。2Yまで景気減速圧力が続き、3Yにかけてインフレが緩やかに沈静化する長期シナリオ。",
    assumptionsEn: [
      "Crude oil +35% in Year 1; core inflation +1.5pp above central-bank target",
      "US 10Y yield +135 bps by 1Y; HY credit spreads widen sharply",
      "Global real GDP slows -1.5pp cumulatively over 2Y"
    ],
    assumptionsJa: [
      "原油価格 1年目に+35%上昇・コアインフレ率が目標を+1.5pp超過",
      "米10年金利 1年で+135bps上昇・HYクレジットスプレッド急拡大",
      "世界実質GDP成長率が2年累計で-1.5pp減速"
    ],
    notesJa: {
      "3M": "エネルギー高とタカ派的なタームプレミアムの再評価が進行。",
      "1Y": "スタグフレーション圧力がピークに達し、利益率と長期バリュエーションを圧迫。",
      "2Y": "高金利の資金調達コストが信用市場に波及し、インフレが頭打ち。",
      "3Y": "緩やかなディスインフレと企業業績の底打ち・安定化。"
    },
    checkpoints: [
      {
        label: "3M",
        horizon_weeks: 13,
        macro_anchors: { OIL: 0.26, TNX: 0.008, HYG: -0.065, VIX: 0.45, GLD: 0.08 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Energy shock and hawkish term-premium repricing."
      },
      {
        label: "1Y",
        horizon_weeks: 52,
        macro_anchors: { OIL: 0.35, TNX: 0.0135, HYG: -0.13, VIX: 0.25, GLD: 0.14 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Peak stagflation squeeze on margins and long-duration multiples."
      },
      {
        label: "2Y",
        horizon_weeks: 104,
        macro_anchors: { OIL: 0.2, TNX: 0.009, HYG: -0.1, VIX: 0.12, GLD: 0.12 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Higher financing costs weigh on credit; inflation peaks."
      },
      {
        label: "3Y",
        horizon_weeks: 156,
        macro_anchors: { OIL: 0.08, TNX: 0.0045, HYG: -0.045, VIX: 0.05, GLD: 0.09 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Gradual disinflation and earnings stabilization."
      }
    ]
  },
  {
    key: "us_hard_landing",
    labelEn: "US Hard Landing & Rate Cuts (1W→1Y)",
    labelJa: "米国ハードランディング・利下げ局面 (1W→1Y)",
    narrativeEn:
      "Rapid labor-market deterioration drives flight-to-quality Treasury rallies, credit widening, and USD/JPY drops through 3M–6M before aggressive policy easing cushions equities by 1Y.",
    narrativeJa:
      "米雇用環境の急悪化により3M〜6Mにかけて米国債への質への逃避、クレジット悪化、円高が同時進行。1Yにかけて大幅利下げが株式市場を下支えする想定推移。",
    assumptionsEn: [
      "US unemployment +1.8pp; Fed cuts policy rate -200 bps over 12M",
      "US 10Y yield falls -135 bps by 6M; HY credit spreads widen sharply",
      "USD/JPY falls ~10% as US–Japan yield spread compresses"
    ],
    assumptionsJa: [
      "米失業率 +1.8pp上昇・FRBが12ヶ月で計-200bps利下げ",
      "米10年金利 6ヶ月で-135bps低下・HYクレジット大幅拡大",
      "日米金利差縮小に伴いUSD/JPYが約10%の円高進行"
    ],
    notesJa: {
      "1W": "景気減速懸念の急浮上で安全資産への急速な逃避が発生。",
      "1M": "クレジットスプレッドが急拡大し、景気敏感株が大幅調整。",
      "3M": "景気後退入りが明確化し、FRBによる緊急利下げが開始。",
      "6M": "企業業績は底打ち圏に入り、金融緩和が信用市場を下支え。",
      "1Y": "割引率の低下が株式市場の緩やかな回復を後押し。"
    },
    checkpoints: [
      {
        label: "1W",
        horizon_weeks: 1,
        macro_anchors: { TNX: -0.003, HYG: -0.035, VIX: 0.5, USDJPY: -0.03, SHY: 0.006 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Growth scare triggers instant flight-to-safety."
      },
      {
        label: "1M",
        horizon_weeks: 4,
        macro_anchors: { TNX: -0.0065, HYG: -0.08, VIX: 0.65, USDJPY: -0.065, SHY: 0.014 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Credit spreads blow out; cyclical equities reprice lower."
      },
      {
        label: "3M",
        horizon_weeks: 13,
        macro_anchors: { TNX: -0.0115, HYG: -0.13, VIX: 0.4, USDJPY: -0.1, SHY: 0.025 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Recession confirmed; emergency Fed easing begins."
      },
      {
        label: "6M",
        horizon_weeks: 26,
        macro_anchors: { TNX: -0.0135, HYG: -0.11, VIX: 0.2, USDJPY: -0.095, SHY: 0.03 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Trough earnings visibility; policy support cushions credit."
      },
      {
        label: "1Y",
        horizon_weeks: 52,
        macro_anchors: { TNX: -0.011, HYG: -0.055, VIX: 0.06, USDJPY: -0.075, SHY: 0.026 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Lower discount rates support gradual equity recovery."
      }
    ]
  },
  {
    key: "sovereign_term_premium",
    labelEn: "Sovereign Term-Premium Spike (1M→1Y)",
    labelJa: "ソブリン債タームプレミアム急騰 (1M→1Y)",
    narrativeEn:
      "Fiscal deficit concerns and weak long-end sovereign bond auctions push long-dated US & global yields sharply higher at 1M–6M, pressuring duration-heavy equities and real estate.",
    narrativeJa:
      "財政赤字拡大と長期国債入札の不調から1M〜6Mにかけて超長期金利のタームプレミアムが急騰。高バリュエーション成長株や不動産セクターに強い下押し圧力がかかるシナリオ。",
    assumptionsEn: [
      "US 10Y term premium +125 bps by 6M; curve bear-steepens",
      "Real yields rise faster than inflation breakevens",
      "Rate-sensitive equity sectors (tech, real estate, utilities) de-rate"
    ],
    assumptionsJa: [
      "米10年タームプレミアム 6ヶ月で+125bps上昇・ベアスティープ化",
      "実質金利が期待インフレを上回るペースで上昇",
      "金利感応度の高いハイテク・不動産・公益株がバリュエーション調整"
    ],
    notesJa: {
      "1M": "米国債入札の不調を受け、デュレーション資産に急激な売り圧力。",
      "3M": "タームプレミアム急騰が波及し、株式バリュエーションが圧縮。",
      "6M": "財政健全化策や中央銀行の安定化対応が意識され金利がピークアウト。",
      "1Y": "高水準の均衡金利が定着する一方、市場ボラティリティは沈静化。"
    },
    checkpoints: [
      {
        label: "1M",
        horizon_weeks: 4,
        macro_anchors: { TNX: 0.006, SHY: -0.005, DXY: 0.025, VIX: 0.4, HYG: -0.04 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Weak Treasury auctions trigger rapid duration selloff."
      },
      {
        label: "3M",
        horizon_weeks: 13,
        macro_anchors: { TNX: 0.0115, SHY: -0.009, DXY: 0.045, VIX: 0.45, HYG: -0.075 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Term-premium contagion compresses equity valuation multiples."
      },
      {
        label: "6M",
        horizon_weeks: 26,
        macro_anchors: { TNX: 0.0125, SHY: -0.008, DXY: 0.035, VIX: 0.22, HYG: -0.065 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Yields peak as fiscal tightening and central-bank backstops emerge."
      },
      {
        label: "1Y",
        horizon_weeks: 52,
        macro_anchors: { TNX: 0.0085, SHY: -0.004, DXY: 0.015, VIX: 0.08, HYG: -0.035 },
        overrides: {},
        periphery_shocks: {},
        narrative_note: "Higher equilibrium yields persist while volatility subsides."
      }
    ]
  }
];

function plausibilityLabel(band: PlausibilityBand, lang: "en" | "ja"): string {
  if (lang === "ja") {
    return band === "typical"
      ? "通常レンジ"
      : band === "stressed"
        ? "ストレス圏"
        : band === "extreme"
          ? "極端イベント"
          : "テール領域";
  }
  return band;
}

interface MergeCandidate {
  id: string;
  name: string;
  source: "browser" | "session";
  portfolioName: string;
  totalPnl: number;
  result: ScenarioResult;
}

export function HorizonsArea({
  portfolioKey,
  savedPortfolioId,
  activeGroupId,
  liveMtmNav,
  liveMtmCurrency,
  portfolioName,
  isCustomBook,
  customHoldings,
  benchmark,
  asOfDate,
  isAdmin,
  scenarios,
  factorMeta,
  nav: activeNav,
  currency: activeCurrency,
  localScenarios,
  runHistory,
  initialPath,
  initialMergeIds,
  onClearInitialMerge,
  onSavedPath
}: {
  portfolioKey: string;
  savedPortfolioId?: string | null;
  activeGroupId?: string | null;
  liveMtmNav?: number | null;
  liveMtmCurrency?: string | null;
  portfolioName: string;
  isCustomBook: boolean;
  customHoldings: Record<string, number>;
  benchmark?: string | null;
  asOfDate?: string;
  isAdmin: boolean;
  scenarios: SampleScenario[];
  factorMeta: FactorMetadataMap;
  nav: number | null;
  currency: DisplayCurrency;
  localScenarios: LocalSavedScenario[];
  runHistory: SessionRunEntry[];
  initialPath?: HorizonPathResponse | null;
  initialMergeIds?: string[] | null;
  onClearInitialMerge?: () => void;
  onSavedPath?: () => void;
}) {
  const { lang, ja, t } = useLanguage();
  const [builderMode, setBuilderMode] = useState<HorizonBuilderMode>(
    initialMergeIds && initialMergeIds.length >= 2 ? "merge" : "llm"
  );
  const [presetGrid, setPresetGrid] = useState<HorizonPresetKey>("tactical");
  const [weightMode, setWeightMode] = useState<HorizonWeightMode>("buy_and_hold");
  const [promptMode, setPromptMode] = useState<"auto" | "custom">("auto");
  const [promptText, setPromptText] = useState("");
  const [selectedSampleKey, setSelectedSampleKey] = useState<string>("");
  const [pathResult, setPathResult] = useState<HorizonPathResponse | null>(initialPath ?? null);
  const [activePresetKey, setActivePresetKey] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [busyUsesAi, setBusyUsesAi] = useState(false);
  const [reconnecting, setReconnecting] = useState(false);
  const [elapsedSec, setElapsedSec] = useState(0);
  const [stageText, setStageText] = useState<string | null>(null);
  const [error, setError] = useState<ApiError | string | null>(null);
  const [matrixView, setMatrixView] = useState<MatrixViewMode>("cumulative");
  const [attrMode, setAttrMode] = useState<AttributionRollupMode>("group");
  const [chartUnits, setChartUnits] = useState<"pct" | "money">("pct");
  const [savedNotice, setSavedNotice] = useState(false);
  const [draftCheckpoints, setDraftCheckpoints] = useState<HorizonCheckpointInput[]>([]);
  const [draftDirty, setDraftDirty] = useState(false);
  const [recalcBusy, setRecalcBusy] = useState(false);
  const lastActionRef = useRef<HorizonRetryAction | null>(null);

  // Merge-mode slot assignments: scenarioId -> horizon_weeks
  const [mergeSlots, setMergeSlots] = useState<Record<string, number>>({});

  const chartCardRef = useRef<HTMLDivElement>(null);
  const chartFs = useFullscreen(chartCardRef, {
    surface: lang === "ja" ? "マルチホライズン推移チャート" : "multi-horizon trajectory chart"
  });
  const abortRef = useRef<AbortController | null>(null);
  const activeScopeKey = useMemo(
    () =>
      activeGroupId && isAdmin
        ? `group:${activeGroupId}`
        : savedPortfolioId && isAdmin
          ? `saved:${savedPortfolioId}`
          : isCustomBook
            ? "custom"
            : portfolioKey,
    [activeGroupId, isAdmin, savedPortfolioId, isCustomBook, portfolioKey]
  );

  // The aborted request skips its own cleanup, so whoever stops it clears its progress flags.
  const stopRequest = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    setBusy(false);
    setRecalcBusy(false);
    setReconnecting(false);
    setStageText(null);
  }, []);

  // Abort any in-flight horizon simulation when the active portfolio scope or date changes.
  useEffect(() => {
    stopRequest();
  }, [activeScopeKey, asOfDate, stopRequest]);

  // Sync externally opened saved horizon path from Local Library.
  useEffect(() => {
    if (initialPath) {
      stopRequest();
      setError(null);
      lastActionRef.current = null;
      setActivePresetKey(null);
      setSavedNotice(false);
      setWeightMode(initialPath.weight_mode);
      setPathResult(initialPath);
      setDraftCheckpoints(
        initialPath.checkpoints.map((cp) => ({
          label: cp.label,
          horizon_weeks: cp.horizon_weeks,
          macro_anchors: { ...cp.macro_anchors },
          overrides: { ...cp.overrides },
          periphery_shocks: { ...cp.periphery_shocks },
          narrative_note: cp.narrative_note
        }))
      );
      setDraftDirty(false);
    }
  }, [initialPath, stopRequest]);

  // Sync merge picks routed from Browser Local Library.
  useEffect(() => {
    if (!initialMergeIds || initialMergeIds.length < 2) return;
    setBuilderMode("merge");
    const defaultWeeks = [1, 4, 13, 26, 52];
    const next: Record<string, number> = {};
    initialMergeIds.slice(0, 5).forEach((id, idx) => {
      next[id] = defaultWeeks[idx] ?? 52;
    });
    setMergeSlots(next);
    onClearInitialMerge?.();
  }, [initialMergeIds, onClearInitialMerge]);

  useEffect(
    () => () => {
      abortRef.current?.abort();
    },
    []
  );

  // Elapsed timer during active LLM multi-horizon streaming so users always see live progress.
  useEffect(() => {
    if (!busy) {
      setElapsedSec(0);
      return;
    }
    const started = Date.now();
    const id = window.setInterval(() => {
      setElapsedSec(Math.floor((Date.now() - started) / 1000));
    }, 1000);
    return () => window.clearInterval(id);
  }, [busy]);

  // Build deduplicated merge candidates from Browser Local Library + Session Run History.
  const mergeCandidates = useMemo<MergeCandidate[]>(() => {
    const out: MergeCandidate[] = [];
    for (const s of localScenarios) {
      out.push({
        id: s.id,
        name: s.name,
        source: "browser",
        portfolioName: s.portfolioName,
        totalPnl: s.totalPnl,
        result: s.envelope.result
      });
    }
    for (const r of runHistory) {
      out.push({
        id: `session:${r.id}`,
        name: r.label,
        source: "session",
        portfolioName: r.envelope.result.portfolio_name,
        totalPnl: r.envelope.result.portfolio_pnl.total_pnl,
        result: r.envelope.result
      });
    }
    return out;
  }, [localScenarios, runHistory]);

  function portfolioPayload() {
    const adminMtmExtras =
      isAdmin && (liveMtmCurrency || activeCurrency)
        ? {
            reporting_currency: liveMtmCurrency || activeCurrency,
            portfolio_nav:
              liveMtmNav != null && Number.isFinite(liveMtmNav) && liveMtmNav > 0
                ? liveMtmNav
                : undefined
          }
        : {};
    if (activeGroupId && isAdmin) {
      return {
        group_id: activeGroupId,
        benchmark: benchmark?.trim() || undefined,
        ...adminMtmExtras
      };
    }
    if (savedPortfolioId && isAdmin) {
      return {
        saved_portfolio_id: savedPortfolioId,
        benchmark: benchmark?.trim() || undefined,
        ...adminMtmExtras
      };
    }
    if (isCustomBook) {
      return {
        portfolio_name: portfolioName || "Custom Book",
        portfolio_holdings: customHoldings,
        benchmark: benchmark?.trim() || undefined,
        ...adminMtmExtras
      };
    }
    return {
      portfolio_key: portfolioKey,
      benchmark: isAdmin && benchmark?.trim() ? benchmark.trim() : undefined
    };
  }

  function hydratePath(resp: HorizonPathResponse, presetKey: string | null = null) {
    setPathResult(resp);
    setActivePresetKey(presetKey);
    setWeightMode(resp.weight_mode);
    setDraftCheckpoints(
      resp.checkpoints.map((cp) => ({
        label: cp.label,
        horizon_weeks: cp.horizon_weeks,
        macro_anchors: { ...cp.macro_anchors },
        overrides: { ...cp.overrides },
        periphery_shocks: { ...cp.periphery_shocks },
        narrative_note: cp.narrative_note
      }))
    );
    setDraftDirty(false);
    setSavedNotice(false);
  }

  function startRequest(): AbortController {
    stopRequest();
    const controller = new AbortController();
    abortRef.current = controller;
    return controller;
  }

  function retryLastAction() {
    const action = lastActionRef.current;
    if (action?.kind === "ai") void handleRunLlmHorizons();
    else if (action?.kind === "preset") void handleRunSandboxPreset(action.preset);
    else if (action?.kind === "recalculate") void handleRecalculateDraft();
    else if (action?.kind === "merge") void handleMergeSelectedScenarios();
    else if (action?.kind === "aiMerge") void handleSynthesizeMergedLlm();
  }

  // Flipping Buy & hold <-> Rebalanced immediately recalculates an active trajectory ($0 LLM)
  // so the displayed card never disagrees with the selected toggle.
  async function handleWeightModeChange(nextMode: HorizonWeightMode) {
    setWeightMode(nextMode);
    if (!pathResult || !draftCheckpoints.length || busy) return;
    lastActionRef.current = { kind: "recalculate" };
    const controller = startRequest();
    setRecalcBusy(true);
    setError(null);
    try {
      const resp = await completeHorizonPath(
        {
          checkpoints: draftCheckpoints,
          weight_mode: nextMode,
          ...portfolioPayload(),
          as_of_date: isAdmin && asOfDate ? asOfDate : undefined,
          source_mode:
            pathResult.source_mode === "merged"
              ? "merged"
              : pathResult.source_mode === "llm"
                ? "llm"
                : "sandbox",
          narrative: pathResult.narrative,
          macro_assumptions: pathResult.macro_assumptions
        },
        { signal: controller.signal }
      );
      if (abortRef.current !== controller) return;
      hydratePath(resp, activePresetKey);
    } catch (exc) {
      if (abortRef.current !== controller) return;
      const err = toApiError(exc);
      if (err.kind !== "cancelled") setError(err);
    } finally {
      if (abortRef.current === controller) setRecalcBusy(false);
    }
  }

  const isAutoPrompt = promptMode === "auto";
  const validPrompt = isAutoPrompt || scenarioLength(promptText).valid;
  async function handleRunLlmHorizons() {
    lastActionRef.current = { kind: "ai" };
    if (!validPrompt) {
      setError(
        lang === "ja"
          ? "シナリオは10〜2,000文字で入力してください。"
          : "Use 10–2,000 characters for the macro scenario."
      );
      return;
    }
    if (isCustomBook && !isAdmin) {
      setError(
        lang === "ja"
          ? "カスタム・保存済みポートフォリオの利用は管理者モードが必要です。"
          : "Custom and saved portfolios require Admin mode."
      );
      return;
    }
    const controller = startRequest();
    setBusy(true);
    setBusyUsesAi(true);
    setReconnecting(false);
    setError(null);
    setStageText(
      lang === "ja" ? "キャッシュ・市場データを確認中…" : "Checking cache & loading market curves…"
    );

    const effectivePrompt = isAutoPrompt
      ? (() => {
          const base = lang === "ja" ? AUTO_HORIZON_PROMPT_JA : AUTO_HORIZON_PROMPT_EN;
          const hint = promptText.trim();
          if (!hint) return base;
          return lang === "ja" ? `${base} 特に着目するテーマ: ${hint}` : `${base} Focus angle: ${hint}`;
        })()
      : promptText.trim();

    try {
      const resp = await runHorizonPathStream(
        {
          scenario_text: effectivePrompt,
          sample_scenario_key: !isAutoPrompt && selectedSampleKey ? selectedSampleKey : undefined,
          horizons: HORIZON_GRID_PRESETS[presetGrid],
          weight_mode: weightMode,
          ...portfolioPayload(),
          as_of_date: isAdmin && asOfDate ? asOfDate : undefined,
          language: lang
        },
        (evt) => {
          setReconnecting(false);
          if (evt.stage === "market") {
            setStageText(
              lang === "ja" ? "市場データ・日米金利カーブを取得中…" : "Loading market & yield curves…"
            );
          } else if (evt.stage === "envelope") {
            setStageText(
              lang === "ja" ? "各期間の過去ショック幅を算出中…" : "Computing historical stress ranges…"
            );
          } else if (evt.stage === "narrative") {
            setStageText(
              lang === "ja"
                ? "最新ニュースを根拠にマクロ推移を分析中…"
                : "Analyzing macro path with live news…"
            );
          } else if (evt.stage === "betas" || evt.stage === "attribution") {
            setStageText(
              lang === "ja" ? "複利パス損益・要因寄与を計算中…" : "Pricing trajectory & driver attribution…"
            );
          } else if (evt.stage === "cache_hit") {
            setStageText(lang === "ja" ? "キャッシュから即時復元中…" : "Restoring from cache…");
          }
        },
        {
          signal: controller.signal,
          onReconnecting: () => setReconnecting(true)
        }
      );
      if (abortRef.current !== controller) return;
      hydratePath(resp, null);
    } catch (exc) {
      if (abortRef.current !== controller) return;
      const err = toApiError(exc);
      if (err.kind !== "cancelled") setError(err);
    } finally {
      if (abortRef.current === controller) {
        setBusy(false);
        setReconnecting(false);
        setStageText(null);
      }
    }
  }

  async function handleRunSandboxPreset(preset: MacroSandboxPreset) {
    lastActionRef.current = { kind: "preset", preset };
    const controller = startRequest();
    setBusy(true);
    setBusyUsesAi(false);
    setError(null);
    setStageText(lang === "ja" ? "決定論エンジンで計算中（$0 LLM）…" : "Computing trajectory ($0 LLM)…");
    try {
      const localizedCheckpoints = preset.checkpoints.map((cp) => ({
        ...cp,
        narrative_note:
          lang === "ja" ? preset.notesJa[cp.label] ?? cp.narrative_note : cp.narrative_note
      }));
      const resp = await completeHorizonPath(
        {
          checkpoints: localizedCheckpoints,
          weight_mode: weightMode,
          ...portfolioPayload(),
          as_of_date: isAdmin && asOfDate ? asOfDate : undefined,
          source_mode: "sandbox",
          narrative: lang === "ja" ? preset.narrativeJa : preset.narrativeEn,
          macro_assumptions: lang === "ja" ? preset.assumptionsJa : preset.assumptionsEn
        },
        { signal: controller.signal }
      );
      if (abortRef.current !== controller) return;
      hydratePath(resp, preset.key);
    } catch (exc) {
      if (abortRef.current !== controller) return;
      const err = toApiError(exc);
      if (err.kind !== "cancelled") setError(err);
    } finally {
      if (abortRef.current === controller) {
        setBusy(false);
        setStageText(null);
      }
    }
  }

  async function handleMergeSelectedScenarios() {
    lastActionRef.current = { kind: "merge" };
    const picked = mergeCandidates
      .filter((c) => mergeSlots[c.id] != null && mergeSlots[c.id] > 0)
      .map((c) => ({ candidate: c, weeks: mergeSlots[c.id] }))
      .sort((a, b) => a.weeks - b.weeks);

    if (picked.length < 2) {
      setError(
        lang === "ja"
          ? "統合するには2件以上のシナリオを選び、それぞれ異なる期間を割り当ててください。"
          : "Select at least 2 scenarios with distinct horizons to merge into one view."
      );
      return;
    }
    // Check strictly increasing unique horizons.
    for (let i = 1; i < picked.length; i += 1) {
      if (picked[i].weeks <= picked[i - 1].weeks) {
        setError(
          lang === "ja"
            ? "各シナリオには重複しない異なるホライズン期間を割り当ててください。"
            : "Assign a distinct horizon to each selected scenario before merging."
        );
        return;
      }
    }

    const checkpoints: HorizonCheckpointInput[] = picked.map(({ candidate, weeks }) => {
      const slot = AVAILABLE_HORIZON_SLOTS.find((s) => s.horizon_weeks === weeks);
      const label = slot?.label ?? `${weeks}W`;
      const macro_anchors: Record<string, number> = {};
      const overrides: Record<string, number> = {};
      for (const fs of candidate.result.factor_shocks) {
        if (Math.abs(fs.shock) <= 1e-12) continue;
        if (MACRO_FACTOR_KEYS.has(fs.factor)) {
          macro_anchors[fs.factor] = fs.shock;
        } else {
          overrides[fs.factor] = fs.shock;
        }
      }
      // Keep only periphery shocks whose ticker exists in the ACTIVE portfolio:
      // custom books filter against `customHoldings`; sample books retain periphery
      // shocks only when the candidate came from the same sample book.
      const periphery_shocks: Record<string, number> = {};
      const sameSampleBook = !isCustomBook && candidate.result.portfolio_key === portfolioKey;
      for (const ps of candidate.result.periphery_shocks) {
        if (Math.abs(ps.shock) <= 1e-12) continue;
        if (isCustomBook) {
          if (Object.prototype.hasOwnProperty.call(customHoldings, ps.ticker)) {
            periphery_shocks[ps.ticker] = ps.shock;
          }
        } else if (
          sameSampleBook &&
          Object.prototype.hasOwnProperty.call(candidate.result.portfolio_holdings, ps.ticker)
        ) {
          periphery_shocks[ps.ticker] = ps.shock;
        }
      }
      return {
        label,
        horizon_weeks: weeks,
        macro_anchors,
        overrides,
        periphery_shocks,
        narrative_note: candidate.name
      };
    });

    const controller = startRequest();
    setBusy(true);
    setBusyUsesAi(false);
    setError(null);
    setStageText(lang === "ja" ? "選択シナリオを1つの推移ビューに統合中…" : "Merging selected scenarios into one trajectory…");
    try {
      const resp = await completeHorizonPath(
        {
          checkpoints,
          weight_mode: weightMode,
          ...portfolioPayload(),
          as_of_date: isAdmin && asOfDate ? asOfDate : undefined,
          source_mode: "merged",
          narrative:
            lang === "ja"
              ? `${picked.length}件の保存済みシナリオ（${checkpoints.map((c) => `${c.label}: ${c.narrative_note}`).join(" / ")}）を単一のマルチホライズン推移に統合し、現在のポートフォリオで再評価しました。`
              : `Merged ${picked.length} saved scenarios (${checkpoints.map((c) => `${c.label}: ${c.narrative_note}`).join(" / ")}) into a unified multi-horizon trajectory priced on the active portfolio.`,
          macro_assumptions: checkpoints.map((c) => `${c.label}: ${c.narrative_note ?? ""}`)
        },
        { signal: controller.signal }
      );
      if (abortRef.current !== controller) return;
      hydratePath(resp);
    } catch (exc) {
      if (abortRef.current !== controller) return;
      const err = toApiError(exc);
      if (err.kind !== "cancelled") setError(err);
    } finally {
      if (abortRef.current === controller) {
        setBusy(false);
        setStageText(null);
      }
    }
  }

  async function handleSynthesizeMergedLlm() {
    lastActionRef.current = { kind: "aiMerge" };
    const picked = mergeCandidates
      .filter((c) => mergeSlots[c.id] != null && mergeSlots[c.id] > 0)
      .map((c) => ({ candidate: c, weeks: mergeSlots[c.id] }))
      .sort((a, b) => a.weeks - b.weeks);

    if (picked.length < 2) {
      setError(
        lang === "ja"
          ? "AI統合には2件以上のシナリオを選び、異なる期間を割り当ててください。"
          : "Select at least 2 scenarios with distinct horizons to synthesize."
      );
      return;
    }
    for (let i = 1; i < picked.length; i += 1) {
      if (picked[i].weeks <= picked[i - 1].weeks) {
        setError(
          lang === "ja"
            ? "各シナリオには重複しない異なるホライズン期間を割り当ててください。"
            : "Assign a distinct horizon to each selected scenario before synthesizing."
        );
        return;
      }
    }
    if (isCustomBook && !isAdmin) {
      setError(
        lang === "ja"
          ? "カスタムポートフォリオでのAIマルチホライズン統合は管理者モードが必要です。$0の直接統合をご利用ください。"
          : "AI multi-horizon synthesis on custom portfolios requires Admin mode. Use the $0 direct merge option."
      );
      return;
    }

    const slotDefs: HorizonSlotInput[] = picked.map(({ weeks }) => {
      const slot = AVAILABLE_HORIZON_SLOTS.find((s) => s.horizon_weeks === weeks);
      return { label: slot?.label ?? `${weeks}W`, horizon_weeks: weeks };
    });
    const combinedPrompt =
      lang === "ja"
        ? `以下の複数シナリオを単一の首尾一貫したマルチホライズン推移に統合し、各時点のショック幅を期間整合的に再調整してください：\n${picked
            .map(({ candidate, weeks }, idx) => `${slotDefs[idx].label} (${weeks}週): ${candidate.result.scenario_text || candidate.name}`)
            .join("\n")}`
        : `Synthesize these scenarios into one economically coherent multi-horizon macro & equity trajectory, calibrating cumulative magnitudes to each horizon:\n${picked
            .map(({ candidate, weeks }, idx) => `${slotDefs[idx].label} (${weeks}w): ${candidate.result.scenario_text || candidate.name}`)
            .join("\n")}`;

    const controller = startRequest();
    setBusy(true);
    setBusyUsesAi(true);
    setReconnecting(false);
    setError(null);
    setStageText(
      lang === "ja"
        ? "AIで首尾一貫したマルチホライズン推移を生成中…"
        : "Synthesizing coherent multi-horizon trajectory with AI…"
    );
    try {
      const resp = await runHorizonPathStream(
        {
          scenario_text: combinedPrompt,
          horizons: slotDefs,
          weight_mode: weightMode,
          ...portfolioPayload(),
          as_of_date: isAdmin && asOfDate ? asOfDate : undefined,
          language: lang
        },
        (evt) => {
          setReconnecting(false);
          if (evt.stage === "narrative") {
            setStageText(
              lang === "ja"
                ? "最新ニュースと整合したマルチホライズン推移を合成中…"
                : "Synthesizing coherent cross-horizon path with live grounding…"
            );
          } else if (evt.stage === "betas" || evt.stage === "attribution") {
            setStageText(
              lang === "ja" ? "複利パス損益・要因寄与を計算中…" : "Pricing trajectory & driver attribution…"
            );
          }
        },
        {
          signal: controller.signal,
          onReconnecting: () => setReconnecting(true)
        }
      );
      if (abortRef.current !== controller) return;
      hydratePath(resp, null);
    } catch (exc) {
      if (abortRef.current !== controller) return;
      const err = toApiError(exc);
      if (err.kind !== "cancelled") setError(err);
    } finally {
      if (abortRef.current === controller) {
        setBusy(false);
        setReconnecting(false);
        setStageText(null);
      }
    }
  }

  function handleEditCell(cpIndex: number, factor: string, value: number | null) {
    const isBlank = value === null;
    // Input units: bps for YieldChange, exact % move `(exp(v)-1)*100` for LogReturn, % for SimpleReturn.
    const decimal = isBlank ? 0 : inputValueToFactorShock(factor, value, factorMeta);
    setDraftCheckpoints((prev) =>
      prev.map((cp, idx) => {
        if (idx !== cpIndex) return cp;
        const nextMacro = { ...cp.macro_anchors };
        const nextOver = { ...cp.overrides };
        // Preserve explicit 0.0 recovery anchors on multi-leg checkpoints (K >= 2);
        // delete only when cleared blank or zeroed on single-checkpoint paths.
        const removeZero = isBlank || (prev.length === 1 && Math.abs(decimal) < 1e-9);
        if (MACRO_FACTOR_KEYS.has(factor)) {
          if (removeZero) delete nextMacro[factor];
          else nextMacro[factor] = decimal;
        } else {
          if (removeZero) delete nextOver[factor];
          else nextOver[factor] = decimal;
        }
        return { ...cp, macro_anchors: nextMacro, overrides: nextOver };
      })
    );
    setDraftDirty(true);
  }

  async function handleRecalculateDraft() {
    if (!pathResult || !draftCheckpoints.length) return;
    lastActionRef.current = { kind: "recalculate" };
    const controller = startRequest();
    setRecalcBusy(true);
    setError(null);
    try {
      const resp = await completeHorizonPath(
        {
          checkpoints: draftCheckpoints,
          weight_mode: weightMode,
          ...portfolioPayload(),
          as_of_date: isAdmin && asOfDate ? asOfDate : undefined,
          source_mode: pathResult.source_mode === "merged" ? "merged" : "sandbox",
          narrative: pathResult.narrative,
          macro_assumptions: pathResult.macro_assumptions
        },
        { signal: controller.signal }
      );
      if (abortRef.current !== controller) return;
      hydratePath(resp, activePresetKey);
    } catch (exc) {
      if (abortRef.current !== controller) return;
      const err = toApiError(exc);
      if (err.kind !== "cancelled") setError(err);
    } finally {
      if (abortRef.current === controller) setRecalcBusy(false);
    }
  }

  async function handleSavePathToBrowser() {
    if (!pathResult) return;
    const defaultName =
      pathResult.scenario_text.trim().slice(0, 60) ||
      `${pathResult.portfolio_name} (${pathResult.checkpoints.map((c) => c.label).join("→")})`;
    try {
      await saveLocalHorizonPath({
        name: defaultName,
        tags: ["multi-horizon", pathResult.source_mode],
        notes: pathResult.macro_assumptions.join(" · "),
        portfolioName: pathResult.portfolio_name,
        portfolioKey: pathResult.portfolio_key,
        asOfDate: pathResult.as_of,
        troughPnl: pathResult.summary.trough_pnl,
        terminalPnl: pathResult.summary.terminal_pnl,
        horizonLabels: pathResult.checkpoints.map((c) => c.label),
        payload: pathResult
      });
    } catch {
      lastActionRef.current = null;
      setError(
        lang === "ja"
          ? "この推移をブラウザに保存できませんでした。JSONで書き出して保管してください。"
          : "This path could not be saved in the browser. Export it as JSON to keep a copy."
      );
      return;
    }
    setSavedNotice(true);
    onSavedPath?.();
  }

  // Factor rows displayed in the unified term-structure matrix: macro factors first + active overrides/top drivers.
  const matrixFactors = useMemo(() => {
    if (!pathResult) return [];
    const seen = new Set<string>(MATRIX_CORE_FACTORS);
    for (const cp of pathResult.checkpoints) {
      Object.keys(cp.macro_anchors).forEach((k) => seen.add(k));
      Object.keys(cp.overrides).forEach((k) => seen.add(k));
    }
    const available = new Set(Object.keys(pathResult.checkpoints[0]?.completed_shocks ?? {}));
    return Array.from(seen).filter((f) => available.has(f));
  }, [pathResult]);

  // Top drivers for shifting attribution table when in factor view.
  const topShiftingFactors = useMemo(() => {
    if (!pathResult) return [];
    const maxAbs = new Map<string, number>();
    for (const cp of pathResult.checkpoints) {
      for (const [f, v] of Object.entries(cp.by_factor_cumulative)) {
        maxAbs.set(f, Math.max(maxAbs.get(f) ?? 0, Math.abs(v)));
      }
    }
    return Array.from(maxAbs.entries())
      .filter(([, v]) => v > 1e-5)
      .sort((a, b) => b[1] - a[1])
      .slice(0, 10)
      .map(([f]) => f);
  }, [pathResult]);

  // A saved path for another book is stated on that book's own value and currency.
  const pathIsActiveBook = !pathResult || pathResult.portfolio_key === activeScopeKey;
  const nav = pathIsActiveBook ? activeNav : pathResult.portfolio_nav ?? null;
  const currency = pathIsActiveBook
    ? activeCurrency
    : ((pathResult.reporting_currency as DisplayCurrency | null) ?? activeCurrency);
  const showMoney = Boolean(chartUnits === "money" && nav != null && nav > 0);
  const fmtPnl = (pct: number, digits = 2) =>
    showMoney && nav != null ? formatSignedCurrency(pct * nav, currency) : signedPct(pct, digits);

  function factorLabel(key: string): string {
    const jaF = lang === "ja" ? ja?.factors[key] : undefined;
    return jaF ? `${jaF.short} (${key})` : factorDisplayName(factorMeta, key, "short");
  }

  function groupLabel(group: string): string {
    if (lang === "ja") {
      return ja?.groups[group] ?? group;
    }
    return group.charAt(0).toUpperCase() + group.slice(1);
  }

  return (
    <section className="hz-area" aria-label={t("Multi-horizon macro stress")}>
      <div className="result-card hz-box hz-comp">
        <div className="card-heading">
          <div>
            <p className="eyebrow">
              <Layers size={12} aria-hidden="true" />{" "}
              {lang === "ja" ? "統合マルチホライズン・マクロストレス" : "Unified multi-horizon macro stress"}
            </p>
            <h2>{t("Multi-horizon trajectory studio")}</h2>
            <p className="muted card-subtitle">
              {lang === "ja"
                ? "複数ホライズン（1W〜3Y）のマクロショック推移を1画面に統合。LLM生成・$0決定論プリセット・保存済みシナリオ統合の3経路から複利パス損益と寄与変化を分析します。"
                : "Merge multiple future horizons (1W–3Y) into one trajectory view — via one-shot LLM macro staging, $0 deterministic presets, or merging saved browser scenarios."}
            </p>
            {isAdmin && liveMtmNav != null && liveMtmNav > 0 ? (
              <div className="wm-mtm-bar" style={{ marginTop: 10, marginBottom: 0 }}>
                <span>
                  {lang === "ja" ? "現在MTM純資産 (NAV):" : "Live MTM NAV:"}{" "}
                  <strong>
                    {formatCurrency(liveMtmNav, liveMtmCurrency ?? activeCurrency ?? "USD")}
                  </strong>
                </span>
                <span className="muted">
                  {lang === "ja"
                    ? "各ホライズンの損益とストレス後時価に自動反映されます"
                    : "Automatically applied to starting, trough, and terminal horizon MTM"}
                </span>
              </div>
            ) : null}
          </div>
          <ChoiceGroup<HorizonBuilderMode>
            ariaLabel={lang === "ja" ? "マルチホライズン入力モード" : "Multi-horizon mode"}
            className="segmented hz-mode"
            value={builderMode}
            onChange={(mode) => {
              setBuilderMode(mode);
              setError(null);
            }}
            options={[
              { key: "llm", label: lang === "ja" ? "AIマクロ生成" : "AI Macro Path" },
              { key: "sandbox", label: lang === "ja" ? "プリセット ($0)" : "Macro Presets ($0)" },
              {
                key: "merge",
                label:
                  lang === "ja"
                    ? `保存統合 (${mergeCandidates.length})`
                    : `Merge (${mergeCandidates.length})`
              }
            ]}
          />
        </div>

        <div className="opt-row" style={{ alignItems: "flex-end" }}>
          <div className="opt-fld">
            <span>
              {lang === "ja" ? "ウェイト推移方式" : "Path compounding"}
              {recalcBusy ? (
                <span style={{ color: "var(--accent-ink)", fontWeight: 500 }}>
                  {" "}
                  · {lang === "ja" ? "更新中…" : "Updating…"}
                </span>
              ) : null}
            </span>
            <ChoiceGroup<HorizonWeightMode>
              ariaLabel={lang === "ja" ? "ウェイト推移方式" : "Path weight mode"}
              className="segmented"
              value={weightMode}
              onChange={(mode) => void handleWeightModeChange(mode)}
              options={[
                { key: "buy_and_hold", label: lang === "ja" ? "バイ＆ホールド" : "Buy & hold" },
                { key: "rebalanced", label: lang === "ja" ? "リバランス" : "Rebalanced" }
              ]}
            />
          </div>
          {builderMode === "llm" ? (
            <div className="opt-fld">
              <span>
                {lang === "ja" ? "ホライズン軸" : "Horizon grid"}
              </span>
              <ChoiceGroup<HorizonPresetKey>
                ariaLabel={lang === "ja" ? "ホライズン期間グリッド" : "Horizon grid preset"}
                className="segmented"
                value={presetGrid}
                onChange={setPresetGrid}
                options={[
                  { key: "tactical", label: "1W · 1M · 3M · 6M · 1Y" },
                  { key: "institutional", label: "3M · 1Y · 2Y · 3Y" }
                ]}
              />
            </div>
          ) : null}
        </div>

        {builderMode === "llm" ? (
          <div className="hz-area hz-llm">
            <div className="wm-inline-row hz-chips">
              <button
                type="button"
                className={`chip${isAutoPrompt ? " active" : ""}`}
                onClick={() => {
                  setPromptMode("auto");
                  setSelectedSampleKey("");
                  setPromptText("");
                }}
              >
                {lang === "ja" ? "✨ AI提案（マルチ期間）" : "✨ Auto (Suggest macro path)"}
              </button>
              {scenarios.map((sc) => {
                const jaSample = lang === "ja" ? ja?.samples[sc.key] : undefined;
                return (
                  <button
                    key={sc.key}
                    type="button"
                    className={`chip${!isAutoPrompt && selectedSampleKey === sc.key ? " active" : ""}`}
                    onClick={() => {
                      setPromptMode("custom");
                      setSelectedSampleKey(sc.key);
                      setPromptText(jaSample?.text ?? sc.text);
                    }}
                  >
                    {jaSample?.name ?? sc.name}
                  </button>
                );
              })}
            </div>
            {isAutoPrompt ? (
              <div className="wm-mtm-bar" style={{ marginBottom: 8 }}>
                <span>
                  <strong>
                    {lang === "ja"
                      ? "AIが足元の市場環境から仮説推移を構築します"
                      : "AI will construct a hypothetical multi-horizon macro path"}
                  </strong>{" "}
                  <span className="muted">
                    {lang === "ja"
                      ? "— 最新ニュース・日米金利カーブ・為替から全期間を一括生成します（下の欄は任意）。"
                      : "— Grounded in live news, US & Japan yield curves, and FX. Leave blank or add an optional focus below."}
                  </span>
                </span>
              </div>
            ) : null}
            <label className="opt-fld">
              <span>
                {isAutoPrompt
                  ? lang === "ja"
                    ? "任意の着目ポイント（空欄なら完全AIおまかせ）"
                    : "Optional focus angle (leave blank for full AI auto)"
                  : lang === "ja"
                    ? "マクロストレス・ナラティブ"
                    : "Macro stress narrative"}
              </span>
              <textarea
                rows={isAutoPrompt ? 2 : 3}
                value={promptText}
                aria-invalid={!validPrompt}
                onChange={(e) => {
                  setPromptText(e.target.value);
                  if (!isAutoPrompt) setSelectedSampleKey("");
                }}
                onKeyDown={(e) => {
                  if (!e.nativeEvent.isComposing && (e.metaKey || e.ctrlKey) && e.key === "Enter" && !busy && validPrompt) {
                    e.preventDefault();
                    void handleRunLlmHorizons();
                  }
                }}
                placeholder={
                  isAutoPrompt
                    ? lang === "ja"
                      ? "空欄のまま実行するか、気になるテーマ（例：米金利・日銀・AI投資）だけ入力…"
                      : "Leave blank to let AI suggest a current stress path, or add an optional focus…"
                    : lang === "ja"
                      ? "例：日銀が6ヶ月で+75bps利上げし、米景気減速と重なって円キャリー巻き戻しが進行。1W〜1Mで急落し、1Yにかけて正常化するシナリオ…"
                      : "e.g. BoJ hikes 75 bps over 6 months while US growth slows into recession; acute yen carry unwind at 1W–1M, earnings pressure at 3M–6M, normalization by 1Y…"
                }
              />
              {!validPrompt && <span className="field-note" role="status">
                {lang === "ja" ? "10〜2,000文字で入力してください。" : "Use 10–2,000 characters."}
              </span>}
            </label>
            <div className="wm-inline-row">
              <button
                type="button"
                className="primary-button"
                disabled={busy || !validPrompt}
                onClick={() => void handleRunLlmHorizons()}
              >
                <Sparkles size={14} aria-hidden="true" />{" "}
                {busy
                  ? lang === "ja"
                    ? "推移を生成中…"
                    : "Generating trajectory…"
                  : isAutoPrompt
                    ? lang === "ja"
                      ? "AIおまかせ推移を生成"
                      : "Generate AI-suggested trajectory"
                    : lang === "ja"
                      ? "マルチホライズン推移を生成"
                      : "Generate trajectory"}
              </button>
              <span className="meta-pill" data-testid="horizons-ai-cost-disclosure">
                {lang === "ja"
                  ? "サービスAI利用 · 利用者課金なし（仮説）"
                  : "Uses service AI · no end-user charge (hypothetical)"}
              </span>
              <span className="field-note">
                {lang === "ja"
                  ? "最新ニュース・日米金利カーブ・過去ショック幅を根拠に全期間を一括生成します。"
                  : "Grounded in live news, US & Japan yield curves, and historical stress ranges."}
              </span>
            </div>
          </div>
        ) : null}

        {builderMode === "sandbox" ? (
          <div className="hz-grid">
            {MACRO_SANDBOX_PRESETS.map((preset) => (
              <div key={preset.key} className="opt-box">
                <div className="opt-head">
                  <strong>{lang === "ja" ? preset.labelJa : preset.labelEn}</strong>
                  <span className="muted">
                    {preset.checkpoints.map((c) => c.label).join(" → ")}
                  </span>
                </div>
                <p className="muted" style={{ margin: 0, fontSize: "0.82rem", lineHeight: 1.45 }}>
                  {lang === "ja" ? preset.narrativeJa : preset.narrativeEn}
                </p>
                <button
                  type="button"
                  className="ghost-button"
                  disabled={busy}
                  onClick={() => void handleRunSandboxPreset(preset)}
                >
                  <Play size={13} aria-hidden="true" />{" "}
                  {lang === "ja" ? "この推移を実行 ($0 LLM)" : "Run trajectory ($0 LLM)"}
                </button>
              </div>
            ))}
          </div>
        ) : null}

        {builderMode === "merge" ? (
          <div className="hz-area">
            {mergeCandidates.length < 2 ? (
              <p className="muted">
                {lang === "ja"
                  ? "統合するには、まず「シナリオ」画面で2件以上のシナリオを実行（またはブラウザ保存）してください。"
                  : "Run or save at least 2 scenarios in the Scenario area first, then assign each a future horizon here to merge them into one unified trajectory."}
              </p>
            ) : (
              <>
                <p className="muted">
                  {lang === "ja"
                    ? "ブラウザ保存済み・セッション実行済みのシナリオから2〜5件を選び、それぞれに異なるホライズン期間を割り当てて1本の推移に統合します（$0 LLM）。"
                    : "Assign distinct horizon slots to 2–5 browser-saved or session scenarios and stitch them into one unified compounded trajectory ($0 LLM)."}
                </p>
                <div className="opt-stack">
                  {mergeCandidates.map((cand) => {
                    const assigned = mergeSlots[cand.id] ?? 0;
                    const impliedW = cand.result.pnl_uncertainty?.horizon_weeks;
                    const hasHorizonMismatch =
                      assigned > 0 &&
                      typeof impliedW === "number" &&
                      Number.isFinite(impliedW) &&
                      impliedW > 0 &&
                      Math.max(assigned / impliedW, impliedW / assigned) >= 2.0;
                    return (
                      <div key={cand.id} className={`hz-merge${assigned ? " is-picked" : ""}`}>
                        <div>
                          <strong>{cand.name}</strong>
                          <span className="muted">
                            {cand.source === "browser"
                              ? lang === "ja"
                                ? "ブラウザ保存"
                                : "Browser saved"
                              : lang === "ja"
                                ? "セッション履歴"
                                : "Session run"}{" "}
                            · {cand.portfolioName} ·{" "}
                            <span className={cand.totalPnl < 0 ? "down" : "up"}>
                              {signedPct(cand.totalPnl, 1)}
                            </span>
                            {hasHorizonMismatch && impliedW != null ? (
                              <>
                                {" · "}
                                <span className="down">
                                  {lang === "ja"
                                    ? `元の想定期間 約${impliedW.toFixed(0)}週 ≠ 割当${assigned}週`
                                    : `source ~${impliedW.toFixed(0)}w ≠ ${assigned}w slot`}
                                </span>
                              </>
                            ) : null}
                          </span>
                        </div>
                        <select
                          aria-label={
                            lang === "ja"
                              ? `${cand.name}のホライズン期間`
                              : `Horizon slot for ${cand.name}`
                          }
                          value={assigned}
                          onChange={(e) => {
                            const v = Number(e.target.value);
                            setMergeSlots((prev) => {
                              const next = { ...prev };
                              if (v <= 0) delete next[cand.id];
                              else next[cand.id] = v;
                              return next;
                            });
                          }}
                        >
                          <option value={0}>
                            {lang === "ja" ? "— 含めない —" : "— Exclude —"}
                          </option>
                          {AVAILABLE_HORIZON_SLOTS.map((slot) => (
                            <option key={slot.horizon_weeks} value={slot.horizon_weeks}>
                              {slot.label} ({slot.horizon_weeks}w)
                            </option>
                          ))}
                        </select>
                      </div>
                    );
                  })}
                </div>
                <div className="wm-inline-row">
                  <button
                    type="button"
                    className="primary-button"
                    disabled={busy}
                    onClick={() => void handleMergeSelectedScenarios()}
                  >
                    <GitMerge size={14} aria-hidden="true" />{" "}
                    {busy
                      ? stageText ?? (lang === "ja" ? "統合中…" : "Merging…")
                      : lang === "ja"
                        ? "選択シナリオを1画面に統合 ($0 LLM)"
                        : "Merge into single view ($0 LLM)"}
                  </button>
                  <button
                    type="button"
                    className="ghost-button"
                    disabled={busy}
                    onClick={() => void handleSynthesizeMergedLlm()}
                  >
                    <Sparkles size={14} aria-hidden="true" /> {t("Synthesize coherent path (AI)")}
                  </button>
                </div>
              </>
            )}
          </div>
        ) : null}

        {busy ? (
          <div className="hz-prog" role="status" aria-live="polite">
            <div className="wm-inline-row" style={{ gap: 10, minWidth: 0, flexWrap: "nowrap" }}>
              <span className="hz-dot" aria-hidden="true" />
              <div style={{ display: "grid", gap: 2, minWidth: 0, fontSize: "0.84rem" }}>
                <strong>
                  {reconnecting
                    ? lang === "ja"
                      ? "接続を再確立しています…"
                      : "Reconnecting to stream…"
                    : stageText ?? (lang === "ja" ? "処理中…" : "Computing…")}
                </strong>
                <span className="muted">
                  {busyUsesAi
                    ? elapsedSec > 0
                      ? lang === "ja"
                        ? `経過 ${elapsedSec}秒 · 初回AI生成は最大1〜2分かかります`
                        : `${elapsedSec}s elapsed · first-time AI runs can take 1–2 min`
                      : lang === "ja"
                        ? "初回AI生成は最大1〜2分かかる場合があります"
                        : "First-time AI runs can take 1–2 minutes"
                    : elapsedSec > 0
                      ? lang === "ja"
                        ? `経過 ${elapsedSec}秒 · 決定論エンジンで計算中（$0・AI不使用）`
                        : `${elapsedSec}s elapsed · deterministic engine ($0 · no AI)`
                      : lang === "ja"
                        ? "決定論エンジンで計算中（$0・AI不使用）"
                        : "Deterministic engine calculation ($0 · no AI)"}
                </span>
              </div>
            </div>
            <button type="button" className="ghost-button" onClick={stopRequest}>
              <X size={13} aria-hidden="true" /> {t("Cancel")}
            </button>
          </div>
        ) : null}

        {error ? (
          <ErrorNotice
            variant="inline"
            error={error}
            onRetry={lastActionRef.current ? retryLastAction : undefined}
          />
        ) : null}
      </div>

      {pathResult ? (
        <div className="hz-area hz-res">
          {/* 1. Unified Hero KPI Band + Actions */}
          <div className="result-card hz-box">
            <div className="opt-head" style={{ alignItems: "flex-start" }}>
              <div>
                <span className="eyebrow">
                  {(lang === "ja"
                    ? ja?.portfolios[pathResult.portfolio_key]?.name ?? pathResult.portfolio_name
                    : pathResult.portfolio_name)}{" "}
                  · {pathResult.as_of} ·{" "}
                  {pathResult.weight_mode === "buy_and_hold"
                    ? lang === "ja"
                      ? "バイ＆ホールド複利"
                      : "Buy & hold compounded"
                    : lang === "ja"
                      ? "期間リバランス"
                      : "Period rebalanced"}
                  {pathResult.is_dollar_neutral
                    ? lang === "ja"
                      ? " · ドル中立L/S"
                      : " · Dollar-neutral L/S"
                    : ""}
                </span>
                <h3>
                  {pathResult.checkpoints.map((c) => c.label).join(" → ")}
                </h3>
              </div>
              <div className="wm-inline-row hz-actions">
                {nav != null ? (
                  <ChoiceGroup<"pct" | "money">
                    ariaLabel={lang === "ja" ? "表示単位" : "Trajectory units"}
                    className="segmented"
                    value={chartUnits}
                    onChange={setChartUnits}
                    options={[
                      { key: "pct", label: "%" },
                      { key: "money", label: currency }
                    ]}
                  />
                ) : null}
                <button
                  type="button"
                  className="ghost-button"
                  onClick={() => void handleSavePathToBrowser()}
                >
                  <Save size={14} aria-hidden="true" />{" "}
                  {lang === "ja" ? "ブラウザに保存" : "Save to browser"}
                </button>
                <button
                  type="button"
                  className="ghost-button"
                  onClick={() =>
                    triggerJsonDownload(
                      `nami_horizon_${pathResult.portfolio_key}_${pathResult.as_of}.json`,
                      pathResult
                    )
                  }
                >
                  <Download size={14} aria-hidden="true" /> JSON
                </button>
              </div>
            </div>

            {savedNotice ? (
              <p className="hz-status">
                {lang === "ja"
                  ? "マルチホライズン推移をこのブラウザに保存しました。"
                  : "Saved multi-horizon trajectory to browser library."}
              </p>
            ) : null}

            {pathResult.portfolio_key !== activeScopeKey ? (
              <div className="wm-alert" role="status" style={{ marginBottom: 10 }}>
                {lang === "ja"
                  ? `表示中の推移は「${pathResult.portfolio_name}」の結果です（現在の選択: ${portfolioName}）。現在のポートフォリオで再実行してください。`
                  : `Showing saved/previous trajectory for ${pathResult.portfolio_name} — active scope is now ${portfolioName}. Re-run to evaluate the current selection.`}
              </div>
            ) : null}

            {isAdmin &&
            ((pathResult.portfolio_nav != null && pathResult.portfolio_nav > 0) ||
              (pathResult.portfolio_key === activeScopeKey && liveMtmNav != null && liveMtmNav > 0)) ? (() => {
              const baseNav =
                pathResult.portfolio_nav != null && pathResult.portfolio_nav > 0
                  ? pathResult.portfolio_nav
                  : pathResult.portfolio_key === activeScopeKey
                    ? (liveMtmNav ?? 0)
                    : 0;
              if (!(baseNav > 0)) return null;
              const mtmCcy =
                pathResult.reporting_currency ||
                (pathResult.portfolio_key === activeScopeKey ? liveMtmCurrency : null) ||
                currency;
              const troughNav = baseNav * (1 + pathResult.summary.trough_pnl);
              const termNav = baseNav * (1 + pathResult.summary.terminal_pnl);
              return (
                <div className="wm-mtm-bar" aria-label="Horizons MTM trajectory summary">
                  <span>
                    {lang === "ja" ? "開始時価 (MTM NAV)" : "Starting MTM NAV"}:{" "}
                    <strong>{formatCurrency(baseNav, mtmCcy)}</strong>
                  </span>
                  <span>
                    {lang === "ja" ? `底 (${pathResult.summary.trough_horizon})` : `Trough (${pathResult.summary.trough_horizon})`}:{" "}
                    <strong className={pathResult.summary.trough_pnl < 0 ? "down" : "up"}>
                      {formatCurrency(troughNav, mtmCcy)} (
                      {formatSignedCurrency(troughNav - baseNav, mtmCcy)})
                    </strong>
                  </span>
                  <span>
                    {lang === "ja" ? "最終時価" : "Terminal MTM"}:{" "}
                    <strong className={pathResult.summary.terminal_pnl < 0 ? "down" : "up"}>
                      {formatCurrency(termNav, mtmCcy)} (
                      {formatSignedCurrency(termNav - baseNav, mtmCcy)})
                    </strong>
                  </span>
                </div>
              );
            })() : null}

            <div className="wm-strip" style={{ marginBottom: 0 }}>
              <div className="wm-kpi">
                <span className="wm-kpi-label">
                  {lang === "ja" ? "最大ドローダウン（底）" : "Trough drawdown"}
                </span>
                <strong className={`wm-kpi-val ${pathResult.summary.trough_drawdown < 0 ? "down" : "up"}`}>
                  {signedPct(pathResult.summary.trough_drawdown, 2)}
                </strong>
                <span className="wm-kpi-sub">
                  {lang === "ja"
                    ? `${pathResult.summary.trough_horizon}時点 · 累積 ${fmtPnl(pathResult.summary.trough_pnl, 1)}`
                    : `At ${pathResult.summary.trough_horizon} · ${fmtPnl(pathResult.summary.trough_pnl, 1)} total`}
                </span>
              </div>
              <div className="wm-kpi">
                <span className="wm-kpi-label">
                  {lang === "ja" ? "最終ホライズン P&L" : "Terminal P&L"}
                </span>
                <strong className={`wm-kpi-val ${pathResult.summary.terminal_pnl < 0 ? "down" : "up"}`}>
                  {fmtPnl(pathResult.summary.terminal_pnl, 2)}
                </strong>
                <span className="wm-kpi-sub">
                  {pathResult.checkpoints[pathResult.checkpoints.length - 1]?.label}
                  {nav != null
                    ? ` · ${formatCurrency(nav * (1 + pathResult.summary.terminal_pnl), currency)}`
                    : ""}
                </span>
              </div>
              {pathResult.summary.terminal_active_return != null && pathResult.benchmark_ticker ? (
                <div className="wm-kpi">
                  <span className="wm-kpi-label">
                    {lang === "ja" ? "最終超過リターン" : "Terminal active return"}
                  </span>
                  <strong
                    className={`wm-kpi-val ${pathResult.summary.terminal_active_return < 0 ? "down" : "up"}`}
                  >
                    {fmtPnl(pathResult.summary.terminal_active_return, 2)}
                  </strong>
                  <span className="wm-kpi-sub">
                    {lang === "ja"
                      ? `対 ${pathResult.benchmark_ticker}`
                      : `vs ${pathResult.benchmark_ticker}`}
                  </span>
                </div>
              ) : null}
              {pathResult.summary.peak_driver_factor ? (
                <div className="wm-kpi">
                  <span className="wm-kpi-label">
                    {lang === "ja" ? "最大寄与ファクター" : "Primary cumulative driver"}
                  </span>
                  <strong className="wm-kpi-val">{factorLabel(pathResult.summary.peak_driver_factor)}</strong>
                  <span
                    className={`wm-kpi-sub ${
                      (pathResult.summary.peak_driver_pnl ?? 0) < 0 ? "down" : "up"
                    }`}
                  >
                    {fmtPnl(pathResult.summary.peak_driver_pnl ?? 0, 2)}
                  </span>
                </div>
              ) : null}
            </div>
          </div>

          {/* 2. Trajectory Chart Card */}
          <div className="result-card fullscreen-surface" ref={chartCardRef}>
            <div className="card-heading">
              <div>
                <h3>{lang === "ja" ? "ホライズン別 ポートフォリオ損益推移" : "Portfolio P&L trajectory across horizons"}</h3>
                <p className="muted card-subtitle">
                  {lang === "ja"
                    ? "各ホライズンの複利累積損益・ベンチマーク推移・±1σ固有ボラ分散フロア（信頼区間ではありません）"
                    : "Compounded cumulative P&L path, benchmark trajectory, and ±1σ empirical residual dispersion floor (not a confidence interval)."}
                </p>
              </div>
              <FullscreenButton
                controller={chartFs}
                surface={lang === "ja" ? "マルチホライズン推移チャート" : "multi-horizon trajectory chart"}
              />
            </div>
            <div className="wm-inline-row" data-testid="horizons-basis-strip" style={{ gap: 6, flexWrap: "wrap", marginBottom: 8, fontSize: "0.74rem" }}>
              <span className="meta-pill">
                {lang === "ja" ? `基準日 ${pathResult.as_of}` : `As of ${pathResult.as_of}`}
              </span>
              <span className="meta-pill">
                {pathResult.weight_mode === "buy_and_hold"
                  ? lang === "ja" ? "複利累積 (Buy & hold)" : "Cumulative compounded (Buy & hold)"
                  : lang === "ja" ? "期間リバランス" : "Period rebalanced"}
              </span>
              <span className="meta-pill">
                {pathResult.source_mode === "llm"
                  ? lang === "ja" ? "AIマクロ経路（仮説）" : "AI macro path (hypothetical)"
                  : lang === "ja" ? "決定論エンジン ($0・AI不使用)" : "Deterministic engine ($0 · No AI)"}
              </span>
              <span className="muted">
                {lang === "ja"
                  ? "※ シナリオ累積損益は各期間の単独ショック（レッグ）を基準時価から複利合算した仮説値です。"
                  : "Cumulative trajectory compounds each checkpoint leg relative to starting valuation (separate from single-leg shocks)."}
              </span>
            </div>
            <HorizonTrajectoryChart
              path={pathResult}
              showDollars={showMoney}
              nav={nav}
              currency={currency}
              height={chartFs.isFullscreen ? 520 : 320}
            />
          </div>

          {/* 3. Macro Narrative, Assumptions & Macro-First Decomposition */}
          {(() => {
            const activePreset = activePresetKey
              ? MACRO_SANDBOX_PRESETS.find((p) => p.key === activePresetKey) ?? null
              : null;
            const displayNarrative = activePreset
              ? lang === "ja"
                ? activePreset.narrativeJa
                : activePreset.narrativeEn
              : pathResult.narrative;
            const displayAssumptions = activePreset
              ? lang === "ja"
                ? activePreset.assumptionsJa
                : activePreset.assumptionsEn
              : pathResult.macro_assumptions;
            const weeksSuffix = lang === "ja" ? "週" : "w";
            if (!displayNarrative && displayAssumptions.length === 0) return null;
            return (
              <div className="result-card">
                <div className="card-heading">
                  <div>
                    <h3>{lang === "ja" ? "マクロ前提・フェーズ解説" : "Macro thesis & staged assumptions"}</h3>
                  </div>
                </div>
                {displayNarrative ? <p style={{ margin: 0, fontSize: "0.9rem", lineHeight: 1.55, color: "var(--text-2)" }}>{displayNarrative}</p> : null}
                {displayAssumptions.length > 0 ? (
                  <ul style={{ margin: 0, paddingLeft: 18, display: "grid", gap: 4, fontSize: "0.82rem", color: "var(--text-2)" }}>
                    {displayAssumptions.map((line, i) => (
                      <li key={i}>{line}</li>
                    ))}
                  </ul>
                ) : null}
                <div className="hz-stages">
                  {pathResult.checkpoints.map((cp) => {
                    const note = activePreset
                      ? lang === "ja"
                        ? activePreset.notesJa[cp.label] ?? cp.narrative_note
                        : activePreset.checkpoints.find((c) => c.label === cp.label)?.narrative_note ??
                          cp.narrative_note
                      : cp.narrative_note;
                    return (
                      <div key={cp.label} className="opt-box" style={{ gap: 4, padding: "8px 10px", fontSize: "0.8rem" }}>
                        <div className="opt-head" style={{ fontFamily: "var(--font-mono)", fontSize: "0.76rem" }}>
                          <strong>
                            {cp.label} ({cp.horizon_weeks}
                            {weeksSuffix})
                          </strong>
                          <span className={cp.cumulative_pnl < 0 ? "down" : "up"}>
                            {fmtPnl(cp.cumulative_pnl, 1)}
                          </span>
                        </div>
                        {note ? <p className="muted" style={{ margin: "2px 0 0", lineHeight: 1.4 }}>{note}</p> : null}
                        <div className="wm-inline-row muted" style={{ gap: "4px 10px", fontSize: "0.74rem" }}>
                          <span>
                            {lang === "ja" ? "マクロ連動" : "Macro-implied"}:{" "}
                            {signedPct(cp.macro_implied_cumulative_pnl, 1)}
                          </span>
                          {Math.abs(cp.override_delta_cumulative_pnl) > 1e-4 ? (
                            <span>
                              {lang === "ja" ? "上書き差分" : "Overrides"}:{" "}
                              {signedPct(cp.override_delta_cumulative_pnl, 1)}
                            </span>
                          ) : null}
                          {Math.abs(cp.limited_liability_floor_delta) > 1e-5 ? (
                            <span>
                              {lang === "ja" ? "下限調整" : "Price floor"}:{" "}
                              {signedPct(cp.limited_liability_floor_delta, 1)}
                            </span>
                          ) : null}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            );
          })()}

          {/* 4. Interactive Term-Structure Macro & Factor Matrix */}
          <div className="result-card">
            <div className="card-heading">
              <div>
                <h3>
                  <SlidersHorizontal size={15} aria-hidden="true" />{" "}
                  {lang === "ja"
                    ? "ホライズン別 マクロ・ファクターショック行列（編集可）"
                    : "Term-structure macro & factor matrix (editable)"}
                </h3>
                <p className="muted card-subtitle">
                  {lang === "ja"
                    ? "セルを編集して「再計算 ($0 LLM)」を押すと、全ホライズンの相関補完・妥当性・複利P&Lを即時更新します（TNXはbps、その他は%）。"
                    : "Edit any anchor cell and click Recalculate ($0 LLM) to update conditional completion, dual plausibility, and compounded P&L (TNX in bps; others in %)."}
                </p>
              </div>
              <div className="card-heading-actions">
                <ChoiceGroup<MatrixViewMode>
                  ariaLabel={lang === "ja" ? "ショック表示形式" : "Shock matrix view"}
                  className="segmented"
                  value={matrixView}
                  onChange={setMatrixView}
                  options={[
                    { key: "cumulative", label: lang === "ja" ? "累積" : "Cumulative" },
                    { key: "leg", label: lang === "ja" ? "期間増分" : "Leg change" }
                  ]}
                />
                {draftDirty ? (
                  <button
                    type="button"
                    className="primary-button"
                    disabled={recalcBusy}
                    onClick={() => void handleRecalculateDraft()}
                  >
                    <RefreshCw size={13} aria-hidden="true" />{" "}
                    {recalcBusy
                      ? lang === "ja"
                        ? "再計算中…"
                        : "Recalculating…"
                      : lang === "ja"
                        ? "再計算 ($0 LLM)"
                        : "Recalculate ($0 LLM)"}
                  </button>
                ) : null}
              </div>
            </div>

            <TableScroll>
              <table>
                <thead>
                  <tr>
                    <th>{t("Factor")}</th>
                    {pathResult.checkpoints.map((cp) => (
                      <th key={cp.label} className="num">
                        {cp.label}{" "}
                        <span className="muted">
                          ({cp.horizon_weeks}
                          {lang === "ja" ? "週" : "w"})
                        </span>
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {matrixFactors.map((factor) => {
                    const unit = factorUnit(factorMeta, factor);
                    const isYield = unit === "yield_change";
                    return (
                      <tr key={factor}>
                        <td>
                          <strong>{factorLabel(factor)}</strong>
                          <span className="hz-tag">
                            {isYield ? "bps" : unit === "log_return" ? "log %" : "%"}
                          </span>
                        </td>
                        {pathResult.checkpoints.map((cp, cpIdx) => {
                          const draftCp = draftCheckpoints[cpIdx];
                          const isMacroAnchor =
                            draftCp &&
                            Object.prototype.hasOwnProperty.call(draftCp.macro_anchors, factor);
                          const isOverride =
                            draftCp &&
                            Object.prototype.hasOwnProperty.call(draftCp.overrides, factor);
                          const displayVal =
                            matrixView === "cumulative"
                              ? cp.completed_shocks[factor] ?? 0
                              : cp.leg_shocks[factor] ?? 0;

                          const editableDecimal = isMacroAnchor
                            ? draftCp.macro_anchors[factor]
                            : isOverride
                              ? draftCp.overrides[factor]
                              : cp.completed_shocks[factor] ?? 0;
                          const inputDisplay = isYield
                            ? Math.round(editableDecimal * 10_000)
                            : Number(factorShockToInputValue(factor, editableDecimal, factorMeta).toFixed(1));

                          return (
                            <td key={`${factor}-${cp.label}`} className="num">
                              {matrixView === "cumulative" ? (
                                <div className="hz-edit">
                                  <NumberField
                                    step={isYield ? 5 : 0.5}
                                    value={inputDisplay}
                                    aria-label={`${factor} ${cp.label}`}
                                    onCommit={(n) => handleEditCell(cpIdx, factor, n)}
                                  />
                                  <span
                                    className={`hz-tag ${
                                      isMacroAnchor
                                        ? "is-macro"
                                        : isOverride
                                          ? "is-override"
                                          : "is-implied"
                                    }`}
                                  >
                                    {isMacroAnchor
                                      ? lang === "ja"
                                        ? "マクロ"
                                        : "Macro"
                                      : isOverride
                                        ? lang === "ja"
                                          ? "上書き"
                                          : "Override"
                                        : lang === "ja"
                                          ? "補完"
                                          : "Implied"}
                                  </span>
                                </div>
                              ) : (
                                <span>{formatFactorShock(factor, displayVal, factorMeta, 1)}</span>
                              )}
                            </td>
                          );
                        })}
                      </tr>
                    );
                  })}
                  <tr>
                    <td>
                      <strong>
                        {lang === "ja" ? "累積妥当性 p(t₅)" : "Cumulative plausibility"}
                      </strong>
                    </td>
                    {pathResult.checkpoints.map((cp) => (
                      <td key={`cum-p-${cp.label}`} className="num">
                        <span
                          className={`plausibility-pill is-${cp.cumulative_plausibility.plausibility_band}`}
                        >
                          {plausibilityLabel(cp.cumulative_plausibility.plausibility_band, lang)} · d=
                          {cp.cumulative_plausibility.mahalanobis_distance.toFixed(1)}
                        </span>
                      </td>
                    ))}
                  </tr>
                  <tr>
                    <td>
                      <strong>
                        {lang === "ja" ? "期間遷移妥当性 (AR1)" : "Leg transition (AR1)"}
                      </strong>
                    </td>
                    {pathResult.checkpoints.map((cp) => (
                      <td key={`leg-p-${cp.label}`} className="num">
                        <span
                          className={`plausibility-pill is-${cp.leg_plausibility.plausibility_band}`}
                        >
                          {plausibilityLabel(cp.leg_plausibility.plausibility_band, lang)} · d=
                          {cp.leg_plausibility.mahalanobis_distance.toFixed(1)}
                        </span>
                      </td>
                    ))}
                  </tr>
                </tbody>
              </table>
            </TableScroll>
          </div>

          {/* 5. Shifting Driver Attribution Across Horizons */}
          <div className="result-card">
            <div className="card-heading">
              <div>
                <h3>
                  {lang === "ja"
                    ? "ホライズン別の要因寄与シフト（Conditional Shapley）"
                    : "Shifting driver attribution across horizons"}
                </h3>
                <p className="muted card-subtitle">
                  {lang === "ja"
                    ? "各ホライズン時点における累積ファクター寄与（全期間合計が線形ファクターP&Lに厳密一致）"
                    : "Cumulative Conditional Shapley attribution by horizon (exact path-consistent reconciliation to factor P&L)."}
                </p>
              </div>
              <ChoiceGroup<AttributionRollupMode>
                ariaLabel={lang === "ja" ? "寄与集計単位" : "Attribution rollup"}
                className="segmented"
                value={attrMode}
                onChange={setAttrMode}
                options={[
                  { key: "group", label: lang === "ja" ? "グループ別" : "By group" },
                  { key: "factor", label: lang === "ja" ? "上位ファクター" : "Top factors" }
                ]}
              />
            </div>

            <TableScroll>
              <table>
                <thead>
                  <tr>
                    <th>{attrMode === "group" ? t("Group") : t("Factor")}</th>
                    {pathResult.checkpoints.map((cp) => (
                      <th key={`attr-${cp.label}`} className="num">
                        {cp.label}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {attrMode === "group"
                    ? ["macro", "market", "sector", "style"].map((g) => (
                        <tr key={g}>
                          <td>
                            <strong>{groupLabel(g)}</strong>
                          </td>
                          {pathResult.checkpoints.map((cp) => {
                            const v = cp.by_group_cumulative[g] ?? 0;
                            return (
                              <td
                                key={`${g}-${cp.label}`}
                                className={`num ${v < -1e-5 ? "down" : v > 1e-5 ? "up" : ""}`}
                              >
                                {fmtPnl(v, 2)}
                              </td>
                            );
                          })}
                        </tr>
                      ))
                    : topShiftingFactors.map((f) => (
                        <tr key={f}>
                          <td>
                            <strong>{factorLabel(f)}</strong>
                          </td>
                          {pathResult.checkpoints.map((cp) => {
                            const v = cp.by_factor_cumulative[f] ?? 0;
                            return (
                              <td
                                key={`${f}-${cp.label}`}
                                className={`num ${v < -1e-5 ? "down" : v > 1e-5 ? "up" : ""}`}
                              >
                                {fmtPnl(v, 2)}
                              </td>
                            );
                          })}
                        </tr>
                      ))}
                </tbody>
              </table>
            </TableScroll>
          </div>

          {/* 6. Holdings Path Table */}
          <div className="result-card">
            <div className="card-heading">
              <div>
                <h3>
                  {lang === "ja"
                    ? "銘柄別ホライズン推移・最大下落幅"
                    : "Holdings trajectory & max drawdown"}
                </h3>
                <p className="muted card-subtitle">
                  {lang === "ja"
                    ? "各銘柄の期間別ポートフォリオ寄与（P&L）と銘柄単体の最大ドローダウン"
                    : "Per-holding cumulative portfolio P&L contribution across horizons plus standalone trough drawdown."}
                </p>
              </div>
            </div>
            <TableScroll>
              <table>
                <thead>
                  <tr>
                    <th>{t("Ticker")}</th>
                    <th className="num">{t("Weight")}</th>
                    {pathResult.checkpoints.map((cp) => (
                      <th key={`h-${cp.label}`} className="num">
                        {cp.label}
                      </th>
                    ))}
                    <th className="num">{lang === "ja" ? "最大下落" : "Max DD"}</th>
                  </tr>
                </thead>
                <tbody>
                  {pathResult.holdings_trajectory.map((row) => (
                    <tr key={row.ticker}>
                      <td>
                        <strong>{row.ticker}</strong>
                      </td>
                      <td className="num">{formatPercent(row.initial_weight, 1)}</td>
                      {row.cumulative_pnls.map((val, i) => (
                        <td
                          key={`${row.ticker}-${i}`}
                          className={`num ${val < -1e-5 ? "down" : val > 1e-5 ? "up" : ""}`}
                        >
                          {fmtPnl(val, 2)}
                        </td>
                      ))}
                      <td className={`num ${row.max_drawdown < 0 ? "down" : ""}`}>
                        {signedPct(row.max_drawdown, 1)}{" "}
                        <span className="muted">({row.trough_horizon})</span>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </TableScroll>
          </div>

          {/* Citations & Methodology Note */}
          {(() => {
            const safeCitations = pathResult.citations
              .map((c) => {
                const href = safeHttpUrl(c.url);
                return href ? { ...c, href } : null;
              })
              .filter(
                (item): item is (typeof pathResult.citations)[number] & { href: string } =>
                  item !== null
              );
            if (safeCitations.length === 0) return null;
            return (
              <div className="result-card">
                <h4>{lang === "ja" ? "参照ソース" : "Grounded sources"}</h4>
                <ul className="citation-list">
                  {safeCitations.map((c, idx) => (
                    <li key={`${c.href}-${idx}`}>
                      <a href={c.href} target="_blank" rel="noreferrer">
                        {c.title || c.href}
                      </a>
                    </li>
                  ))}
                </ul>
              </div>
            );
          })()}

          <p className="hint" style={{ margin: 0, fontSize: "0.78rem", lineHeight: 1.45 }}>
            {lang === "ja"
              ? "※本推移は直近156週ベータ・定常相関の外挿およびゼロドリフト前提に基づく仮説シミュレーションであり、予測・投資助言・規制ストレステストではありません。"
              : "Note: Trajectories extrapolate trailing 156-week relative-basis betas and 1-week correlation structure under a zero-drift hypothetical stress framing — not a forecast, investment advice, or regulatory stress test."}
          </p>
        </div>
      ) : null}
    </section>
  );
}
