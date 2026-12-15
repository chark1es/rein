/**
 * One device's live screen (ADR-153).
 *
 * The client asks its computer to watch a device; the daemon answers with a
 * stream id and sends JPEG stills as `device_frame` binary frames on it. The
 * view says when it has drawn a still (`drew`), and the daemon sends the
 * next only then, so a slow link drops stills instead of queueing them.
 *
 * A watch lives on one connection. When that connection ends, the watch is
 * gone with it, and the next handshake watches again, once: also when the
 * connection ended while the watch was still being set up. A still that
 * arrives before the watch's answer names its stream is held until it does.
 * While the page is hidden nothing is watched at all, and no watch is asked
 * for while the caller's gate is shut: an emulator whose identity is not
 * confirmed may be another AVD on a reused serial (ADR-153).
 */

import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { DeviceStreamEnd, ProtoError, ResponseBody } from "@/gen";
import {
  type BinaryFrame,
  BinaryKind,
  decodeBinaryFrame,
  encodeBinaryFrame,
} from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";

export type DeviceStream = {
  status: "idle" | "connecting" | "live" | "ended" | "error";
  /** An object URL for the newest still. */
  url: string | null;
  /** The still `url` shows. */
  seq: number;
  ended: DeviceStreamEnd | null;
  error: ProtoError | null;
};

export const IDLE_STREAM: DeviceStream = {
  status: "idle",
  url: null,
  seq: 0,
  ended: null,
  error: null,
};

/** Tells the daemon the client drew stills up to `seq` on `streamId`. */
export function ackStill(client: ReinClient, streamId: number, seq: number): void {
  try {
    client.sendBinary(
      encodeBinaryFrame({
        kind: BinaryKind.DeviceFrame,
        streamId,
        seq,
        payload: new Uint8Array(0),
      }),
    );
  } catch {
    // Not connected: the watch starts again with the connection.
  }
}

export type DeviceWatch = {
  /** The view drew still `seq`. */
  drew: (seq: number) => void;
  /** The gate opened: ask for the watch it held back. */
  resume: () => void;
  /** Stops watching and releases every still. */
  stop: () => void;
};

type WatchClient = Pick<
  ReinClient,
  "request" | "onBinary" | "onDeviceStreamEnded" | "onSessionEnd" | "onReady" | "sendBinary"
>;

/**
 * Watches `deviceId` on `client`'s computer until stopped, telling
 * `onChange` each new state. Each watch request first asks `canWatch`; a
 * refused one waits for `resume`.
 */
export function watchDevice(
  client: WatchClient,
  deviceId: string,
  onChange: (stream: DeviceStream) => void,
  canWatch: () => boolean = () => true,
): DeviceWatch {
  let active = true;
  let state: DeviceStream = { ...IDLE_STREAM, status: "connecting" };
  /** The stream this connection's watch answered with. */
  let streamId: number | null = null;
  /** Counts connections: an answer or error from an earlier one is stale. */
  let session = 0;
  /** A watch request is on its way. */
  let asking = false;
  /** The connection ended: watch again at the next handshake. */
  let rewatch = false;
  /** Between a connection's end and the next handshake. */
  let down = false;
  /** A watch was due but the gate was shut. */
  let blocked = false;
  /** The newest still for a stream no answer has named yet. */
  let held: BinaryFrame | null = null;
  /** Object URLs made for this watch; all but the newest are released once it draws. */
  let urls: string[] = [];

  const set = (next: DeviceStream) => {
    state = next;
    if (active) onChange(next);
  };

  const show = (frame: BinaryFrame) => {
    const url = URL.createObjectURL(
      new Blob([new Uint8Array(frame.payload)], { type: "image/jpeg" }),
    );
    urls.push(url);
    set({ status: "live", url, seq: frame.seq, ended: null, error: null });
  };

  const unwatch = (id: number) => {
    void client
      .request({ type: "devices", request: { type: "unwatch", stream_id: id } })
      .catch(() => undefined);
  };

  const watch = async () => {
    if (asking || !active) return;
    rewatch = false;
    if (!canWatch()) {
      blocked = true;
      return;
    }
    blocked = false;
    asking = true;
    const mine = session;
    try {
      const answer = (await client.request({
        type: "devices",
        request: { type: "watch", device_id: deviceId },
      })) as ResponseBody;
      if (answer.type !== "device_watch") return;
      if (mine !== session) return;
      if (!active) {
        unwatch(answer.stream_id);
        return;
      }
      streamId = answer.stream_id;
      const early = held;
      held = null;
      if (early && early.streamId === streamId) show(early);
    } catch (error) {
      // The connection ended under the request: the next one watches again.
      if (mine !== session || !active) return;
      set({ ...IDLE_STREAM, status: "error", error: toProtoError(error) });
    } finally {
      asking = false;
      // It ended after the request left and the next one is already up.
      if (rewatch && active && !down) void watch();
    }
  };

  const offBinary = client.onBinary((data) => {
    const frame = decodeBinaryFrame(data);
    if (!frame || frame.kind !== BinaryKind.DeviceFrame) return;
    if (streamId === null) {
      // Perhaps this watch's first still, ahead of the answer naming it.
      if (asking) held = frame;
      return;
    }
    if (frame.streamId === streamId) show(frame);
  });
  const offEnded = client.onDeviceStreamEnded(({ streamId: ended, reason }) => {
    if (streamId === null || ended !== streamId) return;
    streamId = null;
    set({ ...state, status: "ended", ended: reason });
  });
  const offSession = client.onSessionEnd(() => {
    session += 1;
    down = true;
    held = null;
    const watching = streamId !== null || asking;
    streamId = null;
    if (!watching || state.status === "ended" || state.status === "error") return;
    rewatch = true;
    set({ ...state, status: "connecting" });
  });
  const offReady = client.onReady(() => {
    down = false;
    if (rewatch && !asking) void watch();
  });

  void watch();

  return {
    drew(seq) {
      // Release every still older than the one on screen.
      if (urls.length > 1) {
        for (const url of urls.slice(0, -1)) URL.revokeObjectURL(url);
        urls = urls.slice(-1);
      }
      if (streamId !== null) ackStill(client as ReinClient, streamId, seq);
    },
    resume() {
      if (active && blocked && !down && !asking) void watch();
    },
    stop() {
      if (!active) return;
      active = false;
      offBinary();
      offEnded();
      offSession();
      offReady();
      if (streamId !== null) unwatch(streamId);
      streamId = null;
      for (const url of urls) URL.revokeObjectURL(url);
      urls = [];
    },
  };
}

function subscribeVisibility(listener: () => void): () => void {
  if (typeof document === "undefined") return () => undefined;
  document.addEventListener("visibilitychange", listener);
  return () => document.removeEventListener("visibilitychange", listener);
}

/** Whether the page can be seen. */
export function usePageVisible(): boolean {
  return useSyncExternalStore(
    subscribeVisibility,
    () => typeof document === "undefined" || document.visibilityState !== "hidden",
    () => true,
  );
}

/**
 * Watches `deviceId` on `client`'s computer while it is set and the page is
 * visible. `drew(seq)` is called by the view once a still is on screen.
 * `restart` watches again after an end or an error.
 *
 * While `allowed` is false, or `allowedNow()` (read at the moment of each
 * request, ahead of any re-render) says no, no watch is asked for; the last
 * still stays and the watch is asked for once both allow it.
 */
export function useDeviceStream(
  client: ReinClient,
  deviceId: string | null,
  allowed = true,
  allowedNow: () => boolean = () => true,
): DeviceStream & { drew: (seq: number) => void; restart: () => void } {
  const [stream, setStream] = useState<DeviceStream>(IDLE_STREAM);
  const [attempt, setAttempt] = useState(0);
  const visible = usePageVisible();
  const watchRef = useRef<DeviceWatch | null>(null);
  const gate = useRef({ allowed, allowedNow });
  gate.current = { allowed, allowedNow };

  useEffect(() => {
    // `attempt` is read so Watch again starts a new watch.
    void attempt;
    if (!deviceId || !visible) {
      setStream(IDLE_STREAM);
      return;
    }
    setStream({ ...IDLE_STREAM, status: "connecting" });
    const watching = watchDevice(
      client,
      deviceId,
      setStream,
      () => gate.current.allowed && gate.current.allowedNow(),
    );
    watchRef.current = watching;
    return () => {
      watching.stop();
      if (watchRef.current === watching) watchRef.current = null;
    };
  }, [client, deviceId, visible, attempt]);

  // The gate opened after this render: ask for the watch it held back.
  useEffect(() => {
    if (allowed) watchRef.current?.resume();
  }, [allowed]);

  const drew = useCallback((seq: number) => watchRef.current?.drew(seq), []);
  const restart = useCallback(() => setAttempt((value) => value + 1), []);
  return { ...stream, drew, restart };
}
