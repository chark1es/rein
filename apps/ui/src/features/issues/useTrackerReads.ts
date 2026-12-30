import { useCallback, useEffect, useRef, useState } from "react";
import { useLatest } from "@/hooks/use-latest";
import type { ReinClient } from "@/lib/client/client";
import type { ConnectionStatus } from "@/lib/client/types";
import { getClient } from "@/lib/store/appStore";

export type TrackerReads = {
  /**
   * Which read of the trackers this is: 0 before the first, one more each time
   * everything has to be read again.
   */
  session: number;
  /**
   * The daemon connection the rows were read on ended, and the next one has
   * not started a read yet.
   */
  lost: boolean;
  /**
   * Whether a read that just failed was cut off by the connection rather than
   * refused: what is on screen then stays, and everything is read again when
   * the connection is back.
   */
  interrupted: () => boolean;
};

/**
 * Counts the sessions that began while a read stood `failed`, so an issue whose
 * read was cut off is asked for again. One that was read is left alone: its
 * fields may hold edits.
 */
export function useReadAgain(session: number, failed: boolean): number {
  const [reads, setReads] = useState({ session, again: 0 });
  if (reads.session !== session) {
    setReads({ session, again: failed ? reads.again + 1 : reads.again });
  }
  return reads.again;
}

/**
 * Says when the Issues page reads its trackers.
 *
 * Once when the computer is first online (or known to be offline, so the page
 * can say why it is empty), and again after each full reconnect. A drop the
 * transport resumes keeps its daemon session, so it reads nothing, unless it
 * cut a read off. `keepsRows` is whether the page has rows to keep meanwhile.
 *
 * It is for one client: the Issues page mounts afresh when the client is
 * replaced. One that stays mounted names the `client` in use instead, and reads
 * again for the next one.
 */
export function useTrackerReads(
  status: ConnectionStatus,
  keepsRows: boolean,
  client?: ReinClient,
): TrackerReads {
  const [session, setSession] = useState(0);
  const [lost, setLost] = useState(false);
  const keeps = useLatest(keepsRows);
  const link = useRef({
    status,
    /** The best connection a read has started on. */
    tried: null as "offline" | "online" | null,
    /** The daemon session ended after the last read started. */
    ended: false,
    /** The link was down at some point after the last read started. */
    left: false,
    /** The connection cut the last read off. */
    missed: false,
  });

  const begin = useCallback((tried: "offline" | "online") => {
    Object.assign(link.current, { tried, ended: false, left: false, missed: false });
    setLost(false);
    setSession((value) => value + 1);
  }, []);

  useEffect(() => {
    const at = link.current;
    at.status = status;
    if (status === "connecting" || status === "degraded") {
      at.left = true;
    } else if (status === "offline") {
      at.left = true;
      // With nothing on screen, a read that fails says what is wrong.
      if (at.tried === null || (at.missed && !keeps.current)) begin("offline");
    } else if (at.tried !== "online" || at.missed) {
      begin("online");
    }
  }, [status, begin]);

  useEffect(() => {
    const from = client ?? getClient();
    const stopEnd = from.onSessionEnd(() => {
      link.current.ended = true;
      setLost(true);
    });
    // The client publishes online before notifying ready listeners. If the
    // status already started a read, only a later drop warrants another.
    const stopReady = from.onReady(() => {
      const at = link.current;
      if (at.tried !== "online" || at.ended || at.left) begin("online");
    });
    return () => {
      stopEnd();
      stopReady();
    };
  }, [begin, client]);

  const interrupted = useCallback(() => {
    const at = link.current;
    const down =
      at.status === "offline"
        ? keeps.current
        : at.ended || at.status === "connecting" || at.status === "degraded";
    if (down) at.missed = true;
    return down;
  }, []);

  return { session, lost, interrupted };
}
