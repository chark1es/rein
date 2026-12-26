// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HomeWidget } from "@/gen";

const fake = vi.hoisted(() => ({
  available: false,
  heard: {} as Record<string, { widgets: HomeWidget[]; heardAt: number }>,
  remove: null as unknown as ReturnType<typeof vi.fn>,
  open: null as unknown as ReturnType<typeof vi.fn>,
}));

vi.mock("./native", () => ({ homeWidgetsAvailable: async () => fake.available }));
vi.mock("./store", () => ({
  followHomeWidgets: () => undefined,
  removeHomeWidget: (machine: string, id: string) => fake.remove(machine, id),
  useHomeWidgets: () => fake.heard,
}));
vi.mock("@/lib/store/appStore", () => ({
  openThread: (id: string) => fake.open(id),
  useApp: (read: (state: unknown) => unknown) =>
    read({ machines: { "machine:B": { name: "Studio" } } }),
}));

import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { HomeWidgetsSettings } from "./HomeWidgetsSettings";

await ensureNamespaces(["settings"]);

beforeEach(() => {
  fake.available = false;
  fake.heard = {};
  fake.remove = vi.fn(async () => undefined);
  fake.open = vi.fn();
});
afterEach(cleanup);

const release: HomeWidget = {
  id: "hw_1",
  title: "Release",
  value: "7 of 9",
  rows: [],
  thread_id: "th_1",
  updated_at: "2026-12-26T10:00:00Z",
};

describe("Settings → Notifications → Phone widgets", () => {
  it("shows nothing off the phone until an agent keeps one", async () => {
    const { container } = render(<HomeWidgetsSettings />);
    await vi.waitFor(() => expect(container.innerHTML).toBe(""));
  });

  it("says on the phone how to get one", async () => {
    fake.available = true;
    render(<HomeWidgetsSettings />);
    expect(await screen.findByText(/No agent keeps a widget yet/)).toBeTruthy();
  });

  it("names the computer, opens the widget's thread there and removes it", async () => {
    fake.heard = { "machine:B": { widgets: [release], heardAt: 0 } };
    render(<HomeWidgetsSettings />);
    expect(screen.getByText(/^Studio · 7 of 9 · /)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Release" }));
    expect(fake.open).toHaveBeenCalledWith("th_1@@machine:B");
    fireEvent.click(screen.getByRole("button", { name: "Remove the widget Release" }));
    expect(fake.remove).toHaveBeenCalledWith("machine:B", "hw_1");
  });

  it("says when the computer that keeps it is away", async () => {
    fake.heard = { "machine:B": { widgets: [release], heardAt: 0 } };
    fake.remove.mockRejectedValue(new ReinRequestError(clientProto("internal", "notConnected")));
    render(<HomeWidgetsSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Remove the widget Release" }));
    expect((await screen.findByRole("alert")).textContent).toMatch(
      /^That computer is not connected/,
    );
  });

  it("shows why this device's own computer refused, not that it is away", async () => {
    fake.heard = { local: { widgets: [release], heardAt: 0 } };
    fake.remove.mockRejectedValue(
      new ReinRequestError(protoError("forbidden", "This device may not remove widgets.")),
    );
    render(<HomeWidgetsSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Remove the widget Release" }));
    expect(fake.remove).toHaveBeenCalledWith("local", "hw_1");
    expect((await screen.findByRole("alert")).textContent).toBe(
      "This device may not remove widgets.",
    );
  });
});
