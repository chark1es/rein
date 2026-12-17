// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { createLocalClient, readBootConfig } from "@/lib/client/config";
import { setWslShellForTests, type WslShell } from "@/lib/platform/wslShell";
import { createWslClient, resetWslClientsForTests, syncWslDistroEndpoints } from "./wslClient";
import { refreshWslState, resetWslStoreForTests } from "./wslStore";

afterEach(() => {
  resetWslClientsForTests();
  resetWslStoreForTests();
  setWslShellForTests(null);
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("WSL per-connection verification", () => {
  it.each(["primary", "secondary"])(
    "replaces the %s socket and refuses a swapped listener on redial",
    async (kind) => {
      vi.useFakeTimers();
      const sockets: Socket[] = [];
      class Socket {
        static OPEN = 1;
        readyState = 0;
        onclose?: (e: Partial<CloseEvent>) => void;
        close = vi.fn();
        constructor(
          readonly url: string,
          readonly protocols: string[],
        ) {
          sockets.push(this);
        }
      }
      vi.stubGlobal("WebSocket", Socket);
      const distro = "Ubuntu";
      const handle = "opaque";
      const entry = {
        name: distro,
        verified: true,
        state: "running",
        port: 47801,
        wsUrl: "ws://127.0.0.1:47801/ws",
        token: handle,
        journalId: "jrn_a",
      };
      const connectEndpoint = vi
        .fn()
        .mockResolvedValueOnce({
          distro,
          wsUrl: "ws://127.0.0.1:49010/ws",
          token: "once",
          journalId: "jrn_a",
        })
        .mockResolvedValueOnce({
          distro,
          wsUrl: "ws://127.0.0.1:49011/ws",
          token: "next",
          journalId: "jrn_a",
        })
        .mockRejectedValue(new Error("identity changed"));
      setWslShellForTests({
        connectEndpoint,
        state: async () => ({ available: true, distros: [entry] }),
      } as unknown as WslShell);
      await refreshWslState();
      const client =
        kind === "primary"
          ? createLocalClient({
              ...readBootConfig(),
              daemonUrl: entry.wsUrl,
              token: handle,
              wslPrimary: distro,
              localSecure: false,
              mock: false,
            })
          : createWslClient(entry.wsUrl, handle);
      try {
        client.start();
        await vi.advanceTimersByTimeAsync(0);
        expect(sockets[0]?.protocols).toEqual(["rein.v1", "bearer", "once"]);
        entry.port++;
        entry.wsUrl = "ws://127.0.0.1:47802/ws";
        await refreshWslState();
        expect(sockets[0]?.close).toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1000);
        expect(sockets[1]?.url).toBe("ws://127.0.0.1:49011/ws");
        sockets[1]?.onclose?.({ code: 1006, reason: "", wasClean: false });
        await vi.advanceTimersByTimeAsync(3000);
        expect(connectEndpoint.mock.calls.length).toBeGreaterThan(2);
        expect(sockets).toHaveLength(2);
      } finally {
        client.stop();
      }
    },
  );

  it("fails closed when the shell is missing", async () => {
    const dial = vi.fn();
    vi.stubGlobal("WebSocket", dial);
    syncWslDistroEndpoints([{ name: "Ubuntu", token: "opaque" }]);
    const client = createWslClient("ws://127.0.0.1:47801/ws", "opaque");
    client.start();
    await Promise.resolve();
    client.stop();
    expect(dial).not.toHaveBeenCalled();
  });
});
