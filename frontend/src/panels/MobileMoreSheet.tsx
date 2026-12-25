/** Lazy-loaded accessible mobile "More" destination sheet (Phase 81).
 * Mounted only when the user taps "More" on phone/tablet viewports. */
import { useEffect, useRef } from "react";
import { Sparkles, X } from "lucide-react";
import { useFocusTrap } from "../useFocusTrap";

export interface MobileMoreItem {
  key: string;
  label: string;
  description?: string;
}

export function MobileMoreSheet({
  items,
  activeKey,
  lang,
  interactiveAnalysisEnabled,
  onSelect,
  onSwitchPortfolio,
  onOpenAsk,
  onClose
}: {
  items: MobileMoreItem[];
  activeKey: string;
  lang: string;
  interactiveAnalysisEnabled: boolean;
  onSelect: (key: string) => void;
  onSwitchPortfolio: () => void;
  onOpenAsk: () => void;
  onClose: () => void;
}) {
  const firstBtnRef = useRef<HTMLButtonElement | null>(null);
  const sheetRef = useRef<HTMLDivElement | null>(null);
  useFocusTrap(sheetRef, true);

  useEffect(() => {
    const frame = requestAnimationFrame(() => firstBtnRef.current?.focus());
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("keydown", onKey);
    };
  }, [onClose]);

  return (
    <div className="mm-bg" role="presentation" onClick={onClose}>
      <div
        ref={sheetRef}
        className="mm-sheet"
        role="dialog"
        aria-modal="true"
        aria-label={lang === "ja" ? "すべての画面" : "All destinations"}
        onClick={(e) => e.stopPropagation()}
      >
        <header>
          <strong>{lang === "ja" ? "すべての画面" : "Destinations"}</strong>
          <button
            type="button"
            className="methodology-btn"
            aria-label={lang === "ja" ? "閉じる" : "Close"}
            onClick={onClose}
          >
            <X size={16} />
          </button>
        </header>
        <div className="mm-list">
          {items.map((item, idx) => (
            <button
              key={item.key}
              ref={idx === 0 ? firstBtnRef : undefined}
              type="button"
              className={activeKey === item.key ? "active" : undefined}
              aria-current={activeKey === item.key ? "page" : undefined}
              onClick={() => onSelect(item.key)}
            >
              <span>{item.label}</span>
              {item.description ? <small className="muted">{item.description}</small> : null}
            </button>
          ))}
        </div>
        <footer>
          <button type="button" className="ghost-button" onClick={onSwitchPortfolio}>
            {lang === "ja" ? "ポートフォリオ切替" : "Switch portfolio"}
          </button>
          {interactiveAnalysisEnabled ? (
            <button type="button" className="primary-button" onClick={onOpenAsk}>
              <Sparkles size={15} aria-hidden="true" />{" "}
              {lang === "ja" ? "Ask Namiを開く" : "Open Ask Nami"}
            </button>
          ) : null}
        </footer>
      </div>
    </div>
  );
}

export default MobileMoreSheet;
