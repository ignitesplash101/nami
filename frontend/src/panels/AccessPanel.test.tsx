import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import type { AccessResponse, InterestFeature } from "../types";
import { AccessPanel } from "./AccessPanel";
import { NAMI_GITHUB_URL } from "./OpenSourceInterest";

const recordInterestMock = vi.fn<(feature: InterestFeature) => Promise<void>>();

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    recordInterest: (feature: InterestFeature) => recordInterestMock(feature)
  };
});

function accessFixture(mode: "visitor" | "admin"): AccessResponse {
  return {
    access_mode: mode,
    admin_available: true,
    latest_market_date: "2026-12-11",
    sample_weights_as_of: "2026-12-01",
    permissions: {
      custom_portfolio: mode === "admin",
      free_text_scenario: mode === "admin",
      narrative_decomposition: mode === "admin"
    }
  };
}

beforeEach(() => {
  window.sessionStorage.clear();
  window.localStorage.clear();
  recordInterestMock.mockReset();
  recordInterestMock.mockResolvedValue(undefined);
});

describe("AccessPanel & OpenSourceInterest", () => {
  it("renders zero-PII anonymous interest chips and MIT self-host link for visitors, deduplicated per session", () => {
    const { container } = render(
      <AccessPanel access={accessFixture("visitor")} onAccessChange={vi.fn()} />
    );

    expect(screen.getByText("Open-source self-hosting")).toBeInTheDocument();
    // Strictly zero PII inputs (no email/name/textarea; only the collapsed admin passcode input).
    expect(container.querySelectorAll("textarea")).toHaveLength(0);
    expect(container.querySelectorAll('input[type="email"], input[type="text"]')).toHaveLength(0);

    const optChip = screen.getByRole("button", { name: "Optimizer" });
    expect(optChip).toHaveAttribute("aria-pressed", "false");
    fireEvent.click(optChip);
    expect(optChip).toHaveAttribute("aria-pressed", "true");
    expect(recordInterestMock).toHaveBeenCalledTimes(1);
    expect(recordInterestMock).toHaveBeenCalledWith("portfolio_optimizer");
    expect(screen.getByText("Thanks — counted anonymously.")).toBeInTheDocument();

    // Clicking the same chip again in the same session does not double-send.
    fireEvent.click(optChip);
    expect(recordInterestMock).toHaveBeenCalledTimes(1);

    const repoLink = screen.getByRole("link", { name: /Self-host on GitHub/i });
    expect(repoLink).toHaveAttribute("href", NAMI_GITHUB_URL);
    expect(repoLink).toHaveAttribute("rel", "noopener noreferrer");
    fireEvent.click(repoLink);
    expect(recordInterestMock).toHaveBeenCalledTimes(2);
    expect(recordInterestMock).toHaveBeenLastCalledWith("self_host_repo");
  });

  it("hides the visitor self-hosting card in admin mode", () => {
    render(<AccessPanel access={accessFixture("admin")} onAccessChange={vi.fn()} />);

    expect(screen.queryByText("Open-source self-hosting")).toBeNull();
    expect(screen.queryByRole("group", { name: "Anonymous feature interest" })).toBeNull();
  });

  it("localizes the visitor interest card cleanly in Japanese", async () => {
    window.localStorage.setItem("nami-lang", "ja");
    render(
      <LanguageProvider>
        <AccessPanel access={accessFixture("visitor")} onAccessChange={vi.fn()} />
      </LanguageProvider>
    );

    await waitFor(() =>
      expect(screen.getByText("オープンソースでセルフホスト")).toBeInTheDocument()
    );
    expect(screen.getByRole("button", { name: "最適化" })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /GitHub でセルフホスト/ })).toBeInTheDocument();
  });
});
