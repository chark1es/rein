// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createLocalClient, isLoopbackConnector, readBootConfig } from "./config";
import { WS_OPEN_TIMEOUT_MS } from "./ws";

const sockets: Socket[] = [];
class Socket {
  static OPEN = 1;
  readyState = 0;
  onclose?: (event: Partial<CloseEvent>) => void;
  close = vi.fn();
  constructor(
    readonly url: string,
    readonly protocols: string[],
  ) {
    sockets.push(this);
  }
}

const invoke = vi.fn();
/** Where the page was told the daemon is when it loaded. */
const booted = { token: "tok_boot", daemonUrl: "ws://127.0.0.1:47800/ws" };

beforeEach(() => {
  sockets.length = 0;
  invoke.mockReset();
  vi.useFakeTimers();
  vi.stubGlobal("WebSocket", Socket);
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke, transformCallback: () => 1 });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("the desktop's connection to its own daemon (ADR-261)", () => {
  it("dials the address the shell verified, each time anew", async () => {
    invoke
      .mockResolvedValueOnce({ wsUrl: "ws://127.0.0.1:47900/ws", token: "tok_own" })
      .mockResolvedValueOnce({ wsUrl: "ws://127.0.0.1:47800/ws", token: "tok_own" });
    const client = createLocalClient({ ...readBootConfig(), ...booted });
    expect(isLoopbackConnector(client)).toBe(true);
    client.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(invoke).toHaveBeenCalledWith("local_connect_endpoint");
    expect(sockets.map((socket) => socket.url)).toEqual(["ws://127.0.0.1:47900/ws"]);
    expect(sockets[0]?.protocols).toEqual(["rein.v1", "bearer", "tok_own"]);

    sockets[0]?.onclose?.({ code: 1006, reason: "", wasClean: false });
    await vi.advanceTimersByTimeAsync(2_000);
    expect(sockets[1]?.url).toBe("ws://127.0.0.1:47800/ws");
    client.stop();
  });

  it("opens nothing while no daemon of this user runs, and tries again", async () => {
    invoke.mockRejectedValue("rein's daemon is not running on this computer");
    const client = createLocalClient({ ...readBootConfig(), ...booted });
    client.start();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(sockets).toHaveLength(0);
    expect(invoke.mock.calls.length).toBeGreaterThan(1);
    client.stop();
  });

  it("gives up on a socket that never opens, and dials again", async () => {
    invoke.mockResolvedValue({ wsUrl: "ws://127.0.0.1:47800/ws", token: "tok_own" });
    const client = createLocalClient({ ...readBootConfig(), ...booted });
    client.start();
    await vi.advanceTimersByTimeAsync(WS_OPEN_TIMEOUT_MS - 1);
    expect(sockets).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(200);
    expect(sockets[0]?.close).toHaveBeenCalled();
    expect(sockets).toHaveLength(2);
    client.stop();
  });

  it("never sends the token off this computer's loopback", async () => {
    invoke.mockResolvedValue({ wsUrl: "ws://192.168.1.5:47800/ws", token: "tok_own" });
    const client = createLocalClient({ ...readBootConfig(), ...booted });
    client.start();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(sockets).toHaveLength(0);
    client.stop();
  });

  it("opens nothing when it is stopped while the shell looks", async () => {
    let answer: (value: unknown) => void = () => undefined;
    invoke.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve;
      }),
    );
    const client = createLocalClient({ ...readBootConfig(), ...booted });
    client.start();
    client.stop();
    answer({ wsUrl: "ws://127.0.0.1:47800/ws", token: "tok_own" });
    await vi.advanceTimersByTimeAsync(0);
    expect(sockets).toHaveLength(0);
  });
});
