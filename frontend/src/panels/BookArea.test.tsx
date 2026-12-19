import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { BookArea } from "./BookArea";

describe("BookArea", () => {
  it("folds portfolio identity into the single book-analytics card", async () => {
    render(
      <BookArea
        selectedPortfolio={{
          key: "sample",
          name: "Global quality",
          description: "A diversified quality portfolio.",
          holdings: { AAPL: 0.6, MSFT: 0.4 },
          benchmark: "SPY"
        }}
        isCustomBook={false}
        customName=""
        profile={null}
        replay={null}
        profileBusy={false}
        replayBusy={false}
        onProfile={() => {}}
        onReplay={() => {}}
        unavailableReason={null}
        factorMeta={{}}
      />
    );

    expect(screen.getByRole("heading", { level: 2, name: "Your book" })).toBeInTheDocument();
    const analytics = await screen.findByLabelText("Understand this book", {}, { timeout: 5000 });
    expect(analytics).toHaveTextContent("Global quality");
    expect(analytics).toHaveTextContent("A diversified quality portfolio.");
    expect(analytics).toHaveTextContent("Benchmark: SPY");
    expect(document.querySelector(".book-header")).toBeNull();
  });

  it("keeps the trimmed custom benchmark in the custom-book context", async () => {
    render(
      <BookArea
        isCustomBook
        customName="Tokyo income"
        customBenchmark="  ACWI  "
        profile={null}
        replay={null}
        profileBusy={false}
        replayBusy={false}
        onProfile={() => {}}
        onReplay={() => {}}
        unavailableReason={null}
        factorMeta={{}}
      />
    );

    const analytics = await screen.findByLabelText("Understand this book", {}, { timeout: 5000 });
    expect(analytics).toHaveTextContent("Tokyo income");
    expect(analytics).toHaveTextContent("Benchmark: ACWI");
  });
});
