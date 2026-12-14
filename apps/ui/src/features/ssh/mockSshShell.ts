/**
 * A stand-in desktop shell for the Add over SSH page in the dev mock
 * (`?mock=1&ssh=<scenario>`), so the flow can be seen and screenshotted
 * without a desktop build or a real host. `MOCK_ALLOWED` is a build-time
 * constant: a release bundle never installs it.
 *
 * Scenarios: `ready` (tests fine, adds, reuses nothing), `hostkey` (a new
 * host key first), `missing` (some harnesses missing), `fail` (signing in
 * needs a password), `progress` (an add that stays on copying), `added`
 * (one computer already added, for Settings → Hosts).
 */
import { MOCK_ALLOWED } from "@/lib/client/config";
import {
  type SshAdded,
  type SshComputer,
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

function report(missing: string[]): SshHostReport {
  const all = ["claude", "codex", "opencode"];
  return {
    os: "Linux",
    arch: "x86_64",
    target: "x86_64-unknown-linux-musl",
    harnesses_found: all.filter((name) => !missing.includes(name)),
    harnesses_missing: missing,
    reind: [],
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

/** Installs the stand-in when the URL asks for it. Idempotent. */
export function installMockSshShell(): void {
  const name = scenario();
  if (installed || !name) return;
  installed = true;
  let trusted = name !== "hostkey";
  const progress = new Set<(event: { target: string; stage: SshStage }) => void>();
  const computers: SshComputer[] = name === "added" ? [DEMO_COMPUTER] : [];
  const shell: SshShell = {
    async check(target) {
      await wait(500);
      if (name === "fail") {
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
      return { kind: "ready", report: report(name === "missing" ? ["codex", "opencode"] : []) };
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
    async reconnect() {},
    async remove(id) {
      const index = computers.findIndex((computer) => computer.id === id);
      if (index >= 0) computers.splice(index, 1);
    },
    async onProgress(listener) {
      progress.add(listener);
      return () => progress.delete(listener);
    },
    async onForward() {
      return () => undefined;
    },
  };
  setSshShellForTests(shell);
}
