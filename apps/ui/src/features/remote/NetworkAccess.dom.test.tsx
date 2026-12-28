// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./ownDaemon", () => {
  const own = { client: { request }, transport: "direct", status: "online", hostName: "atlas" };
  return { ownDaemonClient: () => own.client, useOwnDaemon: () => own };
});

import { ensureNamespaces } from "@/lib/i18n";
import { NetworkAccessSettings } from "./NetworkAccess";

await ensureNamespaces(["settings"]);

/** A code that grants more than what is ticked must not be there to scan. */
it("takes the full code away when a narrower one could not be made", async () => {
  let codes = 0;
  request.mockImplementation(async (body: { type: string; scopes?: string[] }) => {
    if (body.type === "get_network_access") {
      return {
        type: "network_access",
        enabled: true,
        listening: true,
        port: 1,
        addresses: ["192.168.1.2:1"],
        error: null,
      };
    }
    if (body.type === "list_direct_devices") return { type: "direct_devices", devices: [] };
    if (body.type === "create_direct_pairing") {
      codes += 1;
      if (codes > 1) throw new Error("refused");
      return {
        type: "direct_pairing_offer",
        uri: "rein://pair?full",
        expires_at: Math.floor(Date.now() / 1000) + 300,
        addresses: ["a"],
        scopes: body.scopes,
      };
    }
    return { type: "ack" };
  });
  render(<NetworkAccessSettings />);
  const pair = await screen.findByRole("button", { name: /Pair on this network/ });
  await waitFor(() => expect(pair).toHaveProperty("disabled", false));
  fireEvent.click(pair);
  await screen.findByLabelText(/QR code for atlas/);
  const copy = () => screen.getByRole("button", { name: "Copy link" });
  expect(copy()).toHaveProperty("disabled", false);

  // Gone at once, and still gone after the narrower code was refused.
  fireEvent.click(screen.getByRole("button", { name: "Read only" }));
  expect(screen.queryByLabelText(/QR code for atlas/)).toBeNull();
  await waitFor(() => expect(codes).toBe(2), { timeout: 3_000 });
  await act(async () => undefined);
  expect(screen.queryByLabelText(/QR code for atlas/)).toBeNull();
  expect(screen.getByTestId("direct-pairing").querySelector("[disabled]")).not.toBeNull();
});
