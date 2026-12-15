import { beforeEach, describe, expect, it, vi } from "vitest";

const fake = vi.hoisted(() => ({
  focus: "local" as string | null,
  config: { mock: false, remote: false, secure: false },
}));

vi.mock("@/lib/store/appStore", () => ({
  currentConnectionReady: () => null,
  getState: () => ({ focus: fake.focus }),
  onConnectionReady: () => () => undefined,
}));
vi.mock("@/lib/client/config", () => ({ readBootConfig: () => ({ ...fake.config }) }));
vi.mock("@/features/remote/remoteStore", () => ({ shellKind: () => "desktop" }));
vi.mock("@/features/demo/demoMode", () => ({ isDemoMode: () => false }));
vi.mock("@/features/remote/connect", () => ({ setLocalComputerMachine: () => undefined }));

import { attachedToLocalDaemon, watchLocalComputerMachine } from "./localDaemon";

beforeEach(() => {
  fake.focus = "local";
  fake.config = { mock: false, remote: false, secure: false };
});

describe("only this computer's own daemon counts as local (ADR-142)", () => {
  it("is local while the desktop's own daemon is in front", () => {
    expect(attachedToLocalDaemon()).toBe(true);
    fake.focus = null;
    expect(attachedToLocalDaemon()).toBe(true);
  });

  it("is never local while a computer added over SSH is in front", () => {
    // Bringing it to the front cleared the account's active machine, so the
    // boot config alone reads as local.
    fake.focus = "ssh:0123456789abcdef";
    expect(attachedToLocalDaemon()).toBe(false);
    fake.focus = "machine:m_1";
    expect(attachedToLocalDaemon()).toBe(false);
  });

  it("follows the front through focus changes and reconnects", () => {
    const reported: Array<string | null> = [];
    const listeners: Array<(ready: { daemonMachineId: string | null }) => void> = [];
    const stop = watchLocalComputerMachine({
      onReady: (listener) => {
        listeners.push(listener);
        return () => undefined;
      },
      attached: attachedToLocalDaemon,
      report: (machineId) => reported.push(machineId),
    });
    const hello = (daemonMachineId: string) => {
      for (const listener of listeners) listener({ daemonMachineId });
    };
    hello("m_desk");
    // The SSH computer comes to the front and says hello as another machine.
    fake.focus = "ssh:0123456789abcdef";
    hello("m_box");
    // Back to this computer, reconnected.
    fake.focus = "local";
    hello("m_desk");
    expect(reported).toEqual(["m_desk", null, "m_desk"]);
    stop();
  });
});
