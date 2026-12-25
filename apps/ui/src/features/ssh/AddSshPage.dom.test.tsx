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
import { AddSshPage, fingerprintCommand } from "./AddSshPage";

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
    suggestions: vi.fn(async () => []),
    reconnect: vi.fn(async () => undefined),
    remove: vi.fn(async () => undefined),
    keys: vi.fn(async () => []),
    recordKey: vi.fn(async () => undefined),
    keyRevoked: vi.fn(async () => undefined),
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
  const field = screen.getByLabelText("Server IP or host");
  await act(async () => {
    fireEvent.change(field, { target: { value } });
  });
}

async function fill(label: string, value: string) {
  await act(async () => {
    fireEvent.change(screen.getByLabelText(label), { target: { value } });
  });
}

async function choose(name: "SSH key" | "Password") {
  await act(async () => {
    fireEvent.click(screen.getByRole("radio", { name }));
  });
}

const passwordField = () => screen.queryByLabelText<HTMLInputElement>("Server password");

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
    expect(shell.check).toHaveBeenCalledWith("me@box", undefined);
    expect(screen.getByText("Test results")).toBeTruthy();
    expect(screen.getByText("Linux x86_64")).toBeTruthy();
    expect(screen.getByText(/not found: codex/)).toBeTruthy();
    expect(screen.getByText(/login shell's PATH/)).toBeTruthy();
    expect(shell.add).not.toHaveBeenCalled();
  });

  it("offers the hosts of the SSH config, and still takes any text", async () => {
    const { shell } = fakeShell({ suggestions: vi.fn(async () => ["gpu-1", "gpu-2", "web"]) });
    render(<AddSshPage />);
    const field = await screen.findByRole("combobox", { name: "Server IP or host" });
    expect(await screen.findByRole("button", { name: "Show suggestions" })).toBeTruthy();
    act(() => field.focus());
    await type("gpu");
    expect(screen.getAllByRole("option").map((option) => option.textContent)).toEqual([
      "gpu-1",
      "gpu-2",
    ]);
    await act(async () => {
      fireEvent.keyDown(field, { key: "ArrowDown" });
      fireEvent.keyDown(field, { key: "Enter" });
    });
    expect(field).toHaveProperty("value", "gpu-1");
    expect(shell.add).not.toHaveBeenCalled();
    await click("Test connection");
    expect(shell.check).toHaveBeenLastCalledWith("gpu-1", undefined);
    // Text that matches no suggestion is as good.
    await type("g");
    expect(screen.getAllByRole("option")).toHaveLength(2);
    // Enter with none marked is the form's own: it is not taken for the list.
    expect(fireEvent.keyDown(field, { key: "Enter" })).toBe(true);
    await type("me@elsewhere");
    await click("Test connection");
    expect(shell.check).toHaveBeenLastCalledWith("me@elsewhere", undefined);
  });

  it("stays a plain field when the desktop app has no hosts to offer", async () => {
    const { shell } = fakeShell({
      suggestions: vi.fn(async () => {
        throw "command ssh_suggestions not found";
      }),
    });
    render(<AddSshPage />);
    await type("box");
    expect(screen.queryByRole("button", { name: "Show suggestions" })).toBeNull();
    await click("Test connection");
    expect(shell.check).toHaveBeenLastCalledWith("box", undefined);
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
    expect(screen.queryByRole("button", { name: "Add computer" })).toBeNull();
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
    expect(shell.add).toHaveBeenCalledWith("me@box", undefined);
    expect(actions.adoptAdded).toHaveBeenCalledWith(added);
    expect(screen.getByText("box is added")).toBeTruthy();
    // A kept reind skips downloading and copying.
    expect(screen.getAllByText("Not needed")).toHaveLength(2);
    expect(screen.getByRole("button", { name: "Open box" })).toBeTruthy();
    expect(screen.queryByRole("textbox", { name: "Server IP or host" })).toBeNull();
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

  it("reports success only after the new pairing's hello, and the error when it is refused", async () => {
    // A healthy tunnel, but the computer refuses the pairing: the checklist
    // never says "added", and the failure is shown.
    actions.adoptAdded.mockImplementationOnce(async () => {
      throw { kind: "pair_failed", detail: "device is not paired" };
    });
    fakeShell();
    render(<AddSshPage />);
    await type("me@box");
    await click("Add computer");
    expect(actions.adoptAdded).toHaveBeenCalledWith(added);
    expect(screen.queryByText("box is added")).toBeNull();
    expect(screen.getByRole("alert").textContent).toContain("Pairing didn't work");
    // The computer's own words stay under Details.
    expect(screen.getByText("Details")).toBeTruthy();
  });

  it("names the host key file that matches the key type shown", async () => {
    fakeShell({
      check: vi.fn(
        async (): Promise<SshCheckResult> => ({
          kind: "host_key",
          token: "token-2",
          host: "box",
          fingerprints: [{ key_type: "RSA", sha256: "SHA256:rsaPrint" }],
        }),
      ),
    });
    render(<AddSshPage />);
    await type("me@box");
    await click("Test connection");
    expect(screen.getByText("ssh-keygen -lf /etc/ssh/ssh_host_rsa_key.pub")).toBeTruthy();
    expect(fingerprintCommand("ECDSA")).toBe("ssh-keygen -lf /etc/ssh/ssh_host_ecdsa_key.pub");
    expect(fingerprintCommand("ED25519")).toBe("ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub");
  });

  it("says rein stops when the person signs out where lingering is off", async () => {
    const lingerOff = { ...report, linger: false };
    fakeShell({
      check: vi.fn(async (): Promise<SshCheckResult> => ({ kind: "ready", report: lingerOff })),
      add: vi.fn(async () => ({ ...added, report: lingerOff })),
    });
    render(<AddSshPage />);
    await type("me@box");
    await click("Test connection");
    expect(screen.getByText("rein stops")).toBeTruthy();
    expect(screen.getByText(/signed out of me@box/)).toBeTruthy();
    expect(screen.getByText("loginctl enable-linger")).toBeTruthy();

    await click("Add computer");
    expect(screen.getByText("box is added")).toBeTruthy();
    expect(screen.getByText(/signed out of me@box/)).toBeTruthy();
  });

  it("says nothing about signing out where systemd keeps rein running or does not manage it", async () => {
    fakeShell({
      check: vi.fn(
        async (): Promise<SshCheckResult> => ({
          kind: "ready",
          report: { ...report, linger: null },
        }),
      ),
    });
    render(<AddSshPage />);
    await type("me@box");
    await click("Test connection");
    expect(screen.queryByText(/signed out of/)).toBeNull();
  });

  it("joins the server and username, and splits a pasted user@host into them", async () => {
    const { shell } = fakeShell();
    render(<AddSshPage />);
    await fill("Server IP or host", "192.0.2.10:2222");
    await fill("Username", "root");
    await click("Test connection");
    expect(shell.check).toHaveBeenLastCalledWith("root@192.0.2.10:2222", undefined);

    await type("me@box");
    await act(async () => {
      fireEvent.blur(screen.getByLabelText("Server IP or host"));
    });
    expect(screen.getByLabelText("Server IP or host")).toHaveProperty("value", "box");
    expect(screen.getByLabelText("Username")).toHaveProperty("value", "me");
    await click("Test connection");
    expect(shell.check).toHaveBeenLastCalledWith("me@box", undefined);
  });

  it("recommends keys, and asks for a masked password only when it is chosen", async () => {
    const { shell } = fakeShell();
    render(<AddSshPage />);
    await type("me@box");
    expect(screen.getByRole("radio", { name: "SSH key" })).toHaveProperty("ariaChecked", "true");
    expect(screen.getByText("ssh-copy-id me@box")).toBeTruthy();
    expect(passwordField()).toBeNull();

    await choose("Password");
    expect(passwordField()?.type).toBe("password");
    expect(screen.getByRole("button", { name: "Add computer" })).toHaveProperty("disabled", true);
    await fill("Server password", " s3cret ");
    await click("Test connection");
    // Sent as typed: a space can be part of a password.
    expect(shell.check).toHaveBeenLastCalledWith("me@box", " s3cret ");
    expect(screen.getByText("Signed in with your password")).toBeTruthy();

    // Back to keys: the password is gone.
    await choose("SSH key");
    await click("Test connection");
    expect(shell.check).toHaveBeenLastCalledWith("me@box", undefined);
    await choose("Password");
    expect(passwordField()?.value).toBe("");
  });

  it("clears the password when the target changes, and drops a host key shown for the old one", async () => {
    const { shell } = fakeShell({
      check: vi.fn(
        async (): Promise<SshCheckResult> => ({
          kind: "host_key",
          token: "token-3",
          host: "box",
          fingerprints: [{ key_type: "ED25519", sha256: "SHA256:old" }],
        }),
      ),
    });
    render(<AddSshPage />);
    await type("me@box");
    await choose("Password");
    await fill("Server password", "s3cret");
    // Only moving the username into its own field is the same target.
    await act(async () => {
      fireEvent.blur(screen.getByLabelText("Server IP or host"));
    });
    expect(passwordField()?.value).toBe("s3cret");
    await click("Add computer");
    expect(screen.getByText("SHA256:old")).toBeTruthy();

    await fill("Server IP or host", "other");
    expect(passwordField()?.value).toBe("");
    expect(screen.queryByText("SHA256:old")).toBeNull();
    expect(shell.trustHostKey).not.toHaveBeenCalled();
    expect(shell.add).not.toHaveBeenCalled();

    await fill("Server password", "s3cret");
    await fill("Username", "root");
    expect(passwordField()?.value).toBe("");
  });

  it("carries the password through the host key and the install, then clears it", async () => {
    let trusted = false;
    const { shell } = fakeShell({
      check: vi.fn(
        async (): Promise<SshCheckResult> =>
          trusted
            ? { kind: "ready", report }
            : {
                kind: "host_key",
                token: "token-4",
                host: "box",
                fingerprints: [{ key_type: "ED25519", sha256: "SHA256:new" }],
              },
      ),
      trustHostKey: vi.fn(async () => {
        trusted = true;
      }),
    });
    render(<AddSshPage />);
    await type("me@box");
    await choose("Password");
    await fill("Server password", "s3cret");
    await click("Add computer");
    await click("Trust and continue");
    expect(shell.check).toHaveBeenLastCalledWith("me@box", "s3cret");
    expect(shell.add).toHaveBeenCalledWith("me@box", "s3cret");
    expect(screen.getByText("box is added")).toBeTruthy();
    expect(passwordField()?.value).toBe("");
  });

  it("offers a password where keys were refused, and clears one the server refused", async () => {
    const { shell } = fakeShell({
      check: vi.fn(async () => {
        throw { kind: "auth_needed", detail: "Permission denied" };
      }),
    });
    render(<AddSshPage />);
    await type("me@box");
    await click("Test connection");
    await click("Use a password");
    expect(document.activeElement).toBe(passwordField());
    await fill("Server password", "wrong");
    await click("Test connection");
    expect(shell.check).toHaveBeenLastCalledWith("me@box", "wrong");
    expect(screen.getByRole("alert").textContent).toContain(
      "The server didn't accept that password",
    );
    expect(passwordField()?.value).toBe("");
    expect(document.activeElement).toBe(passwordField());
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });
});
