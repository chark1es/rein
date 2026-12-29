// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const calls = vi.hoisted(() => ({
  renameDevice: vi.fn(async () => true),
  renameComputer: vi.fn(async () => true),
}));

vi.mock("./remoteStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./remoteStore")>();
  return { ...actual, renameDevice: calls.renameDevice };
});

vi.mock("./computerName", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./computerName")>();
  return { ...actual, renameComputer: calls.renameComputer };
});

import type { ConnectDevice, MachineSummary } from "@/gen";
import "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { getRemoteState, remoteStore } from "./remoteStore";
import { LiveHostsForm } from "./SettingsRemote";

await ensureNamespaces(["settings"]);

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  calls.renameDevice.mockClear();
  calls.renameComputer.mockClear();
});

function daemonRow(id: string, name: string): ConnectDevice {
  return {
    id,
    kind: "daemon",
    name,
    machine_id: "m1",
    proof_public_key: "pk",
    noise_static_public_key: null,
    platform: "linux",
    created_at: "2026-12-01T00:00:00Z",
    last_seen: null,
    revoked_at: null,
    scopes: ["view"],
  };
}

const MACHINE = {
  id: "m1",
  name: "Studio",
  online: true,
  last_seen: null,
  // The reinstall took the machine: its daemon is the current one.
  daemon_device_id: "d_new",
  hosts: [],
  addresses: [],
} as MachineSummary;

function renderDevices() {
  remoteStore.setState({
    ...getRemoteState(),
    phase: "signed_in",
    user: { id: "user-1", email: null, display_name: null, avatar_url: null },
    machines: [MACHINE],
    // The old install's row was never removed and keeps the machine id.
    devices: [daemonRow("d_old", "Old atlas"), daemonRow("d_new", "Studio")],
  });
  render(<LiveHostsForm />);
}

async function rename(row: string, name: string) {
  fireEvent.click(screen.getByRole("button", { name: `Rename ${row}` }));
  const input = screen.getByRole("textbox") as HTMLInputElement;
  fireEvent.change(input, { target: { value: name } });
  const save = screen.getByRole("button", { name: "Save name" }) as HTMLButtonElement;
  await act(async () => {
    fireEvent.click(save);
  });
  return { input, save };
}

describe("two daemon rows that share one machine id (ADR-141)", () => {
  it("identifies an old install and confirms only that install loses access", () => {
    renderDevices();
    const old = screen.getByRole("row", { name: /Old atlas/ });
    expect(within(old).getByText("Previous installation")).toBeTruthy();
    fireEvent.click(within(old).getByRole("button", { name: "Revoke" }));
    const dialog = screen.getByRole("alertdialog");
    expect(dialog.textContent).toContain("Revoke Old atlas?");
    expect(dialog.textContent).toContain(
      "Only the previous installation of Old atlas loses access.",
    );
    expect(dialog.textContent).not.toContain("Disconnect this host?");
  });

  it("closes the confirmation when the previous installation becomes current", () => {
    renderDevices();
    const old = screen.getByRole("row", { name: /Old atlas/ });
    fireEvent.click(within(old).getByRole("button", { name: "Revoke" }));
    expect(screen.getByRole("alertdialog")).toBeTruthy();
    act(() => {
      remoteStore.setState({
        ...getRemoteState(),
        machines: [{ ...MACHINE, daemon_device_id: "d_old" }],
      });
    });
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });

  it("renames an old install's row as a device and leaves the computer alone", async () => {
    renderDevices();
    // A device's rule, 120 bytes, not a computer's 64 characters.
    const long = "A".repeat(100);
    const { input } = await rename("Old atlas", long);
    expect(input.getAttribute("aria-invalid")).not.toBe("true");
    expect(calls.renameDevice).toHaveBeenCalledWith("d_old", long);
    expect(calls.renameComputer).not.toHaveBeenCalled();
  });

  it("saves a blank name to reset a computer, but not an old device", async () => {
    renderDevices();
    const { save } = await rename("Old atlas", "  ");
    expect(save.disabled).toBe(true);
    expect(calls.renameDevice).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await rename("Studio", "  ");
    expect(calls.renameComputer).toHaveBeenCalledWith(
      expect.objectContaining({ machineId: "m1" }),
      "  ",
      "Studio",
    );
  });

  it("restores the computer name if saving with Enter fails", async () => {
    renderDevices();
    calls.renameComputer.mockResolvedValueOnce(false);
    fireEvent.click(screen.getByRole("button", { name: "Rename Studio" }));
    const input = screen.getByRole("textbox") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "Desk" } });
    await act(async () => {
      fireEvent.keyDown(input, { key: "Enter" });
    });
    expect(calls.renameComputer).toHaveBeenCalledTimes(1);
    expect(input.value).toBe("Studio");
  });

  it("renames the computer from its current daemon's row, by the computer's rules", async () => {
    renderDevices();
    const { input, save } = await rename("Studio", "A".repeat(100));
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(save.disabled).toBe(true);
    expect(calls.renameComputer).not.toHaveBeenCalled();

    fireEvent.change(input, { target: { value: "Desk" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    });
    expect(calls.renameComputer).toHaveBeenCalledWith(
      expect.objectContaining({ machineId: "m1" }),
      "Desk",
      "Studio",
    );
    expect(calls.renameDevice).not.toHaveBeenCalled();
  });
});
