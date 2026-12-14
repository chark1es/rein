/**
 * One device's live screen (ADR-153).
 *
 * The client asks its computer to watch a device; the daemon answers with a
 * stream id and sends JPEG stills as `device_frame` binary frames on it. The
 * view says when it has drawn a still (`drew`), and the daemon sends the
 * next only then, so a slow link or a hidden window drops stills instead of
 * queueing them. Unmounting unwatches; a dropped connection watches again
 * once it is back (requests wait for the next handshake).
 */

import { useCallback, useEffect, useRef, useState } from "react";
import type { DeviceStreamEnd, ProtoError, ResponseBody } from "@/gen";
import { BinaryKind, decodeBinaryFrame, encodeBinaryFrame } from "@/lib/client/binary";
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

const IDLE: DeviceStream = { status: "idle", url: null, seq: 0, ended: null, error: null };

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

/**
 * Watches `deviceId` on `client`'s computer while it is set. `drew(seq)` is
 * called by the view once a still is on screen. `restart` watches again after
 * an end or an error.
 */
export function useDeviceStream(
  client: ReinClient,
  deviceId: string | null,
): DeviceStream & { drew: (seq: number) => void; restart: () => void } {
  const [stream, setStream] = useState<DeviceStream>(IDLE);
  const [attempt, setAttempt] = useState(0);
  const streamIdRef = useRef<number | null>(null);
  /** Object URLs made for this watch; all but the newest are released once it draws. */
  const urlsRef = useRef<string[]>([]);

  useEffect(() => {
    // `attempt` is read so Watch again starts a new watch.
    void attempt;
    if (!deviceId) {
      setStream(IDLE);
      return;
    }
    let active = true;
    let streamId: number | null = null;
    streamIdRef.current = null;
    setStream({ ...IDLE, status: "connecting" });

    const release = () => {
      for (const url of urlsRef.current) URL.revokeObjectURL(url);
      urlsRef.current = [];
    };

    const watch = async () => {
      try {
        const answer = (await client.request({
          type: "devices",
          request: { type: "watch", device_id: deviceId },
        })) as ResponseBody;
        if (answer.type !== "device_watch") return;
        if (!active) {
          void client
            .request({
              type: "devices",
              request: { type: "unwatch", stream_id: answer.stream_id },
            })
            .catch(() => undefined);
          return;
        }
        streamId = answer.stream_id;
        streamIdRef.current = streamId;
      } catch (error) {
        if (active) setStream({ ...IDLE, status: "error", error: toProtoError(error) });
      }
    };

    const offBinary = client.onBinary((data) => {
      if (streamId === null) return;
      const frame = decodeBinaryFrame(data);
      if (!frame || frame.kind !== BinaryKind.DeviceFrame || frame.streamId !== streamId) return;
      const payload = new Uint8Array(frame.payload);
      const url = URL.createObjectURL(new Blob([payload], { type: "image/jpeg" }));
      urlsRef.current.push(url);
      setStream({ status: "live", url, seq: frame.seq, ended: null, error: null });
    });
    const offEnded = client.onDeviceStreamEnded(({ streamId: ended, reason }) => {
      if (ended !== streamId) return;
      streamId = null;
      streamIdRef.current = null;
      setStream((current) => ({ ...current, status: "ended", ended: reason }));
    });
    // The connection that held the watch is gone: watch again on the next.
    const offSession = client.onSessionEnd(() => {
      if (!active || streamId === null) return;
      streamId = null;
      streamIdRef.current = null;
      setStream((current) => ({ ...current, status: "connecting" }));
      void watch();
    });

    void watch();
    return () => {
      active = false;
      offBinary();
      offEnded();
      offSession();
      if (streamId !== null) {
        void client
          .request({ type: "devices", request: { type: "unwatch", stream_id: streamId } })
          .catch(() => undefined);
      }
      streamIdRef.current = null;
      release();
    };
  }, [client, deviceId, attempt]);

  const drew = useCallback(
    (seq: number) => {
      const streamId = streamIdRef.current;
      // Release every still older than the one on screen.
      const urls = urlsRef.current;
      if (urls.length > 1) {
        for (const url of urls.slice(0, -1)) URL.revokeObjectURL(url);
        urlsRef.current = urls.slice(-1);
      }
      if (streamId !== null) ackStill(client, streamId, seq);
    },
    [client],
  );
  const restart = useCallback(() => setAttempt((value) => value + 1), []);
  return { ...stream, drew, restart };
}
