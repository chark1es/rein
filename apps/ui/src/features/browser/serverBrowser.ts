/**
 * The computer's own browser (ADR-280): a Chromium the daemon hosts, for when
 * no desktop app shows one. This reads what it has and watches its tabs.
 *
 * The daemon only says that something changed, and the view reads it again.
 * A tab's stills come like a device's (ADR-153): the next one is sent once
 * this one is drawn, so a slow link skips to the newest.
 */

import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";

import type {
  ProtoError,
  ServerBrowserRequest,
  ServerBrowserStreamEnd,
  ServerBrowserTab,
  ServerBrowserView,
} from "@/gen";
import {
  type BinaryFrame,
  BinaryKind,
  decodeBinaryFrame,
  encodeBinaryFrame,
} from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient, onClientChange } from "@/lib/store/appStore";

type Client = Pick<
  ReinClient,
  | "serverBrowser"
  | "request"
  | "onReady"
  | "onSessionEnd"
  | "onServerBrowserChanged"
  | "onServerBrowserStreamEnded"
  | "onBinary"
  | "sendBinary"
>;

/** The client of the computer in front. */
function useFrontClient(): ReinClient {
  return useSyncExternalStore(onClientChange, getClient, getClient);
}

/** Asks the computer's browser for something; its new state, if that is the answer. */
async function ask(
  client: Client,
  request: ServerBrowserRequest,
): Promise<ServerBrowserView | null> {
  const answer = await client.request({ type: "server_browser", request });
  return answer.type === "server_browser" ? answer.view : null;
}

/**
 * Follows what the browser has until stopped. `onView` hears null while this
 * is not known, which an older computer's stays.
 */
export function followServerBrowser(
  client: Client,
  onView: (view: ServerBrowserView | null) => void,
): { read: () => Promise<void>; stop: () => void } {
  let live = true;
  /** Counts connections: an answer from an earlier one is stale. */
  let session = 0;
  let reading: Promise<void> | null = null;
  let again = false;
  const once = async () => {
    const mine = session;
    const view = await ask(client, { type: "view" }).catch(() => undefined);
    if (live && mine === session && view !== undefined) onView(view);
  };
  const read = (): Promise<void> => {
    if (!client.serverBrowser) return Promise.resolve();
    if (reading) {
      // What changed since the read under way began needs one more.
      again = true;
      return reading;
    }
    reading = (async () => {
      do {
        again = false;
        await once();
      } while (again && live);
      reading = null;
    })();
    return reading;
  };
  const offs = [
    client.onReady(() => void read()),
    client.onServerBrowserChanged(() => void read()),
    client.onSessionEnd(() => {
      session += 1;
    }),
  ];
  void read();
  return {
    read,
    stop: () => {
      live = false;
      for (const off of offs) off();
    },
  };
}

export type ServerBrowser = {
  /** Null until it is known, and on a computer that has no such thing. */
  view: ServerBrowserView | null;
  /** Asks for a change; resolves to whether it was made. */
  act: (request: ServerBrowserRequest) => Promise<boolean>;
  /** Opens the person's tab and resolves to it. */
  open: (request: {
    thread_id: ServerBrowserTab["thread_id"];
    url?: string;
    profile?: string;
  }) => Promise<ServerBrowserTab | null>;
  error: ProtoError | null;
  clearError: () => void;
};

/** The browser of the computer in front. */
export function useServerBrowser(): ServerBrowser {
  const client = useFrontClient();
  const [view, setView] = useState<ServerBrowserView | null>(null);
  const [error, setError] = useState<ProtoError | null>(null);
  const reader = useRef<ReturnType<typeof followServerBrowser> | null>(null);
  useEffect(() => {
    setView(null);
    setError(null);
    const following = followServerBrowser(client, setView);
    reader.current = following;
    return () => {
      following.stop();
      reader.current = null;
    };
  }, [client]);
  const act = useCallback(
    async (request: ServerBrowserRequest) => {
      try {
        await ask(client, request);
        setError(null);
        return true;
      } catch (caught) {
        setError(toProtoError(caught));
        return false;
      } finally {
        // An input changes nothing here; the rest shows at once.
        if (request.type !== "input") void reader.current?.read();
      }
    },
    [client],
  );
  const open = useCallback<ServerBrowser["open"]>(
    async (request) => {
      try {
        const answer = await client.request({
          type: "server_browser",
          request: { type: "open", ...request },
        });
        setError(null);
        await reader.current?.read();
        return answer.type === "server_browser_tab" ? answer.tab : null;
      } catch (caught) {
        setError(toProtoError(caught));
        return null;
      }
    },
    [client],
  );
  const clearError = useCallback(() => setError(null), []);
  return { view, act, open, error, clearError };
}

export type TabStream = {
  status: "connecting" | "live" | "ended" | "error";
  /** An object URL for the newest still. */
  url: string | null;
  /** The still `url` shows. */
  seq: number;
  ended: ServerBrowserStreamEnd | null;
  error: ProtoError | null;
};

const CONNECTING: TabStream = {
  status: "connecting",
  url: null,
  seq: 0,
  ended: null,
  error: null,
};

/** Watches a tab until stopped, on every connection anew. */
export function watchServerTab(
  client: Client,
  tab: string,
  onChange: (stream: TabStream) => void,
): { drew: (seq: number) => void; stop: () => void } {
  let live = true;
  let state = CONNECTING;
  let session = 0;
  let streamId: number | null = null;
  let asking = false;
  /** A still that came before the answer naming its stream. */
  let early: BinaryFrame | null = null;
  let urls: string[] = [];
  const set = (next: TabStream) => {
    state = next;
    if (live) onChange(next);
  };
  const show = (frame: BinaryFrame) => {
    const url = URL.createObjectURL(
      new Blob([new Uint8Array(frame.payload)], { type: "image/jpeg" }),
    );
    urls.push(url);
    set({ status: "live", url, seq: frame.seq, ended: null, error: null });
  };
  const unwatch = (id: number) =>
    void ask(client, { type: "unwatch", stream_id: id }).catch(() => undefined);
  const watch = async () => {
    const mine = session;
    asking = true;
    try {
      const answer = await client.request({
        type: "server_browser",
        request: { type: "watch", tab },
      });
      if (answer.type !== "server_browser_watch" || mine !== session) return;
      if (!live) {
        unwatch(answer.stream_id);
        return;
      }
      streamId = answer.stream_id;
      if (early?.streamId === streamId) show(early);
    } catch (caught) {
      if (live && mine === session) {
        set({ ...state, status: "error", error: toProtoError(caught) });
      }
    } finally {
      if (mine === session) {
        asking = false;
        early = null;
      }
    }
  };
  const offs = [
    client.onBinary((data) => {
      const frame = decodeBinaryFrame(data);
      if (frame?.kind !== BinaryKind.BrowserFrame) return;
      if (frame.streamId === streamId) show(frame);
      else if (streamId === null && asking) early = frame;
    }),
    client.onServerBrowserStreamEnded(({ streamId: ended, reason }) => {
      if (ended !== streamId) return;
      streamId = null;
      set({ ...state, status: "ended", ended: reason });
    }),
    client.onSessionEnd(() => {
      session += 1;
      streamId = null;
      asking = false;
      early = null;
      if (state.status === "live") set({ ...state, status: "connecting" });
    }),
    client.onReady(() => {
      if (streamId === null && !asking && state.status !== "ended") void watch();
    }),
  ];
  void watch();
  return {
    drew(seq) {
      if (urls.length > 1) {
        for (const url of urls.slice(0, -1)) URL.revokeObjectURL(url);
        urls = urls.slice(-1);
      }
      if (streamId === null) return;
      try {
        client.sendBinary(
          encodeBinaryFrame({
            kind: BinaryKind.BrowserFrame,
            streamId,
            seq,
            payload: new Uint8Array(0),
          }),
        );
      } catch {
        // Not connected: the watch starts again with the connection.
      }
    },
    stop() {
      if (!live) return;
      live = false;
      for (const off of offs) off();
      if (streamId !== null) unwatch(streamId);
      for (const url of urls) URL.revokeObjectURL(url);
      urls = [];
    },
  };
}

/** The live stills of a tab while the page can be seen. */
export function useServerTab(
  tab: string,
  visible: boolean,
): TabStream & { drew: (seq: number) => void } {
  const client = useFrontClient();
  const [stream, setStream] = useState<TabStream>(CONNECTING);
  const watching = useRef<ReturnType<typeof watchServerTab> | null>(null);
  useEffect(() => {
    if (!visible) return;
    setStream(CONNECTING);
    const mine = watchServerTab(client, tab, setStream);
    watching.current = mine;
    return () => {
      mine.stop();
      watching.current = null;
    };
  }, [client, tab, visible]);
  const drew = useCallback((seq: number) => watching.current?.drew(seq), []);
  return { ...stream, drew };
}
