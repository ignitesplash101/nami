import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "./i18n";
import { KnowYourBook } from "./KnowYourBook";
import type { BookProfile, ShockCompletionResponse } from "./types";

const completeShocksMock = vi.fn<() => Promise<ShockCompletionResponse>>();

vi.mock("./api", async () => {
  const actual = await vi.importActual<typeof import("./api")>("./api");
  return {
    ...actual,
    completeShocks: () => completeShocksMock()
  };
});

function sandboxProfileFixture(): BookProfile {
  return {
    portfolio_name: "Global quality",
    as_of: "2026-07-10",
    factor_exposures: { SPY: 0.42, XLK: 0.16, GLD: 0.05 },
    per_name: [
      {
        ticker: "AAPL",
        weight: 1,
        r2: 0.8,
        r2_adj: 0.79,
        n_obs: 104,
        idio_vol_weekly: 0.03
      }
    ],
    idio_band_weekly: 0.02,
    n_factors: 3
  };
}

function completionFixture(): ShockCompletionResponse {
  return {
    anchors: { SPY: -0.1 },
    completed_shocks: { SPY: -0.1, XLK: -0.15, GLD: 0.002 },
    implied_shocks: { XLK: -0.15, GLD: 0.002 },
    horizon_weeks: 4,
    mahalanobis_distance: 1.9,
    dof: 1,
    chi2_tail_prob: 0.057,
    plausibility_band: "stressed",
    shrinkage_delta: 0.14,
    anchored_pnl: -0.042,
    completed_pnl: -0.066,
    completion_delta: -0.024,
    top_implied_impacts: [
      { factor: "XLK", implied_shock: -0.15, exposure: 0.16, pnl_impact: -0.024 }
    ]
  };
}

describe("KnowYourBook", () => {
  beforeEach(() => {
    completeShocksMock.mockReset();
  });

  afterEach(() => {
    localStorage.removeItem("nami-lang");
    document.documentElement.lang = "en";
  });

  it("carries the fullscreen affordance beside the segmented control", () => {
    render(
      <KnowYourBook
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
    expect(screen.getByRole("button", { name: "Expand book analytics" })).toBeInTheDocument();
    expect(screen.getByText("Free, no LLM")).toBeInTheDocument();
    expect(screen.queryByText(/instant, free/i)).toBeNull();
  });

  it("shows honest cold-load copy while event replay is computing", () => {
    render(
      <KnowYourBook
        profile={null}
        replay={null}
        profileBusy={false}
        replayBusy
        onProfile={() => {}}
        onReplay={() => {}}
        unavailableReason={null}
        factorMeta={{}}
      />
    );
    fireEvent.click(screen.getByRole("radio", { name: "Event replay" }));

    expect(screen.getByRole("button", { name: "Loading historical events…" })).toBeDisabled();
    expect(screen.getByText(/first load can take a couple of minutes/i)).toBeInTheDocument();
  });

  it("uses the shared automatic-activation keyboard behavior", () => {
    render(
      <KnowYourBook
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
    const profile = screen.getByRole("radio", { name: "Book profile" });
    const events = screen.getByRole("radio", { name: "Event replay" });
    profile.focus();

    fireEvent.keyDown(profile, { key: "ArrowRight" });
    expect(events).toHaveAttribute("aria-checked", "true");
    expect(events).toHaveFocus();
    expect(screen.getByRole("button", { name: "Replay every historical event" })).toBeInTheDocument();
  });

  it("separates the profile summary from its horizontally safe diagnostics table", () => {
    render(
      <KnowYourBook
        bookName="Global quality"
        bookDescription="A diversified quality portfolio."
        benchmark="SPY"
        profile={{
          portfolio_name: "Global quality",
          as_of: "2026-07-10",
          factor_exposures: { market: 1.1 },
          per_name: [
            {
              ticker: "AAPL",
              weight: 1,
              r2: 0.8,
              r2_adj: 0.79,
              n_obs: 104,
              idio_vol_weekly: 0.03
            }
          ],
          idio_band_weekly: 0.02,
          n_factors: 1
        }}
        replay={null}
        profileBusy={false}
        replayBusy={false}
        onProfile={() => {}}
        onReplay={() => {}}
        unavailableReason={null}
        factorMeta={{}}
      />
    );

    expect(document.querySelector(".book-profile-summary")).not.toBeNull();
    const diagnostics = document.querySelector(".book-profile-diagnostics");
    expect(diagnostics).not.toBeNull();
    expect(diagnostics?.querySelector(".table-scroll")).not.toBeNull();
  });

  it("tags anchor vs implied sliders, shows Stated vs Implied P&L split, and clears stale badges on drag", async () => {
    completeShocksMock.mockResolvedValueOnce(completionFixture());

    render(
      <KnowYourBook
        profile={sandboxProfileFixture()}
        replay={null}
        profileBusy={false}
        replayBusy={false}
        onProfile={() => {}}
        onReplay={() => {}}
        unavailableReason={null}
        factorMeta={{}}
      />
    );

    fireEvent.click(screen.getByRole("radio", { name: "Stress sandbox" }));

    const spySlider = screen.getByRole("slider", { name: /SPY.*shock percent/i });
    const xlkSlider = screen.getByRole("slider", { name: /XLK.*shock percent/i });
    const gldSlider = screen.getByRole("slider", { name: /GLD.*shock percent/i });

    fireEvent.change(spySlider, { target: { value: "-10" } });
    fireEvent.click(screen.getByRole("button", { name: /Complete correlated factors/i }));

    await waitFor(() => {
      expect(document.querySelector(".plausibility-pill")).not.toBeNull();
    });

    // Anchor row gets "You set", correlated row gets "Implied", inactive row stays untagged.
    const spyRow = spySlider.closest(".sandbox-row") as HTMLElement;
    const xlkRow = xlkSlider.closest(".sandbox-row") as HTMLElement;
    const gldRow = gldSlider.closest(".sandbox-row") as HTMLElement;

    expect(within(spyRow).getByText("You set")).toHaveClass("sandbox-origin-badge", "is-anchor");
    expect(within(spyRow).queryByText("Implied")).toBeNull();
    expect(within(xlkRow).getByText("Implied")).toHaveClass("sandbox-origin-badge", "is-implied");
    expect(within(xlkRow).queryByText("You set")).toBeNull();
    expect(within(gldRow).queryByText("You set")).toBeNull();
    expect(within(gldRow).queryByText("Implied")).toBeNull();

    // Header readout shows Stated vs Implied P&L split right above the plausibility pill.
    const split = document.querySelector(".sandbox-readout-split");
    expect(split).not.toBeNull();
    expect(split).toHaveTextContent("Stated -4.2% · Implied -2.4%");
    expect(document.querySelector(".sandbox-readout-value")).toHaveTextContent("-6.60%");

    // Dragging a slider after completion clears stale completion badges, split, and pill.
    fireEvent.change(xlkSlider, { target: { value: "-5" } });
    expect(document.querySelector(".sandbox-readout-split")).toBeNull();
    expect(document.querySelector(".plausibility-pill")).toBeNull();
    expect(document.querySelector(".sandbox-origin-badge")).toBeNull();
    // SPY (-4.2%) + XLK (0.16 * -5% = -0.8%) = -5.00%
    expect(document.querySelector(".sandbox-readout-value")).toHaveTextContent("-5.00%");
  });

  it("localizes Stress sandbox completion badges and split in Japanese", async () => {
    localStorage.setItem("nami-lang", "ja");
    completeShocksMock.mockResolvedValueOnce(completionFixture());

    render(
      <LanguageProvider>
        <KnowYourBook
          profile={sandboxProfileFixture()}
          replay={null}
          profileBusy={false}
          replayBusy={false}
          onProfile={() => {}}
          onReplay={() => {}}
          unavailableReason={null}
          factorMeta={{}}
        />
      </LanguageProvider>
    );

    const sandboxTab = await screen.findByRole("radio", { name: "ストレス試算" });
    fireEvent.click(sandboxTab);

    const spySlider = screen.getByRole("slider", { name: /SPY.*shock percent/i });
    const xlkSlider = screen.getByRole("slider", { name: /XLK.*shock percent/i });

    fireEvent.change(spySlider, { target: { value: "-10" } });
    fireEvent.click(screen.getByRole("button", { name: /相関ファクターを自動補完/i }));

    await waitFor(() => {
      expect(document.querySelector(".sandbox-readout-split")).not.toBeNull();
    });

    const spyRow = spySlider.closest(".sandbox-row") as HTMLElement;
    const xlkRow = xlkSlider.closest(".sandbox-row") as HTMLElement;

    expect(within(spyRow).getByText("指定")).toHaveClass("sandbox-origin-badge", "is-anchor");
    expect(within(xlkRow).getByText("連想補完")).toHaveClass("sandbox-origin-badge", "is-implied");
    expect(document.querySelector(".sandbox-readout-split")).toHaveTextContent(
      "指定 -4.2% · 連想補完 -2.4%"
    );
  });
});
