// @vitest-environment jsdom

import { act, cleanup, render, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import type { MachineSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { mockOffer } from "./pairingOffer";
import { getRemoteState, remoteStore } from "./remoteStore";
import { LiveHostsForm } from "./SettingsRemote";

await ensureNamespaces(["settings"]);

beforeAll(installPopupStubs);
afterEach(cleanup);

function machine(id: string, name: string): MachineSummary {
  return {
    id,
    name,
    online: true,
    last_seen: null,
    hosts: [],
    addresses: [],
  } as unknown as MachineSummary;
}

describe("pairing a phone with a computer the app just signed in (ADR-096)", () => {
  it("offers a code for the new computer once the list has it, without a restart", () => {
    // Signed in on the desktop; the account had no computer yet.
    remoteStore.setState({
      ...getRemoteState(),
      phase: "signed_in",
      user: { id: "user-1", email: null, display_name: null, avatar_url: null },
      machines: [],
      activeMachineId: null,
      pairing: null,
    });
    render(<LiveHostsForm pairing />);
    const group = () => document.getElementById("pair-device") as HTMLElement;
    const generate = () =>
      within(group()).getByRole("button", { name: "Generate a pairing code" }) as HTMLButtonElement;
    expect(generate().disabled).toBe(true);

    // The sign-in finished and the computer list was read again.
    act(() => {
      remoteStore.setState({
        ...getRemoteState(),
        machines: [machine("m-desk", "desk")],
      });
    });
    expect(generate().disabled).toBe(false);
    expect(within(group()).getByText("desk")).toBeTruthy();

    act(() => {
      remoteStore.setState({
        ...getRemoteState(),
        pairing: mockOffer("m-desk", "https://relay.test", ["view"], 300_000),
        machines: [],
      });
    });
    expect(getRemoteState().pairing).toBeNull();
    expect(generate().disabled).toBe(true);
  });
});
