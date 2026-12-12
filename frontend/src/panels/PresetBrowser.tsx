import { useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import type { SampleScenario } from "../types";
import "./presets.css";

const groups = [
  ["Rates & currencies", "金利・為替", ["sovereign_yield_shock", "sticky_inflation_hike", "yen_carry_unwind"]],
  ["Credit & banking", "信用・銀行", ["private_credit_spillover", "banking_stress"]],
  ["Trade & supply", "貿易・供給", ["china_tariffs", "energy_geopolitical_shock"]],
  ["Equities & global events", "株式・世界情勢", []]
] as const;

export default function PresetBrowser({ scenarios, selected, onSelect, onDismiss }: {
  scenarios: SampleScenario[];
  selected: string;
  onSelect: (key: string) => void;
  onDismiss: () => void;
}) {
  const { lang, ja } = useLanguage();
  const [query, setQuery] = useState("");
  const search = useRef<HTMLInputElement>(null);
  useEffect(() => { search.current?.focus(); }, []);
  const jp = lang === "ja";
  const label = jp ? "シナリオを検索" : "Search scenarios";
  const matches = scenarios.flatMap((s) => {
    const group = groups.find(([, , keys]) => keys.some(k => k === s.key)) ?? groups[3];
    const name = (jp && ja?.samples[s.key]?.name) || s.name;
    const text = [name, s.name, s.text, ja?.samples[s.key]?.text, group[0], group[1]].join(" ");
    return text.toLowerCase().includes(query.trim().toLowerCase()) ? [{ name, key: s.key, group }] : [];
  });
  return (
    <div className="preset-browser" onKeyDown={(e) => {
      if (e.key === "Escape" && !e.nativeEvent.isComposing) {
        e.stopPropagation();
        onDismiss();
      }
    }}>
      <input ref={search} type="search" aria-label={label} placeholder={label}
        value={query} onChange={(e) => setQuery(e.target.value)} />
      <div className="preset-groups">
        {groups.map((group) => {
          const entries = matches.filter((item) => item.group === group);
          if (!entries.length) return null;
          return <div key={group[0]}>
            <strong>{group[jp ? 1 : 0]}</strong>
            {entries.map((s) => <button type="button" key={s.key} aria-pressed={s.key === selected}
              onClick={() => onSelect(s.key)}>{s.name}</button>)}
          </div>;
        })}
        {!matches.length && <p role="status">{jp ? "一致するシナリオはありません。" : "No matching scenarios."}</p>}
      </div>
    </div>
  );
}
