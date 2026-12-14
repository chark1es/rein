/**
 * The desktop and phone shells' local forwards (ADR-158).
 *
 * A forward is a listener on `127.0.0.1:<free port>` in the shell. Each
 * connection a page makes to it is handed to the view, which carries its
 * bytes through a preview tunnel to the computer that runs the dev server
 * (`features/servers/tunnelForward.ts`). The browser build and the hosted web
 * app have no shell, so they have no bridge.
 *
 * Events arrive through `forward_next`, a long poll answered with raw bytes:
 * per event a kind byte (1 opened, 2 data, 3 eof, 4 closed), the connection
 * id and the payload length as little-endian u32s, then the payload.
 */

import { tauriInternals } from "./tauri";

export type ForwardEvent =
  | { kind: "opened"; conn: number }
  | { kind: "data"; conn: number; bytes: Uint8Array }
  | { kind: "eof"; conn: number }
  | { kind: "closed"; conn: number; message: string | null };

/** What the view needs from a shell to forward a port. */
export interface ForwardBridge {
  listen(): Promise<{ forward: number; port: number }>;
  /** The next events; empty after a quiet wait. Rejects once the forward stopped. */
  next(forward: number): Promise<ForwardEvent[]>;
  write(forward: number, conn: number, bytes: Uint8Array): Promise<void>;
  credit(forward: number, conn: number, total: number): Promise<void>;
  eof(forward: number, conn: number): Promise<void>;
  close(forward: number, conn: number): Promise<void>;
  stop(forward: number): Promise<void>;
}

const KINDS = { 1: "opened", 2: "data", 3: "eof", 4: "closed" } as const;

/** Reads a `forward_next` answer; a malformed tail is dropped. */
export function decodeForwardEvents(input: ArrayBuffer | Uint8Array | number[]): ForwardEvent[] {
  const bytes =
    input instanceof Uint8Array
      ? input
      : Array.isArray(input)
        ? Uint8Array.from(input)
        : new Uint8Array(input);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const events: ForwardEvent[] = [];
  let offset = 0;
  while (offset + 9 <= bytes.length) {
    const kind = KINDS[bytes[offset] as keyof typeof KINDS];
    const conn = view.getUint32(offset + 1, true);
    const length = view.getUint32(offset + 5, true);
    const start = offset + 9;
    if (!kind || start + length > bytes.length) break;
    const payload = bytes.slice(start, start + length);
    offset = start + length;
    switch (kind) {
      case "opened":
        events.push({ kind, conn });
        break;
      case "data":
        events.push({ kind, conn, bytes: payload });
        break;
      case "eof":
        events.push({ kind, conn });
        break;
      case "closed":
        events.push({
          kind,
          conn,
          message: payload.length > 0 ? new TextDecoder().decode(payload) : null,
        });
        break;
    }
  }
  return events;
}

type RawInvoke = <T>(
  command: string,
  args?: Record<string, unknown> | Uint8Array,
  options?: { headers?: Record<string, string> },
) => Promise<T>;

/**
 * Stops the shell's forwards once per page load. Forwards belong to the page
 * that started them: after a reload or an interface update nothing serves
 * the old ones, so they would hold a port and a listener until the app quit.
 * Every listen waits for it, so a new forward is never caught by it.
 */
let reset: Promise<void> | null = null;

export function resetShellForwards(): Promise<void> {
  if (reset) return reset;
  const shell = tauriInternals();
  reset = shell
    ? shell.invoke<void>("forward_stop_all").then(
        () => undefined,
        // A shell older than the forwards has none to stop.
        () => undefined,
      )
    : Promise.resolve();
  return reset;
}

/** Test seam: the next page load. */
export function forgetShellForwardsReset(): void {
  reset = null;
}

/** The shell's forward commands, or null without a shell. */
export function shellForwardBridge(): ForwardBridge | null {
  const shell = tauriInternals();
  if (!shell) return null;
  const invoke = shell.invoke.bind(shell) as unknown as RawInvoke;
  return {
    listen: async () => {
      await resetShellForwards();
      return invoke<{ forward: number; port: number }>("forward_listen");
    },
    next: async (forward) =>
      decodeForwardEvents(
        await invoke<ArrayBuffer | Uint8Array | number[]>("forward_next", { forward }),
      ),
    write: (forward, conn, bytes) =>
      invoke<void>("forward_write", bytes, {
        headers: { "x-forward": String(forward), "x-conn": String(conn) },
      }),
    credit: (forward, conn, total) => invoke<void>("forward_credit", { forward, conn, total }),
    eof: (forward, conn) => invoke<void>("forward_eof", { forward, conn }),
    close: (forward, conn) => invoke<void>("forward_close", { forward, conn }),
    stop: (forward) => invoke<void>("forward_stop", { forward }),
  };
}
