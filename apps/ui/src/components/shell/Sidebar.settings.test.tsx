// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { installPopupStubs } from "@/test/popups";

vi.mock("@/features/harnesses/harnessStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/features/harnesses/harnessStore")>();
  return { ...actual, useHarnessVersions: () => undefined, useHarnesses: () => 3 };
});

import { resetMcpStore, setMcpRequesterForTests } from "@/features/mcp/store";
import { resetSkillsStore, setSkillsRequesterForTests } from "@/features/skills/inventory";
import {
  applyWorkflowEvent,
  resetWorkflowsForTests,
  setWorkflowRequesterForTests,
} from "@/features/workflows/store";
import { ensureNamespaces, i18n } from "@/lib/i18n";
import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";
import { getState, store } from "@/lib/store/appStore";
import { Sidebar } from "./Sidebar";

beforeAll(installPopupStubs);
afterEach(cleanup);

describe("settings sidebar", () => {
  it("lists Workflows under Tools only while that Labs switch is on, with open questions", async () => {
    store.setState({
      ...getState(),
      ui: {
        ...getState().ui,
        route: { kind: "placeholder", surface: "settings", path: "/settings/general" },
      },
    });
    let enabled = false;
    setWorkflowRequesterForTests(async (request) => {
      if (request.type === "asks") {
        return {
          type: "workflow_asks",
          asks: [
            {
              run_id: "wfr_1",
              workflow: "release",
              workflow_title: "Release",
              step_id: "ship",
              title: "Ship?",
              body: null,
              choices: ["Ship", "Hold"],
              asked_at: new Date().toISOString(),
            },
          ],
        };
      }
      return {
        type: "workflow_settings",
        settings: { settings: { enabled }, dir: "/data/workflows", editable: true, can_run: true },
      };
    });
    resetWorkflowsForTests();
    const { loadWorkflowSettings } = await import("@/features/workflows/store");
    await act(async () => {
      await loadWorkflowSettings();
    });
    render(<Sidebar />);
    expect(screen.queryByRole("button", { name: /^Workflows/ })).toBeNull();
    enabled = true;
    await act(async () => {
      applyWorkflowEvent({
        type: "workflow_changed",
        reason: "settings",
        workflow: null,
        run_id: null,
        ask: null,
      });
    });
    expect(await screen.findByRole("button", { name: /^Workflows\s*1$/ })).toBeTruthy();
    // When Workflows is the only match, Enter opens it.
    const search = screen.getByLabelText("Search settings");
    fireEvent.change(search, { target: { value: "workflows" } });
    expect(screen.queryByText("No matching settings")).toBeNull();
    fireEvent.keyDown(search, { key: "Enter" });
    expect(getState().ui.route).toMatchObject({ surface: "library", path: "/library/workflows" });
    setWorkflowRequesterForTests(null);
    resetWorkflowsForTests();
  });

  it("leaves a count blank until it is known, and never claims 0 (ADR-299)", async () => {
    let answer: () => void = () => undefined;
    const asked = new Promise<void>((resolve) => {
      answer = resolve;
    });
    resetMcpStore();
    setMcpRequesterForTests(async () => {
      await asked;
      return { type: "mcp_servers", servers: [] } as never;
    });
    store.setState({
      ...getState(),
      localHostId: "host_1",
      ui: {
        ...getState().ui,
        route: { kind: "placeholder", surface: "settings", path: "/settings/general" },
      },
    });
    const count = () =>
      screen.getByRole("button", { name: /^MCP servers/ }).querySelector(".ct")?.textContent;
    render(<Sidebar />);
    expect(count()).toBe("");
    await act(async () => answer());
    await waitFor(() => expect(count()).toBe("0"));
    setMcpRequesterForTests(null);
    resetMcpStore();
  });

  it("reads the counts again for another computer with the same host name", async () => {
    let front = "paired:first";
    setKeptHosts({ ofComputer: () => front, front: () => "local" } as unknown as KeptHosts);
    let lists = 0;
    resetSkillsStore();
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") lists += 1;
      throw new Error("offline");
    });
    try {
      store.setState({
        ...getState(),
        localHostId: "host_1",
        ui: {
          ...getState().ui,
          route: { kind: "placeholder", surface: "settings", path: "/settings/general" },
        },
      });
      render(<Sidebar />);
      await waitFor(() => expect(lists).toBe(1));
      front = "paired:second";
      act(() => store.setState({ ...getState() }));
      await waitFor(() => expect(lists).toBe(2));
    } finally {
      setKeptHosts(null);
      setSkillsRequesterForTests(null);
      resetSkillsStore();
    }
  });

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
    expect(screen.queryByRole("button", { name: "Add MCP server" })).toBeNull();
    expect(accountIndex).toBeGreaterThan(mcpIndex);
  });

  it("finds an accented section typed without its accent", async () => {
    await ensureNamespaces(["sidebar", "library"]);
    store.setState({
      ...getState(),
      ui: {
        ...getState().ui,
        route: { kind: "placeholder", surface: "settings", path: "/settings/general" },
      },
    });
    await act(() => i18n.changeLanguage("es"));
    try {
      render(<Sidebar />);
      const search = screen.getByLabelText("Buscar en ajustes");
      for (const [typed, section] of [
        ["reanudacion", "Reanudación automática"],
        ["sincronizacion", "Sincronización"],
      ] as const) {
        fireEvent.change(search, { target: { value: typed } });
        expect(screen.getByRole("button", { name: section })).toBeTruthy();
      }
    } finally {
      await act(() => i18n.changeLanguage("en"));
    }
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
