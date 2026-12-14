// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { applyComputerName, getRemoteState, remoteStore } from "@/features/remote/remoteStore";
import type { MachineHost, MachineSummary } from "@/gen";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { Sidebar } from "./Sidebar";

function hostRow(id: string, name: string, kind: "host" | "wsl", enabled = true): MachineHost {
  return { id, name, kind, distro: kind === "wsl" ? name : null, enabled };
}

function machine(id: string, name: string, hosts: MachineHost[]): MachineSummary {
  return {
    id,
    name,
    online: true,
    last_seen: null,
    daemon_device_id: `daemon-${id}`,
    hosts,
    addresses: [],
  };
}

const initial = getRemoteState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  remoteStore.setState(initial);
});

describe("sidebar host menu", () => {
  it("leaves out switched-off hosts and machines, and does not count them", async () => {
    store.setState({
      ...getState(),
      ui: { ...getState().ui, route: { kind: "inbox" } },
    });
    remoteStore.setState({
      ...initial,
      phase: "signed_in",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      machines: [
        // A distro switched off on a machine that is on.
        machine("m-atlas", "atlas", [
          hostRow("h-atlas", "atlas", "host"),
          hostRow("h-ubuntu", "Ubuntu", "wsl", false),
          hostRow("h-debian", "Debian", "wsl"),
        ]),
        // A machine whose main host is off: none of it can be reached.
        machine("m-orion", "orion", [
          hostRow("h-orion", "orion", "host", false),
          hostRow("h-arch", "Arch", "wsl"),
        ]),
      ],
    });

    const { container } = render(<Sidebar />);
    const trigger = container.querySelector<HTMLElement>(".q-hostbtn");
    if (!trigger) throw new Error("no hosts menu button");
    await act(async () => {
      fireEvent.click(trigger);
    });

    const menu = await screen.findByRole("menu");
    expect(menu.getAttribute("aria-label")).toBe("Hosts");
    const items = Array.from(menu.querySelectorAll('[role="menuitem"]')).map(
      (item) => item.textContent ?? "",
    );
    expect(items.some((text) => text.includes("atlas"))).toBe(true);
    expect(items.some((text) => text.includes("Debian"))).toBe(true);
    for (const hidden of ["Ubuntu", "orion", "Arch"]) {
      expect(items.some((text) => text.includes(hidden))).toBe(false);
    }
    // Two rows remain, both on a machine Connect reports online.
    expect(menu.textContent).toContain("2 of 2 online");
  });

  it("names a computer's own row after the computer, live, and a distro after itself (ADR-141)", async () => {
    store.setState({
      ...getState(),
      ui: { ...getState().ui, route: { kind: "inbox" } },
    });
    remoteStore.setState({
      ...initial,
      phase: "signed_in",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      machines: [
        machine("m-atlas", "Big box", [
          hostRow("h-atlas", "atlas", "host"),
          hostRow("h-debian", "Debian", "wsl"),
        ]),
      ],
    });

    const { container } = render(<Sidebar />);
    const trigger = container.querySelector<HTMLElement>(".q-hostbtn");
    if (!trigger) throw new Error("no hosts menu button");
    await act(async () => {
      fireEvent.click(trigger);
    });
    const menu = await screen.findByRole("menu");
    const items = () =>
      Array.from(menu.querySelectorAll('[role="menuitem"]')).map((item) => item.textContent ?? "");
    expect(items().some((text) => text.includes("Big box"))).toBe(true);
    expect(items().some((text) => text.includes("Debian"))).toBe(true);
    expect(items().some((text) => text.includes("atlas"))).toBe(false);

    // Renamed from another device while the menu is open.
    await act(async () => {
      applyComputerName("m-atlas", "Studio");
    });
    expect(items().some((text) => text.includes("Studio"))).toBe(true);
    expect(items().some((text) => text.includes("Big box"))).toBe(false);
  });
});
