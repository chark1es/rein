// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const store = vi.hoisted(() => ({
  setHostEnabled: vi.fn(async () => true),
  activateMachine: vi.fn(async () => true),
  removeMachine: vi.fn(),
}));

vi.mock("./remoteStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./remoteStore")>();
  return {
    ...actual,
    setHostEnabled: store.setHostEnabled,
    activateMachine: store.activateMachine,
    removeMachine: store.removeMachine,
  };
});

import type { MachineHost, MachineSummary } from "@/gen";
import "@/lib/i18n";
import { store as appStore, getState } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { threadSummary } from "@/test/threadSummary";
import { HostMap } from "./HostMap";

await ensureNamespaces(["settings", "sidebar"]);

function hostRow(id: string, name: string, kind: "host" | "wsl", enabled = true): MachineHost {
  return { id, name, kind, distro: kind === "wsl" ? name : null, enabled };
}

const ATLAS: MachineSummary = {
  id: "m-atlas",
  name: "atlas",
  online: true,
  last_seen: null,
  daemon_device_id: "d-atlas",
  hosts: [hostRow("h-atlas", "atlas", "host"), hostRow("h-ubuntu", "Ubuntu", "wsl", false)],
  addresses: [],
};

const ORION: MachineSummary = {
  id: "m-orion",
  name: "orion",
  online: true,
  last_seen: null,
  daemon_device_id: "d-orion",
  hosts: [hostRow("h-orion", "orion", "host", false)],
  addresses: [],
};

const CONNECTION = { status: "online", latencyMs: 12, transport: "relay" };

function renderMap(activeId: string | null = null, machines: MachineSummary[] = [ATLAS, ORION]) {
  return render(
    <HostMap
      machines={machines}
      activeId={activeId}
      connection={CONNECTION}
      busy={null}
      now={Date.now()}
    />,
  );
}

const host = (name: string) => screen.getByRole("button", { name: new RegExp(`^${name}`) });
const panel = (name: string) => within(screen.getByRole("region", { name }));

const initialApp = getState();
beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  appStore.setState(initialApp);
  store.setHostEnabled.mockClear();
  store.activateMachine.mockClear();
  store.removeMachine.mockClear();
});

describe("Settings → Hosts & devices, the host map", () => {
  it("draws every host with its state in words, and opens the first", () => {
    renderMap();
    expect(host("atlas").textContent).toContain("Reachable");
    expect(host("Ubuntu").textContent).toContain("Disabled");
    expect(host("orion").textContent).toContain("Disabled");
    expect(host("atlas").getAttribute("aria-current")).toBe("true");
    expect(
      panel("atlas").getByRole("switch", { name: "atlas enabled" }).getAttribute("aria-checked"),
    ).toBe("true");
  });

  it("lays out a short row of hosts but keeps remote distributions under their computer", () => {
    const { container, unmount } = renderMap(null, [
      { ...ATLAS, hosts: ATLAS.hosts.slice(0, 1) },
      ORION,
    ]);
    expect(container.querySelector(".q-hm[data-tree]")).toBeTruthy();
    expect(container.querySelectorAll(".q-hm-away > li")).toHaveLength(2);
    unmount();

    const nested = renderMap();
    expect(nested.container.querySelector(".q-hm[data-tree]")).toBeNull();
    expect(host("Ubuntu").closest(".q-hm-subs")).toBeTruthy();
  });

  it("expands a host’s threads and resets the list when switching hosts", () => {
    const threads = ["One", "Two", "Three", "Four"].map((title) =>
      threadSummary({
        host: "h-atlas",
        thread_id: title,
        title,
      }),
    );
    appStore.setState({
      ...initialApp,
      hosts: {
        "h-atlas": {
          host_id: "h-atlas",
          name: "atlas",
          platform: "linux",
          online: true,
          last_seen: "",
          harnesses: ["codex"],
          latency_ms: null,
          path: null,
          enabled: true,
        },
      },
      threads: Object.fromEntries(threads.map((thread) => [thread.thread_id, thread])),
    });
    renderMap();
    const more = () => panel("atlas").getByRole("button", { name: "1 more" });
    expect(panel("atlas").queryByText("Four")).toBeNull();
    fireEvent.click(more());
    expect(panel("atlas").getByText("Four")).toBeTruthy();
    const less = panel("atlas").getByRole("button", { name: "Show less" });
    expect(less.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(less);
    expect(panel("atlas").queryByText("Four")).toBeNull();
    fireEvent.click(more());
    fireEvent.click(host("orion"));
    fireEvent.click(host("atlas"));
    expect(more().getAttribute("aria-expanded")).toBe("false");
  });

  it("connects to a computer that can be, and never offers it for one switched off", () => {
    renderMap();
    expect(screen.queryByRole("button", { name: "Connect to orion" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Connect to atlas" }));
    expect(store.activateMachine).toHaveBeenCalledWith("m-atlas");
  });

  it("enables the host that was chosen", () => {
    renderMap();
    fireEvent.click(host("orion"));
    expect(host("orion").getAttribute("aria-current")).toBe("true");
    fireEvent.click(panel("orion").getByRole("switch", { name: "orion enabled" }));
    expect(store.setHostEnabled).toHaveBeenCalledWith("m-orion", "h-orion", true);
  });

  it("never asks before switching a distro of the connected machine", () => {
    renderMap("m-atlas");
    fireEvent.click(host("Ubuntu"));
    // A distribution is renamed and removed with its computer, not on its own.
    expect(panel("Ubuntu").queryByRole("button", { name: /Rename/ })).toBeNull();
    fireEvent.click(panel("Ubuntu").getByRole("switch", { name: "Ubuntu enabled" }));
    expect(store.setHostEnabled).toHaveBeenCalledWith("m-atlas", "h-ubuntu", true);
  });

  it("asks before disabling the machine this device is connected to", async () => {
    renderMap("m-atlas");
    fireEvent.click(panel("atlas").getByRole("switch", { name: "atlas enabled" }));
    expect(store.setHostEnabled).not.toHaveBeenCalled();

    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText("Disable atlas?")).toBeTruthy();
    expect(within(dialog).getByText(/You’ll be disconnected from it/)).toBeTruthy();
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Disable" }));
    });
    expect(store.setHostEnabled).toHaveBeenCalledWith("m-atlas", "h-atlas", false);
  });

  it("removes a connected computer from this device", () => {
    renderMap("m-atlas");
    expect(host("atlas").textContent).toContain("12 ms");
    fireEvent.click(panel("atlas").getByRole("button", { name: "Remove from this device" }));
    expect(store.removeMachine).toHaveBeenCalledWith("m-atlas");
  });

  it("moves on when the chosen computer leaves the account", () => {
    const { rerender } = renderMap();
    fireEvent.click(host("orion"));
    rerender(
      <HostMap
        machines={[ATLAS]}
        activeId={null}
        connection={CONNECTION}
        busy={null}
        now={Date.now()}
      />,
    );
    expect(screen.getByRole("region", { name: "atlas" })).toBeTruthy();
  });

  it("keeps a long name whole in the panel and draws a long list smaller", () => {
    const long = "a-very-long-computer-name-that-nobody-shortened.internal.example.com";
    const many = Array.from({ length: 12 }, (_, index) => ({
      ...ORION,
      id: `m-${index}`,
      name: index === 0 ? long : `box-${index}`,
      hosts: [hostRow(`h-${index}`, `box-${index}`, "host")],
    }));
    const { container } = renderMap(null, many);
    expect(container.querySelector(".q-hm")?.hasAttribute("data-dense")).toBe(true);
    expect(container.querySelectorAll("[data-cord]")).toHaveLength(12);
    expect(screen.getByRole("heading", { name: long })).toBeTruthy();
  });
});
