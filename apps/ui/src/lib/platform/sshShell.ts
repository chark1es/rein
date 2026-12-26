/**
 * The desktop shell's SSH commands, as the view sees them (ADR-142).
 *
 * Only the desktop app can add a computer over SSH: it runs the person's own
 * `ssh` and owns the port forward to the computer's daemon. The phone, the
 * hosted web app and a browser page have no bridge (`null`), and the option is
 * not shown there. Kept small and free of React: the connection layer reads it
 * at start to keep each SSH computer connected.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import { MOCK_ALLOWED, readBootConfig } from "@/lib/client/config";
import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";

/** Why an SSH step failed; the view words each kind (`ssh:failure.*`). */
export type SshFailureKind =
  | "invalid_target"
  | "already_added"
  | "not_found"
  | "ssh_missing"
  | "host_key_unknown"
  | "host_key_changed"
  | "auth_needed"
  | "host_not_found"
  | "unreachable"
  | "shell_unsupported"
  | "unsupported"
  | "release_unavailable"
  | "install_failed"
  | "start_failed"
  | "forward_failed"
  | "pair_failed"
  | "reind_too_old"
  | "daemon_busy"
  | "keys_unreadable"
  | "daemon_changed"
  | "other";

/** A failed step: its kind, and `ssh`'s or reind's own text for Details. */
export type SshFailure = { kind: SshFailureKind; detail: string };

/** The stages of an add, in order. */
export type SshStage =
  | "checking"
  | "fetching"
  | "uploading"
  | "starting"
  | "pairing"
  | "forwarding"
  | "ready"
  | { failed: SshFailureKind };

/** A forward's state. */
export type SshForwardState =
  | "connecting"
  | "up"
  | "stopped"
  | { waiting: { retry_in_ms: number; reason: SshFailureKind } };

/** What the host has. */
export type SshHostReport = {
  os: string;
  arch: string;
  target: string | null;
  harnesses_found: string[];
  harnesses_missing: string[];
  reind: { path: string | null; version: string | null }[];
  /** `glibc 2.35` on Linux; null elsewhere, or with no glibc. */
  libc?: string | null;
  /**
   * Whether systemd keeps the person's services running while they are signed
   * out there; false means rein stops when the tunnel's session ends. Null
   * where systemd does not manage it, or it could not be read.
   */
  linger?: boolean | null;
};

export type SshFingerprint = { key_type: string; sha256: string };

/** What Test connection found. */
export type SshCheckResult =
  | { kind: "ready"; report: SshHostReport }
  | { kind: "host_key"; token: string; host: string; fingerprints: SshFingerprint[] };

/** A computer added over SSH. */
export type SshComputer = {
  id: string;
  target: string;
  label: string;
  /** The daemon's Noise key, hex. */
  daemon_key: string;
  /** The loopback port the forward listens on here. */
  port: number;
  forward: SshForwardState;
};

export type SshAdded = { computer: SshComputer; pairing: string; report: SshHostReport };

export type SshShell = {
  /**
   * `password`, here and below, is only for a person who chose to sign in with
   * one; without it the shell uses their keys. The shell keeps it in memory for
   * that computer's connection and never writes it anywhere; neither does the
   * view.
   */
  check(target: string, password?: string): Promise<SshCheckResult>;
  trustHostKey(token: string): Promise<void>;
  add(target: string, password?: string): Promise<SshAdded>;
  /** Reuses the forward's sign-in unless a new password is supplied. */
  pairAgain(id: string, password?: string): Promise<string>;
  computers(): Promise<SshComputer[]>;
  /**
   * Hosts the person's `~/.ssh/config` names and this app has not added
   * (ADR-271). Rejects on a desktop app older than this.
   */
  suggestions(): Promise<string[]>;
  /**
   * Dials a waiting forward now. Without `password` the shell signs in with
   * what it has: the person's keys, or a password it still holds.
   */
  reconnect(id: string, password?: string): Promise<void>;
  remove(id: string): Promise<void>;
  /**
   * Every key (hex) computer `id` may still trust, from the shell's ledger:
   * each attempt at adding it, until it confirmed each revoke (ADR-142).
   * Rejects (`keys_unreadable`) when the ledger cannot be read; never empty
   * on a bad read.
   */
  keys(id: string): Promise<string[]>;
  /** Writes `key` (hex) to the ledger, durably, before it is used. */
  recordKey(id: string, key: string): Promise<void>;
  /** Drops `key` from the ledger: the computer confirmed its revoke. */
  keyRevoked(id: string, key: string): Promise<void>;
  onProgress(
    listener: (progress: { target: string; stage: SshStage }) => void,
  ): Promise<() => void>;
  onForward(
    listener: (change: { id: string; port: number; forward: SshForwardState }) => void,
  ): Promise<() => void>;
};

let override: SshShell | null = null;

/** Tests and the dev mock (`?mock=1&ssh=…`) put a fake shell here. */
export function setSshShellForTests(shell: SshShell | null): void {
  override = shell;
}

/** Whether a value is an SSH failure the shell sent. */
export function isSshFailure(value: unknown): value is SshFailure {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as { kind?: unknown }).kind === "string" &&
    typeof (value as { detail?: unknown }).detail === "string"
  );
}

/**
 * Whether this page may reach the desktop shell's real SSH bridge: never in
 * demo mode or the dev mock, which show made-up computers and must not list,
 * dial or forget the person's own (ADR-142).
 */
export function nativeSshAllowed(): boolean {
  if (typeof window === "undefined" || isDemoMode()) return false;
  return !readBootConfig().mock;
}

let forwardsSynced = false;

/**
 * Tells the desktop shell, once per page, whether this session keeps the
 * forwards of the computers added over SSH up. The shell starts none on its
 * own: the desktop app asks for them here, and demo mode or the dev mock
 * stops them all, so no `ssh` reaches the person's hosts behind a demo
 * (ADR-142). Nothing elsewhere: the phone, the hosted web app and a browser
 * page have no shell to tell.
 */
export function syncSshForwards(): void {
  if (forwardsSynced || override || secretShell() !== "desktop") return;
  const shell = tauriInternals();
  if (!shell) return;
  forwardsSynced = true;
  const command = nativeSshAllowed() ? "ssh_forwards_run" : "ssh_forwards_stop";
  void shell.invoke<void>(command).catch(() => undefined);
}

/** Test hook. */
export function resetSshForwardsSyncForTests(): void {
  forwardsSynced = false;
}

/** Key sign-in sends no password argument at all. */
function passwordArg(password: string | undefined): { password?: string } {
  return password === undefined ? {} : { password };
}

/** The desktop shell's SSH commands, or `null` where there are none. */
export function sshShell(): SshShell | null {
  if (override) return override;
  if (!nativeSshAllowed() || secretShell() !== "desktop") return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return {
    check: (target, password) =>
      shell.invoke<SshCheckResult>("ssh_check", { target, ...passwordArg(password) }),
    trustHostKey: (token) => shell.invoke<void>("ssh_trust_host_key", { token }),
    add: (target, password) =>
      shell.invoke<SshAdded>("ssh_add", { target, ...passwordArg(password) }),
    pairAgain: (id, password) =>
      shell.invoke<string>("ssh_pair_again", { id, ...passwordArg(password) }),
    computers: () => shell.invoke<SshComputer[]>("ssh_computers"),
    suggestions: () => shell.invoke<string[]>("ssh_suggestions"),
    reconnect: (id, password) =>
      shell.invoke<void>("ssh_reconnect", { id, ...passwordArg(password) }),
    remove: (id) => shell.invoke<void>("ssh_remove", { id }),
    keys: (id) => shell.invoke<string[]>("ssh_keys", { id }),
    recordKey: (id, key) => shell.invoke<void>("ssh_key_record", { id, key }),
    keyRevoked: (id, key) => shell.invoke<void>("ssh_key_revoked", { id, key }),
    onProgress: (listener) => listenOnShell("rein://ssh-progress", listener),
    onForward: (listener) => listenOnShell("rein://ssh-forward", listener),
  };
}

/**
 * Whether this app offers Add over SSH: the desktop app, or the dev mock
 * with `?mock=1&ssh=<scenario>` (a build-time constant folds that away in a
 * release bundle).
 */
export function sshAvailable(): boolean {
  if (sshShell() !== null) return true;
  if (!MOCK_ALLOWED || typeof window === "undefined") return false;
  const params = new URLSearchParams(window.location.search);
  return params.get("mock") === "1" && params.get("ssh") !== null;
}
