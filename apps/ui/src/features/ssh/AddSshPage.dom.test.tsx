// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

const actions = vi.hoisted(() => ({
  adoptAdded: vi.fn(async (_added: unknown) => undefined),
}));

vi.mock("./sshActions", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./sshActions")>();
  return { ...actual, adoptAdded: actions.adoptAdded };
});

import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { ensureNamespaces } from "@/lib/i18n";
import {
  type SshAdded,
  type SshCheckResult,
  type SshShell,
  type SshStage,
  setSshShellForTests,
} from "@/lib/platform/sshShell";
import { AddSshPage } from "./AddSshPage";

await ensureNamespaces(PANE_NAMESPACES.addSsh);

const report = {
  os: "Linux",
  arch: "x86_64",
  target: "x86_64-unknown-linux-musl",
  harnesses_found: ["claude"],
  harnesses_missing: ["codex", "opencode"],
  reind: [],
};

const added: SshAdded = {
  computer: {
    id: "0123456789abcdef",
    target: "me@box",
    label: "box",
    daemon_key: "ab".repeat(32),
    port: 52011,
    forward: "up",
  },
  pairing: "rein://pair?e=x",
  report,
};

/** A fake desktop shell whose answers each test scripts. */
function fakeShell(overrides: Partial<SshShell> = {}) {
  const progress = new Set<(event: { target: string; stage: SshStage }) => void>();
  const emit = (target: string, stage: SshStage) => {
    for (const listener of progress) listener({ target, stage });
  };
  const shell: SshShell = {
    check: vi.fn(async (): Promise<SshCheckResult> => ({ kind: "ready", report })),
    trustHostKey: vi.fn(async () => undefined),
    add: vi.fn(async (target: string) => {
      for (const stage of ["checking", "starting", "pairing", "forwarding"] as const) {
        emit(target, stage);
      }
      return added;
    }),
    pairAgain: vi.fn(async () => ""),
    computers: vi.fn(async () => []),
    reconnect: vi.fn(async () => undefined),
    remove: vi.fn(async () => undefined),
    onProgress: async (listener) => {
      progress.add(listener);
      return () => progress.delete(listener);
    },
    onForward: async () => () => undefined,
    ...overrides,
  };
  setSshShellForTests(shell);
  return { shell, emit };
}

async function type(value: string) {
  const field = screen.getByPlaceholderText("user@host or SSH alias");
  await act(async () => {
    fireEvent.change(field, { target: { value } });
  });
}

async function click(name: string | RegExp) {
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name }));
  });
}

afterEach(() => {
  cleanup();
  setSshShellForTests(null);
  actions.adoptAdded.mockClear();
});

describe("Add over SSH (ADR-142)", () => {
  it("says it is a desktop feature where there is no shell", () => {
    setSshShellForTests(null);
    render(<AddSshPage />);
    expect(screen.getByText("Adding a computer over SSH works in the desktop app.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Test connection" })).toHaveProperty(
      "disabled",
      true,
    );
  });

  it("tests the connection and reports what the computer is missing", async () => {
    const { shell } = fakeShell();
    render(<AddSshPage />);
    await type("me@box");
    await click("Test connection");
    expect(shell.check).toHaveBeenCalledWith("me@box");
    expect(screen.getByText("Test results")).toBeTruthy();
    expect(screen.getByText("Linux x86_64")).toBeTruthy();
    expect(screen.getByText(/not found: codex/)).toBeTruthy();
    expect(screen.getByText(/login shell's PATH/)).toBeTruthy();
    expect(shell.add).not.toHaveBeenCalled();
  });

  it("shows a new host key's fingerprint and trusts it only when asked", async () => {
    let trusted = false;
    const { shell } = fakeShell({
      check: vi.fn(
        async (): Promise<SshCheckResult> =>
          trusted
            ? { kind: "ready", report }
            : {
                kind: "host_key",
                token: "token-1",
                host: "box",
                fingerprints: [{ key_type: "ED25519", sha256: "SHA256:abcDEF" }],
              },
      ),
      trustHostKey: vi.fn(async () => {
        trusted = true;
      }),
    });
    render(<AddSshPage />);
    await type("me@box");
    await click("Test connection");
    expect(screen.getByText("First connection to box")).toBeTruthy();
    expect(screen.getByText("SHA256:abcDEF")).toBeTruthy();
    expect(shell.trustHostKey).not.toHaveBeenCalled();

    // Cancelling trusts nothing.
    await click("Cancel");
    expect(shell.trustHostKey).not.toHaveBeenCalled();
    expect(screen.queryByText("SHA256:abcDEF")).toBeNull();

    await click("Test connection");
    await click("Trust and continue");
    expect(shell.trustHostKey).toHaveBeenCalledWith("token-1");
    expect(screen.getByText("Test results")).toBeTruthy();
  });

  it("adds the computer, walks its stages and keeps the pairing", async () => {
    const { shell } = fakeShell();
    render(<AddSshPage />);
    await type("me@box");
    await click("Add computer");
    expect(shell.add).toHaveBeenCalledWith("me@box");
    expect(actions.adoptAdded).toHaveBeenCalledWith(added);
    expect(screen.getByText("box is added")).toBeTruthy();
    // A kept reind skips downloading and copying.
    expect(screen.getAllByText("Not needed")).toHaveLength(2);
    expect(screen.getByRole("button", { name: "Open box" })).toBeTruthy();
  });

  it("words a failure by its kind and keeps ssh's own text under Details", async () => {
    fakeShell({
      check: vi.fn(async () => {
        throw { kind: "auth_needed", detail: "me@box: Permission denied (publickey)." };
      }),
    });
    render(<AddSshPage />);
    await type("me@box");
    await click("Test connection");
    expect(screen.getByRole("alert").textContent).toContain("Signing in needs you");
    expect(screen.getByText("Details")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Try again" })).toBeTruthy();
  });

  it("shows the stage an add failed on", async () => {
    fakeShell({
      add: vi.fn(async () => {
        throw { kind: "install_failed", detail: "mismatch none" };
      }),
    });
    render(<AddSshPage />);
    await type("me@box");
    await click("Add computer");
    expect(screen.getByRole("alert").textContent).toContain("Couldn't install rein there");
    expect(actions.adoptAdded).not.toHaveBeenCalled();
  });
});
