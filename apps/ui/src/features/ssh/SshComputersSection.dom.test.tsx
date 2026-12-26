// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Connection = { status: string; error: { code: string; message: string } | null };

const app = vi.hoisted(() => ({
  connections: {} as Record<string, Connection>,
  toasts: [] as Array<{ variant: string; title: string; description?: string }>,
}));

vi.mock("@/lib/store/appStore", () => ({
  navigate: vi.fn(),
  sliceFor: (key: string, state: { elsewhere: Record<string, { connection: Connection }> }) =>
    state.elsewhere[key],
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      focus: "local",
      elsewhere: Object.fromEntries(
        Object.entries(app.connections).map(([key, connection]) => [key, { connection }]),
      ),
    }),
}));

vi.mock("@/lib/toast", () => ({
  pushToast: (toast: { variant: string; title: string; description?: string }) => {
    app.toasts.push(toast);
    return "toast";
  },
}));

const actions = vi.hoisted(() => ({
  pairAgain: vi.fn(async (_id: string, _password?: string): Promise<void> => undefined),
  remove: vi.fn(async (_id: string) => ({ revoked: true })),
}));

vi.mock("./sshActions", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./sshActions")>()),
  pairAgain: actions.pairAgain,
  removeSshComputer: actions.remove,
}));

import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { ensureNamespaces } from "@/lib/i18n";
import {
  type SshComputer,
  type SshForwardState,
  type SshShell,
  setSshShellForTests,
} from "@/lib/platform/sshShell";
import { pauseBeforeConfirming } from "@/test/twoStep";
import { SshComputersSection } from "./SshComputersSection";
import { resetSshComputersForTests } from "./sshComputers";

await ensureNamespaces(PANE_NAMESPACES.sshComputers);

const ID = "0123456789abcdef";
const KEY = `ssh:${ID}`;
const box: SshComputer = {
  id: ID,
  target: "me@box",
  label: "box",
  daemon_key: "ab".repeat(32),
  port: 52011,
  forward: "up",
};

type ForwardChange = { id: string; port: number; forward: SshForwardState };
const bridge = {
  reconnect: vi.fn(async (_id: string, _password?: string): Promise<void> => undefined),
  emit: (_change: ForwardChange): void => undefined,
};

function shell(computer: SshComputer): void {
  setSshShellForTests({
    check: vi.fn(),
    trustHostKey: vi.fn(),
    add: vi.fn(),
    pairAgain: vi.fn(),
    computers: vi.fn(async () => [computer]),
    suggestions: vi.fn(async () => []),
    reconnect: bridge.reconnect,
    remove: vi.fn(async () => undefined),
    keys: vi.fn(async () => []),
    recordKey: vi.fn(async () => undefined),
    keyRevoked: vi.fn(async () => undefined),
    onProgress: async () => () => undefined,
    onForward: async (listener) => {
      bridge.emit = listener;
      return () => undefined;
    },
  } as SshShell);
}

async function show(connection: Connection, computer = box): Promise<void> {
  app.connections[KEY] = connection;
  shell(computer);
  resetSshComputersForTests([computer]);
  await act(async () => {
    render(<SshComputersSection />);
  });
}

beforeEach(() => {
  app.connections = {};
  app.toasts = [];
  actions.pairAgain.mockReset();
  bridge.reconnect.mockReset();
});

afterEach(() => {
  cleanup();
  setSshShellForTests(null);
});

describe("Settings → Hosts → Over SSH (ADR-142)", () => {
  it("says a computer refused this app over a healthy tunnel, and offers Pair again", async () => {
    // The key was revoked there: the connection stopped dialing, the tunnel is up.
    await show({
      status: "offline",
      error: { code: "unauthorized", message: "device is not paired" },
    });
    expect(screen.getByText("Refused this app. Pair it again.")).toBeTruthy();
    expect(screen.queryByText("Connecting…")).toBeNull();
    expect(screen.getByRole("button", { name: "Pair again" })).toBeTruthy();
  });

  it("offers no Pair again on a computer that is connected or still connecting", async () => {
    await show({ status: "online", error: null });
    expect(screen.getByText("Connected")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Pair again" })).toBeNull();
    cleanup();
    await show({ status: "connecting", error: null });
    expect(screen.getByText("Connecting…")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Pair again" })).toBeNull();
  });

  it("shows why Pair again did not work, as Remove does", async () => {
    actions.pairAgain.mockRejectedValueOnce({
      kind: "pair_failed",
      detail: "the computer did not finish the pairing in time",
    });
    await show({
      status: "offline",
      error: { code: "unauthorized", message: "device is not paired" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Pair again" }));
    });
    expect(actions.pairAgain).toHaveBeenCalledWith(ID, undefined);
    expect(app.toasts).toEqual([
      {
        variant: "error",
        title: "Pairing didn't work",
        description: "the computer did not finish the pairing in time",
      },
    ]);
  });

  it("removes on a second press after a pause, never on a double tap", async () => {
    await show({ status: "online", error: null });
    const tap = (name: string) =>
      act(async () => {
        fireEvent.click(screen.getByRole("button", { name }));
      });
    await tap("Remove");
    expect(screen.getByRole("status").textContent).toContain("revokes this app");
    await tap("Remove box?");
    expect(actions.remove).not.toHaveBeenCalled();
    await pauseBeforeConfirming();
    await tap("Remove box?");
    expect(actions.remove).toHaveBeenCalledExactlyOnceWith(ID);
  });

  const waiting: SshForwardState = { waiting: { retry_in_ms: 30_000, reason: "auth_needed" } };
  const offline = { status: "connecting", error: null };
  const field = () => screen.queryByLabelText<HTMLInputElement>("Password for me@box");
  const press = (name: string) =>
    act(async () => {
      fireEvent.click(screen.getByRole("button", { name }));
    });
  const forward = (state: SshForwardState) =>
    act(async () => bridge.emit({ id: ID, port: 52011, forward: state }));
  const typePassword = (value: string) =>
    act(async () => {
      fireEvent.change(field() as HTMLInputElement, { target: { value } });
    });

  it("can replace an expired SSH password while pairing over a live tunnel", async () => {
    actions.pairAgain.mockRejectedValueOnce({ kind: "auth_needed", detail: "" });
    await show({ status: "offline", error: { code: "unauthorized", message: "not paired" } });
    await press("Pair again");
    await typePassword("new password");
    await press("Sign in");
    expect(actions.pairAgain).toHaveBeenLastCalledWith(ID, "new password");
    expect(bridge.reconnect).not.toHaveBeenCalled();
    expect(field()).toBeNull();
  });

  it("signs in again with a password, and says when the server refused it", async () => {
    await show(offline, { ...box, forward: waiting });
    // Waits for the person, so no countdown.
    expect(screen.getByText("Signing in needs you")).toBeTruthy();
    expect(field()).toBeNull();
    await press("Use a password");
    expect(field()?.type).toBe("password");
    // A dial meanwhile keeps what is typed.
    await typePassword("wrong");
    await forward("connecting");
    await forward(waiting);
    expect(field()?.value).toBe("wrong");
    expect(screen.queryByRole("alert")).toBeNull();

    // A key retry is already in progress when the password is submitted.
    await forward("connecting");
    await press("Sign in");
    expect(bridge.reconnect).toHaveBeenLastCalledWith(ID, "wrong");
    expect(field()).toBeNull();
    await forward("connecting");
    await forward({ waiting: { retry_in_ms: 0, reason: "auth_needed" } });
    expect(screen.getByRole("alert").textContent).toBe("The server didn't accept that password");
    expect(field()?.value).toBe("");

    await typePassword("right");
    await press("Sign in");
    expect(bridge.reconnect).toHaveBeenLastCalledWith(ID, "right");
    await forward("connecting");
    await forward("up");
    expect(field()).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("tries the SSH key again without a password, and forgets one typed", async () => {
    await show(offline, { ...box, forward: waiting });
    await press("Use a password");
    await typePassword("s3cret");
    await press("Try SSH key again");
    expect(bridge.reconnect).toHaveBeenCalledTimes(1);
    expect(bridge.reconnect).toHaveBeenCalledWith(ID, undefined);
    await press("Use a password");
    expect(field()?.value).toBe("");
  });

  it("offers no password for a failure signing in cannot fix", async () => {
    await show(offline, {
      ...box,
      forward: { waiting: { retry_in_ms: 4_000, reason: "unreachable" } },
    });
    expect(screen.getByText(/Reconnecting in 4 s/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reconnect" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Use a password" })).toBeNull();
  });
});
