import { beforeEach, describe, expect, it, vi } from "vitest";

const captured = vi.hoisted(() => ({ dial: null as null | ((context: unknown) => unknown) }));

vi.mock("@/lib/client/client", () => ({
  ReinClient: class {
    constructor(options: { transportFactory: (context: unknown) => unknown }) {
      captured.dial = options.transportFactory;
    }
  },
}));
vi.mock("@/lib/client/secure", () => ({
  createSecureTransportFactory: () => () => "transport",
  remoteSessionKey: (key: string) => key,
}));
const computer = vi.hoisted(() => ({ forward: "up" as unknown }));
vi.mock("./sshComputers", () => ({
  sshComputer: () => ({ id: "box", port: 1, daemon_key: "", forward: computer.forward }),
}));

import { type SshShell, setSshShellForTests } from "@/lib/platform/sshShell";
import { createSshClient } from "./sshClient";

const reconnect = vi.fn(async () => undefined);

beforeEach(() => {
  reconnect.mockClear();
  setSshShellForTests({ reconnect } as unknown as SshShell);
});

describe("dialing a waiting forward", () => {
  it("skips network back-off but leaves key retries and password prompts to the shell", () => {
    createSshClient("box");
    computer.forward = { waiting: { retry_in_ms: 9_000, reason: "unreachable" } };
    captured.dial?.({});
    expect(reconnect).toHaveBeenCalledExactlyOnceWith("box");
    computer.forward = { waiting: { retry_in_ms: 9_000, reason: "auth_needed" } };
    captured.dial?.({});
    expect(reconnect).toHaveBeenCalledOnce();
    computer.forward = { waiting: { retry_in_ms: 0, reason: "auth_needed" } };
    captured.dial?.({});
    expect(reconnect).toHaveBeenCalledOnce();
  });
});
