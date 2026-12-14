// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { forgetShellForwardsReset, resetShellForwards, shellForwardBridge } from "./portForward";

function withShell(invoke: (command: string) => Promise<unknown>) {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
    invoke,
    transformCallback: () => 0,
  };
}

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  forgetShellForwardsReset();
});

describe("the shell's forwards across page loads", () => {
  it("stops the last page's forwards once, before this page's first listen", async () => {
    const calls: string[] = [];
    let finishReset: () => void = () => undefined;
    withShell(async (command) => {
      calls.push(command);
      if (command === "forward_stop_all") {
        await new Promise<void>((resolve) => {
          finishReset = resolve;
        });
      }
      return command === "forward_listen" ? { forward: 1, port: 54321 } : undefined;
    });
    // The page loads.
    void resetShellForwards();
    const bridge = shellForwardBridge();
    const listening = bridge?.listen();
    await Promise.resolve();
    // The listen waits for the reset, so the reset can never stop it.
    expect(calls).toEqual(["forward_stop_all"]);
    finishReset();
    await expect(listening).resolves.toEqual({ forward: 1, port: 54321 });
    await bridge?.listen();
    expect(calls).toEqual(["forward_stop_all", "forward_listen", "forward_listen"]);
  });

  it("does nothing without a shell, and a shell without the command still listens", async () => {
    await expect(resetShellForwards()).resolves.toBeUndefined();
    forgetShellForwardsReset();
    const invoke = vi.fn(async (command: string) => {
      if (command === "forward_stop_all") throw new Error("unknown command");
      return { forward: 2, port: 1 };
    });
    withShell(invoke);
    await expect(shellForwardBridge()?.listen()).resolves.toEqual({ forward: 2, port: 1 });
  });
});
