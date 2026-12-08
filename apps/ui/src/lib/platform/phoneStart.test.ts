import { describe, expect, it } from "vitest";

import type { BootConfig } from "@/lib/client/config";
import { connectionTarget, DEV_CONNECT, needsComputer } from "./phoneStart";

function config(overrides: Partial<BootConfig> = {}): BootConfig {
  return {
    mock: false,
    scenario: "default",
    token: null,
    daemonUrl: null,
    theme: null,
    secure: false,
    pairing: null,
    relay: null,
    connectUrl: null,
    remote: false,
    localSecure: false,
    ...overrides,
  };
}

describe("what the phone app opens on", () => {
  it("connects to the rein-connect machine and never asks to pair when one is picked", () => {
    // `readBootConfig` sets `secure` too when a machine is active.
    const remote = config({ remote: true, secure: true });
    expect(connectionTarget(remote, false)).toBe("remote");
    expect(needsComputer(remote, true)).toBe(false);
  });

  it("connects to a direct LAN/Tailscale pairing, waiting or pinned", () => {
    expect(
      connectionTarget(config({ secure: true, pairing: "rein://pair?e=a&d=b&p=c" }), false),
    ).toBe("secure");
    expect(needsComputer(config({ secure: true }), true)).toBe(false);
  });

  it("connects to a stored daemon URL and token", () => {
    const daemon = config({ token: "t".repeat(64), daemonUrl: "ws://10.0.2.2:47800/ws" });
    expect(connectionTarget(daemon, false)).toBe("daemon");
    expect(needsComputer(daemon, true)).toBe(false);
  });

  it("opens on the empty home with nothing configured", () => {
    expect(connectionTarget(config(), false)).toBe("none");
    expect(needsComputer(config(), true)).toBe(true);
    // A daemon URL left in the address bar without its token is not a target.
    expect(needsComputer(config({ daemonUrl: "ws://127.0.0.1:47800/ws" }), true)).toBe(true);
  });

  it("leaves desktop and the browser on the local daemon", () => {
    expect(needsComputer(config(), false)).toBe(false);
  });

  it("treats demo mode and the dev mock as connected", () => {
    expect(connectionTarget(config(), true)).toBe("demo");
    expect(needsComputer(config({ mock: true }), true)).toBe(false);
  });

  it("offers the daemon URL form in this (dev) test build", () => {
    // Vitest runs with `import.meta.env.DEV`; a release `vite build` folds
    // the flag to false (see addComputer.dom.test.tsx for the screen itself).
    expect(DEV_CONNECT).toBe(true);
  });
});
