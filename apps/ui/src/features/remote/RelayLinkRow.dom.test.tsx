// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RelayLinkStatus } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import "@/lib/i18n";
import type { ComputerSignInPhase } from "./computerSignIn";
import { RelayLinkView } from "./RelayLinkRow";

await ensureNamespaces(["settings"]);

afterEach(cleanup);

function renderRow(state: RelayLinkStatus["state"], phase: ComputerSignInPhase) {
  const controls = { phase, onMakeReachable: vi.fn(), onSwitch: vi.fn() };
  render(
    <RelayLinkView
      status={{ state, attempts: 0, connect_url: "https://connect.example.com" }}
      now={Date.now()}
      signIn={controls}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Make this computer reachable" }));
  return controls;
}

describe("the relay-link row's button (ADR-096)", () => {
  it("signs a computer that was never signed in in without replacing anything", () => {
    const controls = renderRow("not_signed_in", { kind: "idle" });
    expect(controls.onMakeReachable).toHaveBeenCalledTimes(1);
    expect(controls.onSwitch).not.toHaveBeenCalled();
  });

  it("signs a computer whose session was refused in again over that session", () => {
    // Removed under Devices, then the desktop signed in again: the stored
    // session is dead and the daemon must not answer "already signed in".
    for (const phase of [
      { kind: "idle" },
      { kind: "failed", reason: "unreachable" },
    ] as ComputerSignInPhase[]) {
      const controls = renderRow("signed_out", phase);
      expect(controls.onSwitch).toHaveBeenCalledTimes(1);
      expect(controls.onMakeReachable).not.toHaveBeenCalled();
      cleanup();
    }
  });
});
