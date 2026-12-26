/**
 * A stand-in desktop shell for the Add over SSH page in the dev mock
 * (`?mock=1&ssh=<scenario>`), so the flow can be seen and screenshotted
 * without a desktop build or a real host. `MOCK_ALLOWED` is a build-time
 * constant: a release bundle never installs it.
 *
 * Scenarios: `ready` (tests fine, adds, reuses nothing), `hostkey` (a new
 * host key first), `missing` (some harnesses missing), `fail` (keys are
 * refused; any password but `wrong` signs in), `signin` (one added that waits
 * for a password, likewise), `progress` (an add that stays on copying), `added`
 * (one computer already added, for Settings → Hosts), `refused` (one added
 * that refused this app), `older` (an older reind is there), `busy` (that
 * older reind is running a turn, so the add stops before restarting it),
 * `locked` (one added whose keys this app cannot read: Remove stops).
 */
import { MOCK_ALLOWED } from "@/lib/client/config";
import {
  type SshAdded,
  type SshComputer,
  type SshForwardState,
  type SshHostReport,
  type SshShell,
  type SshStage,
  setSshShellForTests,
} from "@/lib/platform/sshShell";

let installed = false;

function scenario(): string | null {
  if (!MOCK_ALLOWED || typeof window === "undefined") return null;
  const params = new URLSearchParams(window.location.search);
  return params.get("mock") === "1" ? params.get("ssh") : null;
}

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

function report(missing: string[], older = false): SshHostReport {
  const all = ["claude", "codex", "opencode"];
  return {
    os: "Linux",
    arch: "x86_64",
    target: "x86_64-unknown-linux-musl",
    harnesses_found: all.filter((name) => !missing.includes(name)),
    harnesses_missing: missing,
    reind: older ? [{ path: null, version: "2.6.0" }] : [],
    libc: "glibc 2.39",
    // A headless Linux server without lingering, as most are by default.
    linger: false,
  };
}

const DEMO_COMPUTER: SshComputer = {
  id: "0f1e2d3c4b5a6978",
  target: "dev@buildbox.lan",
  label: "buildbox",
  daemon_key: "ab".repeat(32),
  port: 52011,
  forward: "up",
};

/** Whether the stand-in is the shell in use. */
export function mockSshActive(): boolean {
  return installed;
}

/**
 * The demo's connection to an added computer, which the dev mock never
 * dials: in `refused`, the computer turned down this app's key.
 */
export function mockSshConnection(id: string): { status: string; code: string | null } | undefined {
  if (!installed || id !== DEMO_COMPUTER.id) return undefined;
  if (scenario() === "signin") return { status: "online", code: null };
  if (scenario() !== "refused") return undefined;
  return { status: "offline", code: "unauthorized" };
}

/** Installs the stand-in when the URL asks for it. Idempotent. */
export function installMockSshShell(): void {
  const name = scenario();
  if (installed || !name) return;
  installed = true;
  let trusted = name !== "hostkey";
  const progress = new Set<(event: { target: string; stage: SshStage }) => void>();
  const forwards = new Set<
    (change: { id: string; port: number; forward: SshForwardState }) => void
  >();
  const waiting: SshForwardState = { waiting: { retry_in_ms: 30_000, reason: "auth_needed" } };
  const computers: SshComputer[] =
    name === "added" || name === "refused" || name === "locked"
      ? [DEMO_COMPUTER]
      : name === "signin"
        ? [{ ...DEMO_COMPUTER, forward: waiting }]
        : [];
  const older = name === "older" || name === "busy";
  // The demo's key ledger: what a real shell keeps in its config folder.
  const ledger = new Map<string, string[]>();
  const shell: SshShell = {
    async check(target, password) {
      await wait(500);
      if (name === "fail" && (password === undefined || password === "wrong")) {
        throw {
          kind: "auth_needed",
          detail: `${target}: Permission denied (publickey,password).`,
        };
      }
      if (!trusted) {
        return {
          kind: "host_key",
          token: "demo",
          host: target.split("@").pop() ?? target,
          fingerprints: [
            { key_type: "ED25519", sha256: "SHA256:3vXq9kR1b7mYt0pLw2ZcN8sHfJd4aUeGoV6iKx5QrTE" },
          ],
        };
      }
      return {
        kind: "ready",
        report: report(name === "missing" ? ["codex", "opencode"] : [], older),
      };
    },
    async trustHostKey() {
      await wait(300);
      trusted = true;
    },
    async add(target) {
      const stages: SshStage[] = ["checking", "fetching", "uploading", "starting", "pairing"];
      for (const stage of stages) {
        for (const listener of progress) listener({ target, stage });
        if (name === "progress" && stage === "uploading") await new Promise(() => undefined);
        await wait(450);
        if (name === "busy" && stage === "starting") {
          throw {
            kind: "daemon_busy",
            detail:
              "reind 2.6.0 is running 1 turn(s) on that computer; rein left it as it is. Add the computer again when the turn has finished",
          };
        }
      }
      for (const listener of progress) listener({ target, stage: "forwarding" });
      await wait(450);
      const computer: SshComputer = {
        ...DEMO_COMPUTER,
        target,
        label: target.split("@").pop()?.split(".")[0] ?? target,
      };
      computers.push(computer);
      // A pairing link the page decodes; the demo never dials it.
      const added: SshAdded = { computer, pairing: "", report: report([]) };
      return added;
    },
    async pairAgain() {
      await wait(300);
      return "";
    },
    async computers() {
      return computers;
    },
    async suggestions() {
      return ["buildbox", "gpu-1", "gpu-2", "staging"];
    },
    async reconnect(id, password) {
      const emit = (forward: SshForwardState) => {
        for (const listener of forwards) listener({ id, port: DEMO_COMPUTER.port, forward });
      };
      emit("connecting");
      await wait(600);
      emit(
        password === undefined
          ? waiting
          : password === "wrong"
            ? { waiting: { retry_in_ms: 0, reason: "auth_needed" } }
            : "up",
      );
    },
    async remove(id) {
      const index = computers.findIndex((computer) => computer.id === id);
      if (index >= 0) computers.splice(index, 1);
    },
    async keys(id) {
      if (name === "locked") {
        throw { kind: "keys_unreadable", detail: "The keychain is locked." };
      }
      return [...(ledger.get(id) ?? [])];
    },
    async recordKey(id, key) {
      const keys = ledger.get(id) ?? [];
      if (!keys.includes(key)) ledger.set(id, [...keys, key]);
    },
    async keyRevoked(id, key) {
      ledger.set(
        id,
        (ledger.get(id) ?? []).filter((known) => known !== key),
      );
    },
    async onProgress(listener) {
      progress.add(listener);
      return () => progress.delete(listener);
    },
    async onForward(listener) {
      forwards.add(listener);
      return () => forwards.delete(listener);
    },
  };
  setSshShellForTests(shell);
}
