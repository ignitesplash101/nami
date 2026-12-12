import { Maximize2, Minimize2 } from "lucide-react";
import { useLanguage } from "./i18n";

/** Subset of `useFullscreen`'s return value the button needs — plain props so
 * it renders and tests without mounting the native Fullscreen API. */
export interface FullscreenController {
  isFullscreen: boolean;
  toggle: () => void;
  supported: boolean;
}

const SURFACE_JA: Record<string, string> = {
  "attribution chart": "要因寄与チャート",
  "factor shocks": "ファクターショック表",
  "name-level contribution": "銘柄別寄与表",
  "position valuation": "評価額シミュレーション表",
  "narrative and analogs": "ナラティブと類似イベント",
  "theme sensitivity": "テーマ感応度",
  "book analytics": "ポートフォリオ分析",
  "evidence and bounds": "根拠とレンジ比較",
  "multi-horizon trajectory chart": "マルチホライズン推移チャート"
};

/** Shared fullscreen toggle for chart cards. `surface` names what expands
 * ("contribution waterfall") so the label stays specific across many
 * instances — "View full screen" is ambiguous once several cards have one.
 * The affordance is universal: `useFullscreen` uses the native API where
 * supported and an app-owned expanded-card modal on the same node otherwise
 * (iPhone Safari), so the button no longer gates on `controller.supported`. */
export function FullscreenButton({
  controller,
  surface
}: {
  controller: FullscreenController;
  surface: string;
}) {
  const { lang } = useLanguage();
  const label =
    lang === "ja"
      ? `${SURFACE_JA[surface] ?? surface}を${controller.isFullscreen ? "元に戻す" : "拡大表示"}`
      : `${controller.isFullscreen ? "Collapse" : "Expand"} ${surface}`;
  return (
    <button
      type="button"
      className="methodology-btn"
      onClick={controller.toggle}
      aria-label={label}
      title={label}
    >
      {controller.isFullscreen ? <Minimize2 size={15} /> : <Maximize2 size={15} />}
    </button>
  );
}
