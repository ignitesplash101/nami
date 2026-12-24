import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../i18n";
import type { SavedPortfolioRecord } from "../types";
import { AdminPortfolioManager } from "./AdminPortfolioManager";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const json = (body: unknown) =>
  new Response(JSON.stringify(body), {
    status: 200,
    headers: { "Content-Type": "application/json" }
  });

describe("Portfolio import", () => {
  it("applies only what was previewed, confirms removals and shows warnings", async () => {
    const sent: Array<Record<string, unknown>> = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.includes("/api/reconcile")) {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
        sent.push(body);
        return json({
          portfolio_id: "p1",
          portfolio_name: "Main",
          provider: "csv",
          dry_run: body.dry_run,
          added_count: 0,
          removed_count: 1,
          changed_count: 1,
          unchanged_count: 0,
          duplicate_skipped_count: 0,
          ambiguous_skipped_count: 1,
          warnings: ["Skipped malformed row 2: BAD,abc"],
          diffs: [],
          proposed_positions: []
        });
      }
      if (url.includes("/api/tags")) return json({ tags: [], categories: [] });
      return json([]);
    });
    render(
      <LanguageProvider>
        <AdminPortfolioManager
          savedPortfolios={[{ id: "p1", name: "Main", holdings: {} } as unknown as SavedPortfolioRecord]}
          groups={[]}
          reportingCurrency="USD"
          onSelectGroup={() => {}}
          onGroupsChanged={() => {}}
          onPortfoliosChanged={() => {}}
        />
      </LanguageProvider>
    );
    fireEvent.click(screen.getByRole("tab", { name: /Import/ }));
    const text = await screen.findByPlaceholderText(/ticker,quantity/);
    fireEvent.change(text, { target: { value: "AAPL,12" } });
    fireEvent.click(screen.getByRole("checkbox", { name: /missing from import/ }));
    fireEvent.click(screen.getByRole("button", { name: /Preview diff/ }));

    const apply = await screen.findByRole("button", { name: /Apply and remove 1 position/ });
    expect(screen.getByText(/Skipped malformed row 2/)).toBeInTheDocument();
    expect(screen.getByText(/Ambiguous skipped: 1/)).toBeInTheDocument();

    fireEvent.change(text, { target: { value: "AAPL,13" } });
    expect(screen.getByRole("button", { name: /Apply reconciliation/ })).toBeDisabled();
    expect(apply).toBeDisabled();

    fireEvent.click(screen.getByRole("button", { name: /Preview diff/ }));
    fireEvent.click(await screen.findByRole("button", { name: /Apply and remove 1 position/ }));
    await waitFor(() => expect(sent).toHaveLength(3));
    expect(sent[2]).toMatchObject({
      raw_text: "AAPL,13",
      dry_run: false,
      mark_missing_removed: true,
      confirm_remove_missing: true
    });
  });
});
