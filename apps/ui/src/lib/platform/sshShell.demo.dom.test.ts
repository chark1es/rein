// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const page = vi.hoisted(() => ({ demo: false, mock: false }));

vi.mock("@/features/demo/demoMode", () => ({
  isDemoMode: () => page.demo,
  DEMO_SCENARIO: "demo",
}));
vi.mock("@/lib/client/config", () => ({
  MOCK_ALLOWED: true,
  readBootConfig: () => ({ mock: page.mock }),
}));
vi.mock("@/lib/client/secure", () => ({
  ensureNamedIdentity: vi.fn(),
  forgetNamedIdentity: vi.fn(),
  keptNamedIdentity: vi.fn(),
}));
vi.mock("@/features/remote/connect", () => ({ base64UrlToHex: (value: string) => value }));
vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({ identity_public: () => "{}" }));

import { resetSshComputersForTests, startSshComputers } from "@/features/ssh/sshComputers";
import { setSshShellForTests, sshAvailable, sshShell } from "./sshShell";

/** Every command the page sent to the desktop shell. */
const invoke = vi.fn(async (command: string) => (command === "ssh_computers" ? [] : undefined));

beforeEach(() => {
  page.demo = false;
  page.mock = false;
  invoke.mockClear();
  setSshShellForTests(null);
  resetSshComputersForTests([]);
  // The desktop app's bridge, with the person's own SSH computers behind it.
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
    invoke,
    transformCallback: () => 1,
  };
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

const sshCommands = () =>
  invoke.mock.calls.map(([command]) => command).filter((command) => command.startsWith("ssh_"));

describe("demo mode never touches real SSH (ADR-142)", () => {
  it("issues no SSH command at start or in Settings in demo mode", async () => {
    page.demo = true;
    expect(sshShell()).toBeNull();
    // Settings → Hosts shows Over SSH only where this is true.
    expect(sshAvailable()).toBe(false);
    // What machine sync runs at start.
    startSshComputers();
    await Promise.resolve();
    expect(sshCommands()).toEqual([]);
  });

  it("issues none in the dev mock either", async () => {
    page.mock = true;
    expect(sshShell()).toBeNull();
    startSshComputers();
    await Promise.resolve();
    expect(sshCommands()).toEqual([]);
  });

  it("reaches the bridge in the desktop app itself", async () => {
    expect(sshShell()).not.toBeNull();
    startSshComputers();
    await vi.waitFor(() => expect(sshCommands()).toContain("ssh_computers"));
  });
});
