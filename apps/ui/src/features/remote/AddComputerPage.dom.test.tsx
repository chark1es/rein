// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

const store = vi.hoisted(() => ({
  activateMachine: vi.fn(async (_id: string) => true),
  signIn: vi.fn(async (_provider: string) => undefined),
  pairByCode: vi.fn(async (_code: string) => false),
}));

const scanner = vi.hoisted(() => ({ scanQrCode: vi.fn<() => Promise<string>>() }));

vi.mock("./remoteStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./remoteStore")>();
  return {
    ...actual,
    activateMachine: store.activateMachine,
    signIn: store.signIn,
    pairByCode: store.pairByCode,
    connectProviders: async () => [
      {
        id: "orbit",
        display_name: "OrbitID",
        issuer: "https://id.example.com",
        device_grant: false,
        redirect_uris: [],
      },
    ],
  };
});

vi.mock("@/lib/platform/scanner", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/platform/scanner")>();
  return { ...actual, scanQrCode: scanner.scanQrCode };
});

import type { MachineSummary } from "@/gen";
import "@/lib/i18n";
import { CameraDeniedError } from "@/lib/platform/scanner";
import { store as appStore, getState } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { AddComputerPage } from "./AddComputerPage";
import { remoteStore } from "./remoteStore";

const initialRemote = remoteStore.getState();
const initialApp = getState();

function machine(id: string, name: string, online = true): MachineSummary {
  return {
    id,
    name,
    online,
    last_seen: online ? null : new Date(Date.now() - 3 * 60 * 60_000).toISOString(),
    daemon_device_id: `d-${id}`,
    hosts: [{ id: `h-${id}`, name, kind: "host", distro: null, enabled: true }],
    addresses: [],
  };
}

function signedIn(machines: MachineSummary[]): void {
  remoteStore.setState({
    ...initialRemote,
    phase: "signed_in",
    user: { id: "u1", email: "me@example.com", display_name: "Me", avatar_url: null },
    machines,
    activeMachineId: null,
    active: null,
  });
}

function signedOut(): void {
  remoteStore.setState({ ...initialRemote, phase: "signed_out", user: null });
}

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  remoteStore.setState(initialRemote);
  appStore.setState(initialApp);
  vi.clearAllMocks();
});

describe("Add a computer (ADR-083)", () => {
  it("puts rein-connect first, then a QR code, then a link or code", () => {
    signedOut();
    render(<AddComputerPage />);
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Add a computer");
    expect(
      screen.getAllByRole("heading", { level: 2 }).map((heading) => heading.textContent),
    ).toEqual(["rein-connect", "QR code", "Link or code"]);
    // Tailscale is not its own choice; it is how a computer is reached.
    expect(screen.queryByRole("heading", { name: /Tailscale/ })).toBeNull();
  });

  it("signs in to rein-connect from the first section, with the server still changeable", async () => {
    signedOut();
    render(<AddComputerPage />);
    const button = await screen.findByRole("button", { name: "Sign in with OrbitID" });
    fireEvent.click(button);
    expect(store.signIn).toHaveBeenCalledWith("orbit");

    // The server field is where `demo.example.com` starts the demo.
    fireEvent.click(screen.getByRole("button", { name: "Change" }));
    expect(screen.getByRole("textbox", { name: "rein-connect URL" })).toBeTruthy();
  });

  it("lists the one computer on the account without picking it", async () => {
    signedIn([machine("m-atlas", "atlas")]);
    render(<AddComputerPage />);
    const row = screen.getByRole("button", { name: /atlas/ });
    expect(row.getAttribute("aria-current")).toBeNull();
    expect(within(row).getByText("Online")).toBeTruthy();
    // Nothing happens until the person taps it.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(store.activateMachine).not.toHaveBeenCalled();
    expect(remoteStore.getState().activeMachineId).toBeNull();

    await act(async () => {
      fireEvent.click(row);
    });
    expect(store.activateMachine).toHaveBeenCalledWith("m-atlas");
    expect(getState().ui.route).toEqual({ kind: "inbox" });
  });

  it("offers every online computer and keeps an offline one out of reach", () => {
    signedIn([
      machine("m-atlas", "atlas"),
      machine("m-orion", "orion"),
      machine("m-box", "buildbox", false),
    ]);
    render(<AddComputerPage />);
    expect((screen.getByRole("button", { name: /atlas/ }) as HTMLButtonElement).disabled).toBe(
      false,
    );
    expect((screen.getByRole("button", { name: /orion/ }) as HTMLButtonElement).disabled).toBe(
      false,
    );
    const offline = screen.getByRole("button", { name: /buildbox/ }) as HTMLButtonElement;
    expect(offline.disabled).toBe(true);
    expect(within(offline).getByText(/Offline · /)).toBeTruthy();
    expect(
      screen.getByText("Signed in as me@example.com. Tap the computer this phone should use."),
    ).toBeTruthy();
  });

  it("asks for rein-connect sign-in before claiming a typed code", async () => {
    signedOut();
    render(<AddComputerPage />);
    fireEvent.change(screen.getByRole("textbox", { name: "Pairing link or code" }), {
      target: { value: "abcd-efgh" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Add" }));
    });
    expect(store.pairByCode).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toBe(
      "Sign in to rein-connect above to use a code.",
    );
  });

  it("claims a typed code once signed in", async () => {
    signedIn([]);
    render(<AddComputerPage />);
    fireEvent.change(screen.getByRole("textbox", { name: "Pairing link or code" }), {
      target: { value: "abcd efgh" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Add" }));
    });
    expect(store.pairByCode).toHaveBeenCalledWith("ABCD-EFGH");
  });

  it("says how to turn the camera back on when it was refused", async () => {
    signedOut();
    scanner.scanQrCode.mockRejectedValueOnce(new CameraDeniedError());
    render(<AddComputerPage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /Scan a QR code/ }));
    });
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("Camera access needed");
    expect(within(alert).getByRole("button", { name: "Open Settings" })).toBeTruthy();
  });

  it("refuses a QR code that is not a pairing", async () => {
    signedOut();
    scanner.scanQrCode.mockResolvedValueOnce("https://example.com/menu");
    render(<AddComputerPage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /Scan a QR code/ }));
    });
    expect(screen.getByRole("alert").textContent).toBe("That QR code is not a rein pairing link.");
  });

  it("keeps the daemon URL form behind Connect by URL in a debug build", () => {
    signedOut();
    render(<AddComputerPage />);
    expect(screen.queryByLabelText("Daemon URL")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Connect by URL/ }));
    expect(screen.getByLabelText("Daemon URL")).toBeTruthy();
    expect(screen.getByLabelText("Access token")).toBeTruthy();
  });
});
