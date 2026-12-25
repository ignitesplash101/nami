import { useState, type InputHTMLAttributes } from "react";

type NumberFieldProps = Omit<
  InputHTMLAttributes<HTMLInputElement>,
  "type" | "value" | "onChange" | "onBlur"
> & {
  value: number;
  /** Called with each number typed that is in range, and with null when the box is left empty. */
  onCommit: (value: number | null) => void;
  integer?: boolean;
};

/**
 * Number input that keeps what the user is typing. Writing the parsed value back on every
 * keystroke turns "-" into 0 and "0.5" into 5, so the text is only reformatted on blur.
 */
export function NumberField({ value, onCommit, integer, min, max, ...rest }: NumberFieldProps) {
  const [draft, setDraft] = useState<string | null>(null);
  const lo = min == null ? -Infinity : Number(min);
  const hi = max == null ? Infinity : Number(max);

  function parse(text: string): number | null {
    const n = text.trim() === "" ? Number.NaN : Number(text);
    if (!Number.isFinite(n)) return null;
    return integer ? Math.round(n) : n;
  }

  return (
    <input
      {...rest}
      type="number"
      min={min}
      max={max}
      value={draft ?? value}
      onChange={(e) => {
        setDraft(e.target.value);
        const n = parse(e.target.value);
        if (n !== null && n >= lo && n <= hi) onCommit(n);
      }}
      onBlur={() => {
        if (draft === null) return;
        const n = parse(draft);
        onCommit(n === null ? null : Math.min(hi, Math.max(lo, n)));
        setDraft(null);
      }}
    />
  );
}
