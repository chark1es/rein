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
  pairAgain: vi.fn(async (_id: string): Promise<void> => undefined),
}));

vi.mock("./sshActions", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./sshActions")>()),
  pairAgain: actions.pairAgain,
}));

import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { ensureNamespaces } from "@/lib/i18n";
import { type SshComputer, type SshShell, setSshShellForTests } from "@/lib/platform/sshShell";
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

function shell(): void {
  setSshShellForTests({
    check: vi.fn(),
    trustHostKey: vi.fn(),
    add: vi.fn(),
    pairAgain: vi.fn(),
    computers: vi.fn(async () => [box]),
    reconnect: vi.fn(async () => undefined),
    remove: vi.fn(async () => undefined),
    keys: vi.fn(async () => []),
    recordKey: vi.fn(async () => undefined),
    keyRevoked: vi.fn(async () => undefined),
    onProgress: async () => () => undefined,
    onForward: async () => () => undefined,
  } as SshShell);
}

async function show(connection: Connection): Promise<void> {
  app.connections[KEY] = connection;
  shell();
  resetSshComputersForTests([box]);
  await act(async () => {
    render(<SshComputersSection />);
  });
}

beforeEach(() => {
  app.connections = {};
  app.toasts = [];
  actions.pairAgain.mockReset();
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
    expect(actions.pairAgain).toHaveBeenCalledWith(ID);
    expect(app.toasts).toEqual([
      {
        variant: "error",
        title: "Pairing didn't work",
        description: "the computer did not finish the pairing in time",
      },
    ]);
  });
});
