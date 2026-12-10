// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { installPopupStubs } from "@/test/popups";

vi.mock("@/features/harnesses/harnessStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/features/harnesses/harnessStore")>();
  return { ...actual, useHarnessVersions: () => undefined, useHarnesses: () => 3 };
});

import { getState, store } from "@/lib/store/appStore";
import { Sidebar } from "./Sidebar";

beforeAll(installPopupStubs);
afterEach(cleanup);

describe("settings sidebar", () => {
  it("shows how many harness updates are available", () => {
    store.setState({
      ...getState(),
      ui: {
        ...getState().ui,
        route: { kind: "placeholder", surface: "settings", path: "/settings/hosts" },
      },
    });
    render(<Sidebar />);
    expect(screen.getByRole("button", { name: /Harnesses\s*3/ })).toBeTruthy();
  });

  it("uses settings sidebar for hosts route and places Tools after Labs", () => {
    store.setState({
      ...getState(),
      ui: {
        ...getState().ui,
        route: { kind: "hosts" },
      },
    });
    const { container } = render(<Sidebar />);
    const nav = container.querySelector(".q-set-side");
    expect(nav).toBeTruthy();
    const labels = Array.from(container.querySelectorAll(".q-set-side .q-nav .lbl")).map(
      (node) => node.textContent,
    );
    const labsIndex = labels.indexOf("Labs");
    const mcpIndex = labels.indexOf("MCP servers");
    const accountIndex = labels.indexOf("Account & relay");
    expect(labsIndex).toBeGreaterThan(-1);
    expect(mcpIndex).toBeGreaterThan(labsIndex);
    expect(accountIndex).toBeGreaterThan(mcpIndex);
  });

  it("filters settings sections and clears on Escape", () => {
    store.setState({
      ...getState(),
      ui: {
        ...getState().ui,
        route: { kind: "placeholder", surface: "settings", path: "/settings/general" },
      },
    });
    render(<Sidebar />);
    const search = screen.getByLabelText("Search settings");
    fireEvent.change(search, { target: { value: "voice" } });
    expect(screen.getByRole("button", { name: "Voice" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Appearance" })).toBeNull();

    fireEvent.change(search, { target: { value: "zzzz-nope" } });
    expect(screen.getByText("No matching settings")).toBeTruthy();

    fireEvent.keyDown(search, { key: "Escape" });
    expect((search as HTMLInputElement).value).toBe("");
    expect(screen.getByRole("button", { name: "Appearance" })).toBeTruthy();
  });
});
