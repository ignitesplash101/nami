import { fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { NumberField } from "./numberField";

function Harness({ onCommit }: { onCommit: (n: number | null) => void }) {
  const [value, setValue] = useState(5);
  return (
    <NumberField
      aria-label="Amount"
      min={3}
      max={100}
      value={value}
      onCommit={(n) => {
        onCommit(n);
        setValue(n ?? 5);
      }}
    />
  );
}

describe("NumberField", () => {
  it("keeps partial typing, commits numbers in range, and clamps only on blur", () => {
    const onCommit = vi.fn();
    render(<Harness onCommit={onCommit} />);
    const input = screen.getByLabelText<HTMLInputElement>("Amount");

    // "2" is below the minimum but is the start of "25", so it must stay as typed.
    fireEvent.change(input, { target: { value: "2" } });
    expect(input.value).toBe("2");
    expect(onCommit).not.toHaveBeenCalled();
    fireEvent.change(input, { target: { value: "25" } });
    expect(onCommit).toHaveBeenLastCalledWith(25);

    fireEvent.change(input, { target: { value: "250" } });
    expect(input.value).toBe("250");
    expect(onCommit).toHaveBeenLastCalledWith(25);
    fireEvent.blur(input);
    expect(onCommit).toHaveBeenLastCalledWith(100);
    expect(input.value).toBe("100");
  });

  it("reports an emptied box as null on blur, not as zero while typing", () => {
    const onCommit = vi.fn();
    render(<Harness onCommit={onCommit} />);
    const input = screen.getByLabelText<HTMLInputElement>("Amount");
    fireEvent.change(input, { target: { value: "" } });
    expect(input.value).toBe("");
    expect(onCommit).not.toHaveBeenCalled();
    fireEvent.blur(input);
    expect(onCommit).toHaveBeenCalledWith(null);
    expect(input.value).toBe("5");
  });
});
