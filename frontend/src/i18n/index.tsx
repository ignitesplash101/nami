import { createContext, useCallback, useContext, useEffect, useState } from "react";
import type { ReactNode } from "react";
import type { RiskDiagnostic, SupportedLanguage } from "../types";

const STORAGE_KEY = "nami-lang";

export interface JaBundle {
  strings: Record<string, string>;
  factors: Record<string, { short: string; full: string }>;
  samples: Record<string, { name: string; text: string }>;
  portfolios: Record<string, { name: string; description: string }>;
  tags: Record<string, string>;
  events: Record<string, string>;
  sectors: Record<string, string>;
  countries: Record<string, string>;
  groups: Record<string, string>;
  evidenceKeys: Record<string, string>;
  formatDiagnostic: (diagnostic: RiskDiagnostic, factorName: (key: string) => string) => string;
  glossary: Record<string, { term: string; plain: string; detail?: string; naiveDetail?: string }>;
}

interface LanguageContextValue {
  lang: SupportedLanguage;
  setLang: (next: SupportedLanguage) => void;
  toggleLang: () => void;
  ja: JaBundle | null;
  t: (english: string, params?: Record<string, string | number>) => string;
}

function interpolate(template: string, params?: Record<string, string | number>): string {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (_match, key: string) =>
    key in params ? String(params[key]) : `{${key}}`
  );
}

const defaultContext: LanguageContextValue = {
  lang: "en",
  setLang: () => {},
  toggleLang: () => {},
  ja: null,
  t: (english, params) => interpolate(english, params)
};

const LanguageContext = createContext<LanguageContextValue>(defaultContext);

export function readInitialLanguage(): SupportedLanguage {
  if (typeof window === "undefined") return "en";
  try {
    const param = new URLSearchParams(window.location.search).get("lang");
    if (param === "ja" || param === "en") return param;
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored === "ja" || stored === "en") return stored;
  } catch {
    // Storage unavailable; stay on English.
  }
  return "en";
}

const JA_FONT_HREF =
  "https://fonts.googleapis.com/css2?family=Noto+Sans+JP:wght@400;500;600;700&display=swap";

function ensureJapaneseFontLink(): void {
  if (typeof document === "undefined") return;
  if (document.getElementById("nami-font-ja")) return;
  const link = document.createElement("link");
  link.id = "nami-font-ja";
  link.rel = "stylesheet";
  link.href = JA_FONT_HREF;
  document.head.appendChild(link);
}

let cachedJaBundle: JaBundle | null = null;
let jaBundlePromise: Promise<JaBundle> | null = null;

async function loadJaBundle(): Promise<JaBundle> {
  if (cachedJaBundle) return cachedJaBundle;
  if (!jaBundlePromise) {
    jaBundlePromise = import("./ja")
      .then((mod) => {
        cachedJaBundle = mod.JA_BUNDLE;
        return cachedJaBundle;
      })
      .catch((err) => {
        jaBundlePromise = null;
        throw err;
      });
  }
  return jaBundlePromise;
}

/** Provides EN / 日本語 UI state. The Japanese dictionary and Noto Sans JP webfont
 * load lazily only when JA is active, keeping English initial load minimal. */
export function LanguageProvider({ children }: { children: ReactNode }) {
  const [lang, setLangState] = useState<SupportedLanguage>(readInitialLanguage);
  const [ja, setJa] = useState<JaBundle | null>(cachedJaBundle);

  useEffect(() => {
    if (typeof document !== "undefined") {
      document.documentElement.lang = lang;
    }
    if (lang === "ja") {
      ensureJapaneseFontLink();
      if (!ja) {
        let active = true;
        void loadJaBundle()
          .then((bundle) => {
            if (active) setJa(bundle);
          })
          .catch(() => {});
        return () => {
          active = false;
        };
      }
    }
    return undefined;
  }, [lang, ja]);

  const setLang = useCallback((next: SupportedLanguage) => {
    setLangState(next);
    try {
      localStorage.setItem(STORAGE_KEY, next);
    } catch {
      // Private-mode storage failure: language still flips for this session.
    }
  }, []);

  const toggleLang = useCallback(() => {
    setLang(lang === "en" ? "ja" : "en");
  }, [lang, setLang]);

  const t = useCallback(
    (english: string, params?: Record<string, string | number>) => {
      const template = lang === "ja" && ja?.strings[english] ? ja.strings[english] : english;
      return interpolate(template, params);
    },
    [lang, ja]
  );

  return (
    <LanguageContext.Provider value={{ lang, setLang, toggleLang, ja, t }}>
      {children}
    </LanguageContext.Provider>
  );
}

export function useLanguage(): LanguageContextValue {
  return useContext(LanguageContext);
}
