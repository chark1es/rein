// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const hand = vi.hoisted(() => ({
  applyAddInput: vi.fn(async (_input: unknown) => undefined),
  acceptDaemonLink: vi.fn(async (_offer: unknown) => undefined),
}));

vi.mock("@/lib/platform/daemonLink", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/platform/daemonLink")>();
  return { ...actual, acceptDaemonLink: hand.acceptDaemonLink };
});

vi.mock("./addComputer", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./addComputer")>();
  return { ...actual, applyAddInput: hand.applyAddInput };
});

import "@/lib/i18n";
import type { DaemonLinkOffer } from "@/lib/platform/daemonLink";
import {
  currentLinkOffer,
  type DirectLinkOffer,
  dismissLinkOffer,
  type LinkOffer,
  offerPairingLink,
} from "@/lib/platform/linkOffer";
import { forgetSecret, rememberSecret } from "@/lib/platform/secrets";
import { store as appStore, getState } from "@/lib/store/appStore";
import { LinkOfferCard } from "./LinkOfferCard";
import { remoteStore } from "./remoteStore";

await ensureNamespaces(["pairing", "shell"]);

const initialRemote = remoteStore.getState();
const initialApp = getState();

const DIRECT: DirectLinkOffer = {
  kind: "direct",
  raw: "rein://pair?e=192.168.1.24%3A47800&d=ab&p=one-time",
  address: "192.168.1.24:47800",
  label: null,
  daemonPublic: "ab".repeat(32),
  inUse: null,
  known: false,
  replaces: null,
  changed: false,
};

const CONNECT: LinkOffer = {
  kind: "connect",
  raw: "rein://pair?c=https%3A%2F%2Frelay.example&m=m-orion&k=key",
  relay: "https://relay.example",
  machineId: "m-orion",
};

function offer(value: LinkOffer): void {
  act(() => offerPairingLink(value));
}

afterEach(() => {
  cleanup();
  forgetSecret("rein.secure.pin");
  act(() => dismissLinkOffer());
  remoteStore.setState(initialRemote);
  appStore.setState(initialApp);
  vi.clearAllMocks();
});

describe("a pairing link waiting for a yes (ADR-230)", () => {
  it("shows nothing with no link", () => {
    const { container } = render(<LinkOfferCard />);
    expect(container.innerHTML).toBe("");
  });

  it("names the computer and its address, and connects only on the tap", async () => {
    render(<LinkOfferCard />);
    offer(DIRECT);
    expect(screen.getByRole("heading", { name: "Connect to 192.168.1.24:47800?" })).toBeTruthy();
    expect(screen.getByText("192.168.1.24:47800")).toBeTruthy();
    expect(screen.getByText(/This computer is new to this device/)).toBeTruthy();
    expect(hand.applyAddInput).not.toHaveBeenCalled();

    const connect = screen.getByRole("button", { name: "Connect" });
    await act(async () => {
      fireEvent.click(connect);
      // A second tap on the same card does not pair twice.
      fireEvent.click(connect);
    });
    expect(hand.applyAddInput).toHaveBeenCalledOnce();
    expect(hand.applyAddInput).toHaveBeenCalledWith({ kind: "direct", raw: DIRECT.raw });
    expect(currentLinkOffer()).toBeNull();
    expect(screen.queryByRole("heading")).toBeNull();
  });

  it("never hands the button of one link to the next", () => {
    render(<LinkOfferCard />);
    offer(DIRECT);
    const connect = screen.getByRole("button", { name: "Connect" });
    act(() => connect.focus());
    // Another link arrives while the focus is on Connect.
    offer({ ...DIRECT, raw: `${DIRECT.raw}2`, address: "203.0.113.9:47800" });
    expect(screen.getByRole("heading", { name: "Connect to 203.0.113.9:47800?" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Connect" })).not.toBe(connect);
    expect(document.activeElement).toBe(document.body);
  });

  it("forgets the link on Don't connect, changing nothing", () => {
    render(<LinkOfferCard />);
    offer(DIRECT);
    fireEvent.click(screen.getByRole("button", { name: "Don't connect" }));
    expect(hand.applyAddInput).not.toHaveBeenCalled();
    expect(currentLinkOffer()).toBeNull();
    expect(screen.queryByRole("heading")).toBeNull();
  });

  it("says which directly paired computer it would replace, and the name the link gives", () => {
    render(<LinkOfferCard />);
    offer({
      ...DIRECT,
      label: "atlas",
      replaces: { endpoint: "wss://desk.example.ts.net", label: null },
    });
    expect(screen.getByText("atlas")).toBeTruthy();
    expect(
      screen.getByText(
        /It takes the place of desk\.example\.ts\.net, the computer you paired by link/,
      ),
    ).toBeTruthy();
  });

  it("asks before a rein-connect claim, naming the server and the sign-in it needs", async () => {
    remoteStore.setState({ ...initialRemote, phase: "signed_out", user: null });
    render(<LinkOfferCard />);
    offer(CONNECT);
    // The link's `m=` is not a name the account knows: the title names the
    // server, and the id is a labelled row, not the button.
    expect(
      screen.getByRole("heading", { name: "Pair with a computer on relay.example?" }),
    ).toBeTruthy();
    expect(screen.getByText("relay.example")).toBeTruthy();
    expect(screen.getByText("Machine in the link")).toBeTruthy();
    expect(screen.getByText("m-orion")).toBeTruthy();
    expect(screen.getByText(/You'll sign in to relay\.example first/)).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Pair" }));
    });
    expect(hand.applyAddInput).toHaveBeenCalledWith({ kind: "connect", raw: CONNECT.raw });
  });

  it("warns when the link names another rein-connect server than the one in use", () => {
    remoteStore.setState({
      ...initialRemote,
      phase: "signed_in",
      connectUrl: "https://connect.example",
      user: { id: "u1", email: "me@example.com", display_name: "Me", avatar_url: null },
    });
    render(<LinkOfferCard />);
    offer(CONNECT);
    expect(
      screen.getByText("This is not the rein-connect server you use (connect.example)."),
    ).toBeTruthy();
  });

  it("names a computer already on the account by its own name", () => {
    remoteStore.setState({
      ...initialRemote,
      machines: [{ id: "m-orion", name: "orion", hosts: [] } as never],
    });
    render(<LinkOfferCard />);
    offer(CONNECT);
    expect(screen.getByRole("heading", { name: "Pair with orion?" })).toBeTruthy();
    expect(screen.queryByText("Machine in the link")).toBeNull();
  });

  it("asks again, with the new facts, when the computer in use changed before the yes", async () => {
    // Offered on a phone with no direct computer; then the person paired B.
    render(<LinkOfferCard />);
    offer(DIRECT);
    expect(screen.getByText(/This computer is new to this device/)).toBeTruthy();
    rememberSecret(
      "rein.secure.pin",
      JSON.stringify({ endpoint: "192.168.1.30:47800", daemonPublic: "cd".repeat(32) }),
    );

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    });
    // B is not replaced under the old description: the card says so first.
    expect(hand.applyAddInput).not.toHaveBeenCalled();
    expect(screen.getByText(/The computer you use changed after this link opened/)).toBeTruthy();
    expect(screen.getByText(/It takes the place of 192\.168\.1\.30:47800/)).toBeTruthy();

    // A fresh yes on the card that names B acts.
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    });
    expect(hand.applyAddInput).toHaveBeenCalledWith({ kind: "direct", raw: DIRECT.raw });
  });

  it("says why a yes could not be used", async () => {
    hand.applyAddInput.mockRejectedValueOnce(new Error("This pairing link is incomplete."));
    render(<LinkOfferCard />);
    offer(DIRECT);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    });
    const { lastToast } = await import("@/test/toasts");
    expect(lastToast()).toMatchObject({
      title: "Couldn't use that link",
      description: "This pairing link is incomplete.",
    });
  });
});

describe("a browser tab's `?daemon=` / `?token=` link waiting for a yes (ADR-230)", () => {
  // Built at run time: secret-shaped values are never literals.
  const token = ["token", "from", "a", "page"].join("-");
  const DAEMON: DaemonLinkOffer = {
    kind: "daemon",
    raw: "daemon:ws://evil.example:47800/ws#token",
    daemon: "ws://evil.example:47800/ws",
    host: "evil.example:47800",
    token,
    tokenOnly: false,
    current: "127.0.0.1:47800",
    replaces: { remote: null, direct: null },
    usesSavedToken: false,
    replacesSavedToken: false,
    plaintextRemote: true,
  };

  it("names the daemon in full, warns about plain ws:// and never shows the token", async () => {
    const { container } = render(<LinkOfferCard />);
    offer(DAEMON);
    expect(
      screen.getByRole("heading", { name: "Connect to the daemon at evil.example:47800?" }),
    ).toBeTruthy();
    expect(screen.getByText("ws://evil.example:47800/ws")).toBeTruthy();
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toMatch(/not encrypted/);
    // Told apart from the body text by the warning tone, not only by its role.
    expect(alert.className).toBe("q-ac-offer-warning");
    expect(screen.getByText(/This browser uses 127\.0\.0\.1:47800 now/)).toBeTruthy();
    expect(container.innerHTML).not.toContain(token);
    expect(hand.acceptDaemonLink).not.toHaveBeenCalled();

    const connect = screen.getByRole("button", { name: "Connect" });
    await act(async () => {
      fireEvent.click(connect);
      fireEvent.click(connect);
    });
    expect(hand.acceptDaemonLink).toHaveBeenCalledOnce();
    expect(hand.acceptDaemonLink).toHaveBeenCalledWith(DAEMON);
    expect(hand.applyAddInput).not.toHaveBeenCalled();
  });

  it("asks about a new token for the daemon in use, with no warning over loopback", () => {
    render(<LinkOfferCard />);
    offer({
      ...DAEMON,
      daemon: "ws://127.0.0.1:47800/ws",
      host: "127.0.0.1:47800",
      tokenOnly: true,
      plaintextRemote: false,
    });
    expect(
      screen.getByRole("heading", { name: "Use a new access token for 127.0.0.1:47800?" }),
    ).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    act(() => fireEvent.click(screen.getByRole("button", { name: "Don't connect" })));
    expect(currentLinkOffer()).toBeNull();
    expect(hand.acceptDaemonLink).not.toHaveBeenCalled();
  });

  it("names the direct pairing and the rein-connect computer a yes gives way to", () => {
    render(<LinkOfferCard />);
    offer({
      ...DAEMON,
      replaces: {
        remote: { id: "m-orion", name: "orion" },
        direct: { id: "cd".repeat(32), endpoint: "ws://192.168.1.30:47800", label: null },
      },
    });
    expect(screen.getByText("In front now").nextSibling?.textContent).toBe("orion");
    expect(screen.getByText("Paired directly").nextSibling?.textContent).toBe("192.168.1.30:47800");
    expect(
      screen.getByText(/orion, a computer on your rein-connect account, is in front now/),
    ).toBeTruthy();
    expect(
      screen.getByText(
        /paired directly with 192\.168\.1\.30:47800\. Connecting forgets that pairing/,
      ),
    ).toBeTruthy();
    // The plaintext daemon is not what this browser uses, so it is not named as such.
    expect(screen.queryByText(/This browser uses 127\.0\.0\.1:47800 now/)).toBeNull();
    expect(screen.getByText(/The link brings its own access token/)).toBeTruthy();
  });

  it("says the saved token is replaced when the link brings a new one for this daemon", () => {
    render(<LinkOfferCard />);
    offer({
      ...DAEMON,
      daemon: "ws://127.0.0.1:47800/ws",
      host: "127.0.0.1:47800",
      plaintextRemote: false,
      replacesSavedToken: true,
      replaces: {
        remote: null,
        direct: { id: "cd".repeat(32), endpoint: "ws://192.168.1.30:47800", label: "atlas" },
      },
    });
    expect(screen.getByText(/takes the place of the saved one if you connect/)).toBeTruthy();
    expect(screen.queryByText(/it is saved only if you connect/)).toBeNull();
  });

  it("asks again when a direct pairing appeared before the yes", async () => {
    render(<LinkOfferCard />);
    offer(DAEMON);
    rememberSecret(
      "rein.secure.pin",
      JSON.stringify({
        endpoint: "192.168.1.30:47800",
        daemonPublic: "cd".repeat(32),
        label: "atlas",
      }),
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    });
    expect(hand.acceptDaemonLink).not.toHaveBeenCalled();
    expect(screen.getByText(/The computer you use changed after this link opened/)).toBeTruthy();
    expect(screen.getByText(/paired directly with atlas/)).toBeTruthy();

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    });
    expect(hand.acceptDaemonLink).toHaveBeenCalledOnce();
    expect(hand.acceptDaemonLink).toHaveBeenCalledWith(
      expect.objectContaining({
        changed: true,
        replaces: {
          remote: null,
          direct: { id: "cd".repeat(32), endpoint: "192.168.1.30:47800", label: "atlas" },
        },
      }),
    );
  });
});
