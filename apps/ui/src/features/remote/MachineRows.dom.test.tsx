// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const store = vi.hoisted(() => ({
  setHostEnabled: vi.fn(async () => true),
  activateMachine: vi.fn(async () => true),
}));

vi.mock("./remoteStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./remoteStore")>();
  return {
    ...actual,
    setHostEnabled: store.setHostEnabled,
    activateMachine: store.activateMachine,
  };
});

import type { MachineHost, MachineSummary } from "@/gen";
import "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { MachineRows } from "./SettingsRemote";

await ensureNamespaces(["settings"]);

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

function renderRows(activeId: string | null = null) {
  return render(
    <MachineRows
      machines={[ATLAS, ORION]}
      activeId={activeId}
      connection={CONNECTION}
      busy={null}
      now={Date.now()}
    />,
  );
}

function rowOf(name: string): HTMLElement {
  const row = screen
    .getAllByRole("row")
    .find((candidate) => candidate.querySelector(".q-cell-id")?.textContent === name);
  if (!row) throw new Error(`no row for ${name}`);
  return row;
}

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setHostEnabled.mockClear();
  store.activateMachine.mockClear();
});

describe("Settings → Hosts machine rows", () => {
  it("lists every host with its own switch, switched-off hosts marked Disabled", () => {
    renderRows();

    const ubuntu = rowOf("Ubuntu");
    expect(ubuntu.classList.contains("q-host-off")).toBe(true);
    expect(within(ubuntu).getByText("Disabled")).toBeTruthy();
    expect(
      within(ubuntu).getByRole("switch", { name: "Ubuntu enabled" }).getAttribute("aria-checked"),
    ).toBe("false");

    const atlas = rowOf("atlas");
    expect(atlas.classList.contains("q-host-off")).toBe(false);
    expect(
      within(atlas).getByRole("switch", { name: "atlas enabled" }).getAttribute("aria-checked"),
    ).toBe("true");
    expect(within(atlas).getByRole("button", { name: "Connect" })).toBeTruthy();

    // A machine whose main host is off cannot be connected to from here.
    const orion = rowOf("orion");
    expect(within(orion).getByText("Disabled")).toBeTruthy();
    expect(within(orion).queryByRole("button", { name: "Connect" })).toBeNull();
  });

  it("enables a host from its row", () => {
    renderRows();
    fireEvent.click(within(rowOf("orion")).getByRole("switch", { name: "orion enabled" }));
    expect(store.setHostEnabled).toHaveBeenCalledWith("m-orion", "h-orion", true);
  });

  it("never asks before switching a distro of the connected machine", () => {
    renderRows("m-atlas");
    fireEvent.click(within(rowOf("Ubuntu")).getByRole("switch", { name: "Ubuntu enabled" }));
    expect(store.setHostEnabled).toHaveBeenCalledWith("m-atlas", "h-ubuntu", true);
  });

  it("asks before disabling the machine this device is connected to", async () => {
    renderRows("m-atlas");
    fireEvent.click(within(rowOf("atlas")).getByRole("switch", { name: "atlas enabled" }));
    expect(store.setHostEnabled).not.toHaveBeenCalled();

    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText("Disable atlas?")).toBeTruthy();
    expect(within(dialog).getByText(/You’ll be disconnected from it/)).toBeTruthy();
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Disable" }));
    });
    expect(store.setHostEnabled).toHaveBeenCalledWith("m-atlas", "h-atlas", false);
  });
});
