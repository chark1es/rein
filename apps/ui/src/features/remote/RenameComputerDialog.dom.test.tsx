// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import type { ConnectClient } from "./connect";
import { RenameComputerDialog } from "./RenameComputerDialog";
import { remoteStore } from "./remoteStore";
import { setConnectClient } from "./session";

const toast = vi.hoisted(() => vi.fn());
vi.mock("@/lib/toast", async (original) => ({
  ...(await original<typeof import("@/lib/toast")>()),
  pushToast: toast,
}));

await ensureNamespaces(["settings"]);
const initial = remoteStore.getState();
const target = { key: null, machineId: "m1", name: "Studio" };

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  setConnectClient(null);
  remoteStore.setState(initial);
  toast.mockClear();
});

function open(renameMachine: ConnectClient["renameMachine"]) {
  setConnectClient({ renameMachine } as ConnectClient);
  remoteStore.setState({
    ...initial,
    phase: "signed_in",
    user: { id: "u1", email: null, display_name: null, avatar_url: null },
    machines: [
      {
        id: "m1",
        name: target.name,
        online: false,
        last_seen: null,
        daemon_device_id: "d1",
        hosts: [],
        addresses: [],
      },
    ],
  });
  const close = vi.fn();
  const view = render(<RenameComputerDialog target={target} onClose={close} />);
  return { close, ...view };
}

describe("renaming a computer out of reach", () => {
  it("restores the old name on failure and lets Save retry a reset", async () => {
    const renameMachine = vi
      .fn<ConnectClient["renameMachine"]>()
      .mockRejectedValueOnce(new Error("Offline"))
      .mockResolvedValueOnce({ machine_id: "m1", name: "atlas" });
    const { close } = open(renameMachine);
    const input = (await screen.findByRole("textbox", {
      name: "Computer name",
    })) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "  Office " } });
    const form = input.form;
    if (!form) throw new Error("missing rename form");
    await act(async () => {
      fireEvent.submit(form);
    });
    expect(renameMachine).toHaveBeenCalledWith("m1", "Office");
    expect(close).not.toHaveBeenCalled();
    expect(toast).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Couldn't rename Studio",
        variant: "error",
      }),
    );
    expect(remoteStore.getState().machines[0]?.name).toBe("Studio");
    expect(input.value).toBe("Studio");
    fireEvent.change(input, { target: { value: "   " } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    });
    expect(renameMachine).toHaveBeenLastCalledWith("m1", null);
    expect(remoteStore.getState().machines[0]?.name).toBe("atlas");
    expect(close).toHaveBeenCalledOnce();
  });

  it("a late answer cannot close an editor opened for a second computer", async () => {
    let finish!: (result: { machine_id: string; name: string }) => void;
    const { close, rerender } = open(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    const input = await screen.findByRole("textbox", { name: "Computer name" });
    fireEvent.change(input, { target: { value: "Office" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    });
    rerender(
      <RenameComputerDialog
        target={{ key: null, machineId: "m2", name: "Desk" }}
        onClose={close}
      />,
    );
    fireEvent.change(input, { target: { value: "Laptop" } });
    await act(async () => {
      finish({ machine_id: "m1", name: "Office" });
    });
    expect(remoteStore.getState().machines[0]?.name).toBe("Office");
    expect(close).not.toHaveBeenCalled();
    expect(screen.getByDisplayValue("Laptop")).toBeTruthy();
  });
});
