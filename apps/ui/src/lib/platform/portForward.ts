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
 * per event a kind byte (1 opened, 2 data, 3 eof, 4 closed, 5 the listener
 * was lost), the connection id and the payload length as little-endian u32s,
 * then the payload. A shell whose IPC carries only JSON (Android) says `text`
 * when it listens; then bodies go both ways as base64 text rather than arrays
 * of numbers (ADR-205).
 *
 * The desktop shell also makes SOCKS listeners for the browser's tabs of a
 * thread on another computer (ADR-216, `features/browser/socks.ts`). Each of
 * their connections first asks for a loopback port (kind 6, the port as a
 * little-endian u16) and waits for `forward_answer`; the other commands serve
 * them as they serve a forward.
 */

import { tauriInternals } from "./tauri";

export type ForwardEvent =
  | { kind: "opened"; conn: number }
  | { kind: "data"; conn: number; bytes: Uint8Array }
  | { kind: "eof"; conn: number }
  | { kind: "closed"; conn: number; message: string | null }
  /** The shell's listener is gone (the OS reclaimed it): nothing more is accepted. */
  | { kind: "lost"; message: string | null }
  /** A SOCKS connection asks for this loopback port; it waits for an answer. */
  | { kind: "connect"; conn: number; port: number };

/** A forward the shell started. */
export type Listening = {
  forward: number;
  port: number;
  /**
   * Nothing on this device serves `port` on IPv6 either, so `localhost`
   * reaches only the forward there. Older shells leave it out.
   */
  localhost?: boolean;
  /** The shell's IPC carries only JSON; bodies go as base64. */
  text?: boolean;
};

/** What the view needs from a shell to forward a port. */
export interface ForwardBridge {
  /** Listens on `prefer` when nothing here serves it, else on a free port. */
  listen(prefer?: number): Promise<Listening>;
  /** The next events; empty after a quiet wait. Rejects once the forward stopped. */
  next(forward: number): Promise<ForwardEvent[]>;
  write(forward: number, conn: number, bytes: Uint8Array): Promise<void>;
  credit(forward: number, conn: number, total: number): Promise<void>;
  eof(forward: number, conn: number): Promise<void>;
  close(forward: number, conn: number): Promise<void>;
  stop(forward: number): Promise<void>;
}

/** What the desktop shell adds for the browser's SOCKS listeners (ADR-216). */
export interface SocksBridge extends ForwardBridge {
  /** The SOCKS listener named `key`: the same one, on the same port, every time. */
  socks(key: string): Promise<Listening>;
  /** Answers a `connect`: `granted` once its tunnel is open; otherwise it ends. */
  answer(forward: number, conn: number, granted: boolean): Promise<void>;
}

const KINDS = {
  1: "opened",
  2: "data",
  3: "eof",
  4: "closed",
  5: "lost",
  6: "connect",
} as const;

/** Standard base64 of `bytes`, in pieces small enough for `fromCharCode`. */
export function toBase64(bytes: Uint8Array): string {
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
  }
  return btoa(binary);
}

/** The bytes of standard base64 text. */
export function fromBase64(text: string): Uint8Array {
  const binary = atob(text);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

/** Reads a `forward_next` answer; a malformed tail is dropped. */
export function decodeForwardEvents(
  input: ArrayBuffer | Uint8Array | number[] | string,
): ForwardEvent[] {
  const bytes =
    typeof input === "string"
      ? fromBase64(input)
      : input instanceof Uint8Array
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
      case "lost":
        events.push({
          kind,
          message: payload.length > 0 ? new TextDecoder().decode(payload) : null,
        });
        break;
      case "connect":
        if (payload.length === 2) events.push({ kind, conn, port: payload[0]! | (payload[1]! << 8) });
        break;
    }
  }
  return events;
}

type RawInvoke = <T>(
  command: string,
  args?: Record<string, unknown> | Uint8Array | string,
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
  return shellBridge();
}

/**
 * The shell's forward commands with its SOCKS listeners, or null without a
 * shell. Only the desktop shell has them; the browser asks for them only
 * when its tabs can use them (the browser's capability `socks`).
 */
export function shellSocksBridge(): SocksBridge | null {
  return shellBridge();
}

function shellBridge(): SocksBridge | null {
  const shell = tauriInternals();
  if (!shell) return null;
  const invoke = shell.invoke.bind(shell) as unknown as RawInvoke;
  /** Forwards whose shell carries only JSON. */
  const text = new Set<number>();
  return {
    socks: async (key) => {
      await resetShellForwards();
      const listening = await invoke<Listening>("forward_socks", { key });
      if (listening.text) text.add(listening.forward);
      return listening;
    },
    answer: (forward, conn, granted) => invoke<void>("forward_answer", { forward, conn, granted }),
    listen: async (prefer) => {
      await resetShellForwards();
      // An older shell ignores `prefer` and listens on a free port.
      const listening = await invoke<Listening>("forward_listen", { prefer: prefer ?? null });
      if (listening.text) text.add(listening.forward);
      return listening;
    },
    next: async (forward) =>
      decodeForwardEvents(
        await invoke<ArrayBuffer | Uint8Array | number[] | string>(
          "forward_next",
          text.has(forward) ? { forward, text: true } : { forward },
        ),
      ),
    write: (forward, conn, bytes) =>
      invoke<void>("forward_write", text.has(forward) ? toBase64(bytes) : bytes, {
        headers: { "x-forward": String(forward), "x-conn": String(conn) },
      }),
    credit: (forward, conn, total) => invoke<void>("forward_credit", { forward, conn, total }),
    eof: (forward, conn) => invoke<void>("forward_eof", { forward, conn }),
    close: (forward, conn) => invoke<void>("forward_close", { forward, conn }),
    stop: (forward) => {
      text.delete(forward);
      return invoke<void>("forward_stop", { forward });
    },
  };
}
