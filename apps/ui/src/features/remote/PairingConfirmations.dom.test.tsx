// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest, PairingConfirmation, ResponseBody } from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { pushToast } from "@/lib/store/appStore";

const daemon = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./networkAccessStore", async (original) => ({
  ...(await original<typeof import("./networkAccessStore")>()),
  localClient: () => daemon,
  networkAccessVisible: () => true,
}));
vi.mock("./ownDaemon", async (original) => ({
  ...(await original<typeof import("./ownDaemon")>()),
  useOwnDaemon: () => ({ transport: "direct" }),
}));
vi.mock("./remoteStore", async (original) => ({
  ...(await original<typeof import("./remoteStore")>()),
  useRemote: (selector: (state: unknown) => unknown) =>
    selector({ user: { id: "u_1" }, active: null }),
}));
vi.mock("@/lib/store/appStore", async (original) => ({
  ...(await original<typeof import("@/lib/store/appStore")>()),
  pushToast: vi.fn(),
}));

import { PairingConfirmations } from "./SettingsRemote";

await ensureNamespaces(["settings", "common"]);

const phone = (sas: string, id?: string): PairingConfirmation => ({
  device_id: "device_phone",
  device_name: "Phone",
  sas,
  paired_at: "2026-01-01T00:00:00Z",
  ...(id === undefined ? {} : { confirmation_id: id }),
});

/** The devices that wait now, as the daemon lists them. */
let pending: PairingConfirmation[];
/** What the daemon says to a decision. */
let decide: (request: Extract<ClientRequest, { type: "confirm_pairing" }>) => void;
const decisions = () =>
  daemon.request.mock.calls
    .map(([request]) => request as ClientRequest)
    .filter((request) => request.type === "confirm_pairing");

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  pending = [phone("1111 1111 1111", "first")];
  decide = () => {
    pending = [];
  };
  vi.mocked(pushToast).mockClear();
  daemon.request.mockReset();
  daemon.request.mockImplementation(async (request: ClientRequest): Promise<ResponseBody> => {
    if (request.type === "confirm_pairing") {
      decide(request);
      return { type: "ack" };
    }
    return { type: "pairing_confirmations", confirmations: pending };
  });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const digits = () => screen.queryByTestId("host-sas")?.textContent;
const poll = () => act(async () => void (await vi.advanceTimersByTimeAsync(2_000)));

describe("a device that waits for its digits to be compared", () => {
  it("is decided for the digits on screen, named as the daemon named them", async () => {
    render(<PairingConfirmations />);
    fireEvent.click(await screen.findByTestId("confirm-pairing"));
    await waitFor(() =>
      expect(decisions()).toEqual([
        {
          type: "confirm_pairing",
          device_id: "device_phone",
          confirm: true,
          confirmation_id: "first",
        },
      ]),
    );
  });

  it("can only be turned away on an older daemon, which would let in whichever key it has by then", async () => {
    pending = [phone("1111 1111 1111")];
    render(<PairingConfirmations />);
    const confirm = await screen.findByTestId<HTMLButtonElement>("confirm-pairing");
    expect(confirm.disabled).toBe(true);
    expect(screen.getByText(/too old to confirm a device safely/)).toBeTruthy();
    fireEvent.click(confirm);
    expect(decisions()).toEqual([]);
    fireEvent.click(screen.getByTestId("reject-pairing"));
    await waitFor(() => expect(decisions()).toHaveLength(1));
    expect(decisions()[0]).not.toHaveProperty("confirmation_id");
  });

  it("shows the new digits after a conflict, and says that they changed", async () => {
    render(<PairingConfirmations />);
    const confirm = await screen.findByTestId("confirm-pairing");
    // The relay gave it another key, which the page has not heard of yet.
    pending = [phone("2222 2222 2222", "second")];
    decide = () => {
      throw new ReinRequestError(protoError("conflict", "another key"));
    };
    fireEvent.click(confirm);
    await waitFor(() => expect(digits()).toBe("2222 2222 2222"));
    expect(screen.getByRole("alert").textContent).toContain("code changed");
    expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ title: "The codes changed" }));

    decide = () => {
      pending = [];
    };
    fireEvent.click(screen.getByTestId("confirm-pairing"));
    await waitFor(() => expect(decisions().at(-1)).toMatchObject({ confirmation_id: "second" }));
  });

  it.each([
    ["with a name for them", "second", "confirm-pairing"],
    ["from an older daemon", undefined, "reject-pairing"],
  ])("takes no press that began on other digits, %s", async (_from, id, button) => {
    pending = [phone("1111 1111 1111", id && "first")];
    render(<PairingConfirmations />);
    fireEvent.pointerDown(await screen.findByTestId(button), { pointerId: 3 });
    pending = [phone("2222 2222 2222", id)];
    await poll();
    await waitFor(() => expect(digits()).toBe("2222 2222 2222"));
    expect(screen.getByRole("alert").textContent).toContain("code changed");
    fireEvent.click(screen.getByTestId(button), { detail: 1 });
    expect(decisions()).toEqual([]);
  });

  it("does not come back with an answer from before the decision", async () => {
    render(<PairingConfirmations />);
    const confirm = await screen.findByTestId("confirm-pairing");
    let answer: (body: ResponseBody) => void = () => undefined;
    const before = pending;
    daemon.request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    await poll();
    fireEvent.click(confirm);
    await waitFor(() => expect(decisions()).toHaveLength(1));
    await act(async () => answer({ type: "pairing_confirmations", confirmations: before }));
    expect(digits()).toBeUndefined();
  });
});
