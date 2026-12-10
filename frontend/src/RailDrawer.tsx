import type { ReactNode } from "react";
import { useLanguage } from "./i18n";
import { OverlayShell } from "./OverlayShell";

interface RailDrawerProps {
  isOpen: boolean;
  onClose: () => void;
  children: ReactNode;
}

export function RailDrawer({ isOpen, onClose, children }: RailDrawerProps) {
  const { lang } = useLanguage();
  return (
    <OverlayShell
      isOpen={isOpen}
      onClose={onClose}
      className="rail-drawer-panel"
      ariaLabel={lang === "ja" ? "ポートフォリオ・アクセス設定" : "Portfolio and access settings"}
      title={lang === "ja" ? "ポートフォリオ設定" : "Setup"}
      closeLabel={lang === "ja" ? "設定パネルを閉じる" : "Close setup panel"}
    >
      <div className="rail-drawer-body">{children}</div>
    </OverlayShell>
  );
}
