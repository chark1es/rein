// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const store = vi.hoisted(() => ({
  pickMachine: vi.fn(
    async (_id: string, _options?: { quiet?: boolean }): Promise<MachinePick> => "connected",
  ),
  signIn: vi.fn(async (_provider: string) => undefined),
  pairByCode: vi.fn(async (_code: string) => false),
}));

const scanner = vi.hoisted(() => ({
  scanQrCode: vi.fn<(options?: { onOpen?: () => void }) => Promise<string>>(),
  cancelScan: vi.fn(async () => undefined),
}));

vi.mock("./remoteStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./remoteStore")>();
  return {
    ...actual,
    pickMachine: store.pickMachine,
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
  return { ...actual, scanQrCode: scanner.scanQrCode, cancelScan: scanner.cancelScan };
});

import type { MachineSummary } from "@/gen";
import type { MachinePick } from "./remoteStore";
import "@/lib/i18n";
import { CameraDeniedError, ScanCancelledError } from "@/lib/platform/scanner";
import { store as appStore, getState } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { AddComputerPage } from "./AddComputerPage";
import { remoteErrorText } from "./remoteError";
import { remoteStore } from "./remoteStore";

await ensureNamespaces(["pairing", "settings"]);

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

function signedIn(machines: MachineSummary[], linked: MachineSummary[] = machines): void {
  remoteStore.setState({
    ...initialRemote,
    phase: "signed_in",
    user: { id: "u1", email: "me@example.com", display_name: "Me", avatar_url: null },
    machines,
    linkedMachines: linked,
    linkedSupported: true,
    activeMachineId: null,
    active: null,
  });
}

const CONNECT_LINK = `rein://pair?c=${encodeURIComponent("https://relay.example")}&m=m-orion&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&e=1999999999`;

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
    expect(store.pickMachine).not.toHaveBeenCalled();
    expect(remoteStore.getState().activeMachineId).toBeNull();

    await act(async () => {
      fireEvent.click(row);
    });
    expect(store.pickMachine).toHaveBeenCalledWith("m-atlas", { quiet: true });
    expect(getState().ui.route).toEqual({ kind: "inbox" });
  });

  it("lands on home after a pick, replacing Add a computer in the history", async () => {
    signedIn([machine("m-atlas", "atlas")]);
    window.history.replaceState({}, "", "/");
    window.history.pushState({}, "", "/add");
    const depth = window.history.length;
    render(<AddComputerPage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /atlas/ }));
    });
    expect(getState().ui.route).toEqual({ kind: "inbox" });
    expect(window.location.pathname).toBe("/");
    expect(window.history.length).toBe(depth);
  });

  it("offers an offline computer too: it may answer on its LAN or tailnet", async () => {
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
    expect(offline.disabled).toBe(false);
    expect(within(offline).getByText(/Offline · /)).toBeTruthy();
    await act(async () => {
      fireEvent.click(offline);
    });
    expect(store.pickMachine).toHaveBeenCalledWith("m-box", { quiet: true });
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

  it("sends a computer this phone is not paired with into pairing, not into use", async () => {
    // The relay opens sessions only to linked computers (`machine_forbidden`).
    signedIn(
      [machine("m-atlas", "atlas"), machine("m-orion", "orion")],
      [machine("m-atlas", "atlas")],
    );
    render(<AddComputerPage />);
    const row = screen.getByRole("button", { name: /orion/ });
    expect(within(row).getByText("Not paired with this phone")).toBeTruthy();

    await act(async () => {
      fireEvent.click(row);
    });
    expect(store.pickMachine).not.toHaveBeenCalled();
    expect(remoteStore.getState().activeMachineId).toBeNull();
    const note = screen.getByRole("status", { name: "Pair with orion first" });
    // The desktop app's own pairing screen comes first, by its real path;
    // the command stays for a computer without the app.
    expect(note.textContent).toContain(
      "open the rein app and go to Settings → Hosts & devices → Pair through relay",
    );
    expect(note.textContent).toContain("Without the app, run reind pair on orion");

    // Its QR code goes through the scanner; its code goes in the field.
    scanner.scanQrCode.mockResolvedValueOnce(CONNECT_LINK);
    await act(async () => {
      fireEvent.click(within(note).getByRole("button", { name: "Scan QR code" }));
    });
    expect(scanner.scanQrCode).toHaveBeenCalledOnce();
    fireEvent.click(within(note).getByRole("button", { name: "Type code" }));
    expect(document.activeElement).toBe(
      screen.getByRole("textbox", { name: "Pairing link or code" }),
    );
  });

  it("draws Cancel over the camera and treats closing it as nothing gone wrong", async () => {
    signedOut();
    let reject: (error: unknown) => void = () => undefined;
    scanner.scanQrCode.mockImplementationOnce(
      (options) =>
        new Promise<string>((_resolve, fail) => {
          options?.onOpen?.();
          reject = fail;
        }),
    );
    scanner.cancelScan.mockImplementationOnce(async () => {
      reject(new ScanCancelledError());
    });
    render(<AddComputerPage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /Scan a QR code/ }));
    });
    const camera = screen.getByRole("dialog", { name: "Point the camera at the pairing QR code." });
    expect(document.documentElement.classList.contains("q-scanning")).toBe(true);

    await act(async () => {
      fireEvent.click(within(camera).getByRole("button", { name: "Cancel" }));
    });
    expect(scanner.cancelScan).toHaveBeenCalledOnce();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.documentElement.classList.contains("q-scanning")).toBe(false);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("offers to go on with a pairing link opened before sign-in", async () => {
    signedIn([machine("m-orion", "orion")]);
    remoteStore.setState({ ...remoteStore.getState(), resumePairing: CONNECT_LINK });
    render(<AddComputerPage />);
    expect(screen.getByRole("heading", { name: "Finish pairing with orion" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(getState().ui.route).toEqual({
      kind: "placeholder",
      surface: "pairing",
      path: "/pairing",
    });
    expect(remoteStore.getState().resumePairing).toBeNull();
  });

  it("keeps that link while signed out, without telling the person to scan again", () => {
    signedOut();
    remoteStore.setState({
      ...remoteStore.getState(),
      resumePairing: CONNECT_LINK,
      error: { kind: "signInToScan" },
    });
    render(<AddComputerPage />);
    expect(
      screen.getByText(
        "Sign in to finish pairing with the link you opened. It is kept until then.",
      ),
    ).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("still says a sign-in failed while that link is kept", () => {
    signedOut();
    remoteStore.setState({
      ...remoteStore.getState(),
      resumePairing: CONNECT_LINK,
      error: { kind: "signInDenied" },
    });
    render(<AddComputerPage />);
    expect(screen.getByRole("alert").textContent).toBe(remoteErrorText({ kind: "signInDenied" }));
    expect(
      screen.getByText(
        "Sign in to finish pairing with the link you opened. It is kept until then.",
      ),
    ).toBeTruthy();
  });

  it("offers pairing, not a guess, when the link to a computer cannot be checked", async () => {
    signedIn([machine("m-orion", "orion")], []);
    // The relay's linked list never arrived: the link is unknown.
    remoteStore.setState({ ...remoteStore.getState(), linkedSupported: null });
    store.pickMachine.mockResolvedValueOnce("unconfirmed");
    window.history.replaceState({}, "", "/add");
    render(<AddComputerPage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /orion/ }));
    });

    expect(store.pickMachine).toHaveBeenCalledWith("m-orion", { quiet: true });
    expect(window.location.pathname).toBe("/add");
    const note = screen.getByRole("status", { name: "Couldn't check orion" });
    expect(note.textContent).toContain("Settings → Hosts & devices → Pair through relay");
    expect(note.textContent).toContain("reind pair");
    expect(within(note).getByRole("button", { name: "Scan QR code" })).toBeTruthy();

    // Trying again goes home once the link is confirmed.
    await act(async () => {
      fireEvent.click(within(note).getByRole("button", { name: "Retry" }));
    });
    expect(store.pickMachine).toHaveBeenCalledTimes(2);
    expect(getState().ui.route).toEqual({ kind: "inbox" });
  });

  it("does not call the computer in use green while it is not connected", () => {
    signedIn([machine("m-atlas", "atlas")]);
    remoteStore.setState({ ...remoteStore.getState(), activeMachineId: "m-atlas" });
    appStore.setState({
      ...getState(),
      noComputer: false,
      connection: { ...getState().connection, status: "offline" },
    });
    render(<AddComputerPage />);
    const row = screen.getByRole("button", { name: /atlas/ });
    expect(row.getAttribute("aria-current")).toBe("true");
    expect(within(row).getByText("In use · Offline")).toBeTruthy();
    expect(row.querySelector(".q-dot.on")).toBeNull();

    act(() => {
      appStore.setState({
        ...getState(),
        connection: { ...getState().connection, status: "online" },
      });
    });
    expect(within(row).getByText("In use")).toBeTruthy();
    expect(row.querySelector(".q-dot.on")).not.toBeNull();
  });

  it("calls the computer in use in use, even when the cached linked list lacks it", () => {
    const atlas = machine("m-atlas", "atlas");
    signedIn([atlas], []);
    remoteStore.setState({ ...remoteStore.getState(), activeMachineId: "m-atlas" });
    appStore.setState({
      ...getState(),
      noComputer: false,
      connection: { ...getState().connection, status: "online" },
    });
    render(<AddComputerPage />);
    const row = screen.getByRole("button", { name: /atlas/ });
    expect(within(row).getByText("In use")).toBeTruthy();
    expect(within(row).queryByText("Not paired with this phone")).toBeNull();
    // Nothing to do with it here, so no way into the pairing note either.
    expect((row as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("a code check left with Back (ADR-083)", () => {
  const PENDING = {
    sas: "1234 5678 9012",
    machineName: "orion",
    active: {
      connectUrl: "https://relay.example",
      machineId: "m-orion",
      machineName: "orion",
      daemonNoiseKey: "ab".repeat(32),
      addresses: [],
      online: true,
      relay: true,
    },
    method: "code" as const,
    waiting: false,
    attempt: 1,
  };

  it("stays on Add a computer and offers the way back, instead of pushing forward again", async () => {
    signedIn([machine("m-orion", "orion")]);
    // Attempt 0 is never current: a newer claim began since and failed.
    const stale = { ...PENDING, attempt: 0 };
    remoteStore.setState({ ...remoteStore.getState(), sasConfirm: stale });
    appStore.setState({
      ...getState(),
      ui: { ...getState().ui, route: { kind: "placeholder", surface: "add", path: "/add" } },
    });
    render(<AddComputerPage />);
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(getState().ui.route).toEqual({ kind: "placeholder", surface: "add", path: "/add" });

    expect(screen.getByRole("heading", { name: "Finish pairing with orion" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Compare code" }));
    expect(getState().ui.route).toEqual({
      kind: "placeholder",
      surface: "pairing",
      path: "/pairing",
    });
    const reopened = remoteStore.getState().sasConfirm;
    expect(reopened).toMatchObject({ sas: PENDING.sas, waiting: false, active: PENDING.active });
    // Compare code reopens it as a fresh attempt, so its "They match" counts.
    expect(reopened?.attempt).toBeGreaterThan(0);
  });

  it("can set it aside, which changes nothing else", () => {
    signedIn([machine("m-orion", "orion")]);
    remoteStore.setState({ ...remoteStore.getState(), sasConfirm: PENDING });
    render(<AddComputerPage />);
    fireEvent.click(screen.getByRole("button", { name: "Not now" }));
    expect(remoteStore.getState().sasConfirm).toBeNull();
    expect(remoteStore.getState().user).not.toBeNull();
    expect(screen.queryByRole("heading", { name: "Finish pairing with orion" })).toBeNull();
  });

  /** A code check this page load showed and nobody finished. */
  function keptCheck({ setAside = false, deviceId = "phone" } = {}) {
    remoteStore.setState({
      ...remoteStore.getState(),
      codeChecks: {
        "m-orion": { active: PENDING.active, method: "code", sas: PENDING.sas, deviceId, setAside },
      },
      connectUrl: "https://relay.example",
      device: { id: "phone" } as never,
    });
  }

  it("is offered again when kept: the note and the row say so, and the note reopens it", () => {
    signedIn([machine("m-orion", "orion")]);
    keptCheck();
    render(<AddComputerPage />);

    expect(screen.getByRole("heading", { name: "Finish pairing with orion" })).toBeTruthy();
    const row = screen.getByRole("button", { name: /orion/ });
    expect(within(row).getByText("Code not compared yet")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Compare code" }));
    expect(getState().ui.route).toEqual({
      kind: "placeholder",
      surface: "pairing",
      path: "/pairing",
    });
    expect(remoteStore.getState().sasConfirm).toMatchObject({ sas: PENDING.sas, waiting: false });
    expect(remoteStore.getState().active).toBeNull();
  });

  it("keeps the row blocked after Not now: tapping it goes to the code check, not into use", async () => {
    signedIn([machine("m-orion", "orion")]);
    keptCheck();
    appStore.setState({
      ...getState(),
      ui: { ...getState().ui, route: { kind: "placeholder", surface: "add", path: "/add" } },
    });
    render(<AddComputerPage />);
    fireEvent.click(screen.getByRole("button", { name: "Not now" }));

    expect(screen.queryByRole("heading", { name: "Finish pairing with orion" })).toBeNull();
    const row = screen.getByRole("button", { name: /orion/ });
    expect(within(row).getByText("Code not compared yet")).toBeTruthy();
    expect(remoteStore.getState().codeChecks["m-orion"]?.setAside).toBe(true);

    store.pickMachine.mockResolvedValueOnce("codeCheck");
    await act(async () => {
      fireEvent.click(row);
    });
    expect(store.pickMachine).toHaveBeenCalledWith("m-orion", { quiet: true });
    expect(getState().ui.route).toEqual({ kind: "placeholder", surface: "add", path: "/add" });
  });

  it("offers to pair again for a linked computer this phone never compared a code with", async () => {
    signedIn([machine("m-orion", "orion")]);
    // A check kept for another device key cannot be shown, so it is not offered.
    keptCheck({ deviceId: "phone-old" });
    remoteStore.setState({
      ...remoteStore.getState(),
      verified: { deviceId: "phone", machines: {} },
    });
    appStore.setState({
      ...getState(),
      ui: { ...getState().ui, route: { kind: "placeholder", surface: "add", path: "/add" } },
    });
    render(<AddComputerPage />);

    expect(screen.queryByRole("heading", { name: "Finish pairing with orion" })).toBeNull();
    const row = screen.getByRole("button", { name: /orion/ });
    expect(within(row).getByText("Code not compared yet")).toBeTruthy();

    store.pickMachine.mockResolvedValueOnce("pairAgain");
    await act(async () => {
      fireEvent.click(row);
    });
    expect(screen.getByRole("heading", { name: "Compare the code with orion first" })).toBeTruthy();
    expect(screen.getAllByRole("button", { name: "Scan QR code" }).length).toBeGreaterThan(0);
    expect(getState().ui.route).toEqual({ kind: "placeholder", surface: "add", path: "/add" });
  });

  it("calls a computer on the allowlist by its status, not Code not compared", () => {
    signedIn([machine("m-orion", "orion")]);
    remoteStore.setState({
      ...remoteStore.getState(),
      device: { id: "phone" } as never,
      verified: { deviceId: "phone", machines: { "m-orion": "aa".repeat(32) } },
    });
    render(<AddComputerPage />);
    const row = screen.getByRole("button", { name: /orion/ });
    expect(within(row).queryByText("Code not compared yet")).toBeNull();
  });

  it("calls a computer the account vouches for by its status, with no code to compare", () => {
    const trusted = { ...machine("m-orion", "orion"), account_trusted: true };
    signedIn([trusted]);
    remoteStore.setState({
      ...remoteStore.getState(),
      device: { id: "phone" } as never,
      verified: { deviceId: "phone", machines: {} },
    });
    render(<AddComputerPage />);
    const row = screen.getByRole("button", { name: /orion/ });
    expect(within(row).queryByText("Code not compared yet")).toBeNull();
    expect(within(row).getByText("Online")).toBeTruthy();
  });

  it("only offers the way back once the code is confirmed and the host is deciding", () => {
    signedIn([machine("m-orion", "orion")]);
    remoteStore.setState({ ...remoteStore.getState(), sasConfirm: { ...PENDING, waiting: true } });
    render(<AddComputerPage />);
    expect(screen.getByRole("heading", { name: "Waiting for orion" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Compare code" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Not now" })).toBeNull();
  });
});

describe("Add a computer in the hosted web app (ADR-098)", () => {
  afterEach(() => vi.unstubAllEnvs());

  it("says computers on the account appear by themselves, and links to the downloads", () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    signedIn([]);
    render(<AddComputerPage />);
    const page = document.body.textContent ?? "";
    expect(page).toContain("Computers signed in to this account appear here by themselves.");
    const download = screen.getByRole("link", { name: "Download rein" });
    expect(download.getAttribute("href")).toBe("/#download");
    expect(page).toContain("Choose the computer this browser should use.");
    for (const phrase of ["reind login", "reind pair --direct", "this phone", "scan", "Scan"]) {
      expect(page, phrase).not.toContain(phrase);
    }
    // One relay: no server to change.
    expect(screen.queryByRole("button", { name: "Change" })).toBeNull();
  });

  it("asks to pair a computer without a scanner or a phone", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    signedIn(
      [machine("m-atlas", "atlas"), machine("m-orion", "orion")],
      [machine("m-atlas", "atlas")],
    );
    render(<AddComputerPage />);
    const row = screen.getByRole("button", { name: /orion/ });
    expect(within(row).getByText("Not paired with this browser")).toBeTruthy();
    await act(async () => {
      fireEvent.click(row);
    });
    const note = screen.getByRole("status", { name: "Pair with orion first" });
    expect(note.textContent).toContain("type the code it shows here");
    expect(note.textContent).toContain("approves this browser");
    expect(note.textContent).not.toMatch(/scan|phone/i);
    expect(within(note).queryByRole("button", { name: "Scan QR code" })).toBeNull();
    expect(document.body.textContent).not.toMatch(/this phone|scan/i);
  });

  it("keeps the desktop and phone copy elsewhere", () => {
    signedIn([]);
    render(<AddComputerPage />);
    expect(document.body.textContent).toContain("reind login --connect");
    expect(document.body.textContent).toContain("Tap the computer this phone should use.");
  });
});
