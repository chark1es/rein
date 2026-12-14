// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConnectDevice } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import "@/lib/i18n";
import { DeviceRow } from "./SettingsRemote";

await ensureNamespaces(["settings"]);

afterEach(cleanup);

const laptop: ConnectDevice = {
  id: "dev_1",
  kind: "desktop",
  name: "Work laptop",
  machine_id: null,
  proof_public_key: "pk",
  noise_static_public_key: null,
  platform: "linux",
  created_at: "2026-11-01T00:00:00Z",
  last_seen: null,
  revoked_at: null,
  scopes: ["view"],
};

function renderRow(onRename = vi.fn(async () => true)) {
  render(
    <table>
      <tbody>
        <DeviceRow
          device={laptop}
          current={false}
          now={Date.now()}
          onRename={onRename}
          onRevoke={async () => true}
        />
      </tbody>
    </table>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Rename Work laptop" }));
  return { onRename, input: screen.getByRole("textbox") as HTMLInputElement };
}

describe("DeviceRow rename", () => {
  it("keeps a long valid name whole and saves it", async () => {
    const { onRename, input } = renderRow();
    const name = "A".repeat(100);
    fireEvent.change(input, { target: { value: name } });
    expect(input.value).toBe(name);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    });
    expect(onRename).toHaveBeenCalledWith(name);
  });

  it("says a name over the relay's 120 bytes is too long instead of cutting it", () => {
    const { onRename, input } = renderRow();
    // 41 three-byte characters: 41 characters, 123 bytes.
    fireEvent.change(input, { target: { value: "名".repeat(41) } });
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByRole("alert").textContent).toMatch(/too long/i);
    const save = screen.getByRole("button", { name: "Save name" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onRename).not.toHaveBeenCalled();
  });

  it("Escape cancels and puts focus back on Rename", async () => {
    const { input } = renderRow();
    fireEvent.change(input, { target: { value: "Something else" } });
    await act(async () => {
      fireEvent.keyDown(input, { key: "Escape" });
      await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
    });
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Rename Work laptop" }));
  });

  it("a failed rename keeps the field open with what was typed", async () => {
    const row = (device: ConnectDevice, onRename: (name: string) => Promise<boolean>) => (
      <table>
        <tbody>
          <DeviceRow
            device={device}
            current={false}
            now={Date.now()}
            onRename={onRename}
            onRevoke={async () => true}
          />
        </tbody>
      </table>
    );
    let finish: (ok: boolean) => void = () => {};
    const onRename = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          finish = resolve;
        }),
    );
    const { rerender } = render(row(laptop, onRename));
    fireEvent.click(screen.getByRole("button", { name: "Rename Work laptop" }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "Home laptop" } });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    // The store renames optimistically, then rolls back when the relay refuses.
    rerender(row({ ...laptop, name: "Home laptop" }, onRename));
    rerender(row(laptop, onRename));
    await act(async () => {
      finish(false);
      await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
    });
    const input = screen.getByRole("textbox") as HTMLInputElement;
    expect(input.value).toBe("Home laptop");
    // Focus stays in the field, so Esc still cancels.
    expect(document.activeElement).toBe(input);
  });

  it("Revoke asks for confirmation before it revokes", () => {
    const onRevoke = vi.fn(async () => true);
    render(
      <table>
        <tbody>
          <DeviceRow
            device={laptop}
            current={false}
            now={Date.now()}
            onRename={async () => true}
            onRevoke={onRevoke}
          />
        </tbody>
      </table>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Revoke" }));
    expect(onRevoke).not.toHaveBeenCalled();
    expect(screen.getByRole("alertdialog", { hidden: true }).textContent).toMatch(/Work laptop/);
  });
});

describe("DeviceRow for a computer with the rein app on it (ADR-100)", () => {
  const computer: ConnectDevice = {
    ...laptop,
    id: "daemon_1",
    kind: "daemon",
    name: "STUDIO-PC",
    machine_id: "machine_1",
    platform: "windows",
  };
  const app: ConnectDevice = {
    ...laptop,
    id: "app_1",
    name: "STUDIO-PC",
    platform: "windows",
    host_machine_id: "machine_1",
  };

  it("is one computer, and removing it says the app goes too", async () => {
    const onRevoke = vi.fn(async () => true);
    render(
      <table>
        <tbody>
          <DeviceRow
            device={computer}
            apps={[app]}
            current={false}
            now={Date.now()}
            onRename={vi.fn(async () => true)}
            onRevoke={onRevoke}
          />
        </tbody>
      </table>,
    );
    expect(screen.getByText("STUDIO-PC")).toBeTruthy();
    expect(screen.getByText("Includes the rein app")).toBeTruthy();
    expect(screen.getByText("Computer")).toBeTruthy();
    expect(screen.queryByText("Daemon")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Revoke" }));
    expect(
      screen.getByText(
        "STUDIO-PC leaves your account, along with the rein app on it. Your other devices can't reach it until it signs in again.",
      ),
    ).toBeTruthy();
    const dialog = screen.getByRole("alertdialog");
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Revoke" }));
    });
    expect(onRevoke).toHaveBeenCalledTimes(1);
  });

  it("on that computer, only signs this app out", () => {
    render(
      <table>
        <tbody>
          <DeviceRow
            device={computer}
            apps={[app]}
            current
            now={Date.now()}
            onRename={vi.fn(async () => true)}
            onRevoke={vi.fn(async () => true)}
          />
        </tbody>
      </table>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    expect(screen.getByText("Sign out of this device?")).toBeTruthy();
  });
});
