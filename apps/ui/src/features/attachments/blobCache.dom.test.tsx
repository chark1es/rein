// @vitest-environment jsdom

import { act, cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { runAccountTeardowns } from "@/features/remote/accountTeardown";
import type { ReinClient } from "@/lib/client/client";
import { ensureNamespaces } from "@/lib/i18n";
import { memoryBackend } from "@/lib/store/cache/backend";
import { tellThreadsForgotten } from "@/lib/store/cache/forgotten";
import { ImageCache } from "@/lib/store/cache/imageCache";
import {
  forgetSavedThreads,
  loadSavedImage,
  replaceSavedImages,
  setImageHost,
} from "@/lib/store/cache/instance";
import {
  blobCacheStats,
  cachedBlob,
  clearBlobCache,
  setBlobCacheBudgetForTests,
} from "./blobCache";
import { BinaryKind, encodeFrame } from "./frames";
import { useBlobUrl } from "./use-blob";

await ensureNamespaces(["thread"]);

URL.createObjectURL = vi.fn(() => `blob:${Math.random()}`);
URL.revokeObjectURL = vi.fn();

type BlobRequest = {
  type: string;
  id: string;
  thumbnail: boolean;
  range?: { offset: number } | null;
};

/**
 * A daemon that answers `get_blob` and streams each blob when the test says:
 * `send(streamId, bytes)` pushes one chunk.
 */
function fakeDaemon() {
  const listeners = new Set<(data: ArrayBuffer) => void>();
  const asked: { id: string; thumbnail: boolean; stream: number; size: number }[] = [];
  const statuses = new Set<(snapshot: { status: string }) => void>();
  const ends = new Set<() => void>();
  const seqs = new Map<number, number>();
  let snapshot = { status: "online", error: null, nextRetryAt: null as number | null };
  let nextStream = 0;
  const setStatus = (status: string, nextRetryAt: number | null = null) => {
    snapshot = { ...snapshot, status, nextRetryAt };
    for (const listener of [...statuses]) listener(snapshot);
  };
  const client = {
    ownsDownload: () => true,
    getSnapshot: () => snapshot,
    onStatus: (listener: (snapshot: { status: string }) => void) => {
      statuses.add(listener);
      return () => statuses.delete(listener);
    },
    onSessionEnd: (listener: () => void) => {
      ends.add(listener);
      return () => ends.delete(listener);
    },
    onBinary: (listener: (data: ArrayBuffer) => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    request: vi.fn(async (request: BlobRequest) => {
      nextStream += 1;
      const size = sizes.get(request.id) ?? 4;
      asked.push({ id: request.id, thumbnail: request.thumbnail, stream: nextStream, size });
      return {
        type: "blob",
        download: {
          id: request.id,
          name: "photo.png",
          mime: "image/png",
          size,
          offset: request.range?.offset ?? 0,
          stream_id: nextStream,
          thumbnail: request.thumbnail,
        },
      };
    }),
  };
  const sizes = new Map<string, number>();
  const send = (stream: number, bytes: Uint8Array) => {
    const seq = seqs.get(stream) ?? 0;
    seqs.set(stream, seq + 1);
    const frame = encodeFrame(BinaryKind.BlobChunk, stream, seq, bytes);
    for (const listener of listeners) listener(frame.slice().buffer);
  };
  /** Streams every asked blob in full. */
  const finishAll = () => {
    for (const ask of asked.splice(0)) send(ask.stream, new Uint8Array(ask.size).fill(7));
  };
  /** Ends the daemon connection, with a retry coming or not. */
  const drop = (retrying: boolean) => {
    for (const listener of [...ends]) listener();
    setStatus(retrying ? "degraded" : "offline", retrying ? 1 : null);
  };
  return {
    client: client as unknown as ReinClient,
    asked,
    send,
    sizes,
    finishAll,
    drop,
    back: () => setStatus("online"),
    raw: client,
  };
}

let daemon = fakeDaemon();

vi.mock("@/lib/store/appStore", () => ({ getClient: () => daemon.client }));

beforeEach(() => {
  daemon = fakeDaemon();
  clearBlobCache();
  setBlobCacheBudgetForTests(null);
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function Image({ id, enabled = true }: { id: string; enabled?: boolean }) {
  const { url, loading } = useBlobUrl(id, { enabled });
  return <span data-testid={`image-${id}`}>{loading ? "loading" : url ? "shown" : "none"}</span>;
}

function requests(): number {
  return daemon.raw.request.mock.calls.length;
}

describe("useBlobUrl with the session cache", () => {
  it("downloads an image once, however often it mounts again", async () => {
    const first = render(<Image id="a" />);
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    act(() => daemon.finishAll());
    await waitFor(() => expect(first.getByTestId("image-a").textContent).toBe("shown"));
    first.unmount();

    // Scrolled back into view: shown at once, nothing asked.
    const again = render(<Image id="a" />);
    expect(again.getByTestId("image-a").textContent).toBe("shown");
    expect(requests()).toBe(1);
  });

  it("forgets a downloaded image synchronously when the account ends", async () => {
    const view = render(<Image id="a" />);
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    act(() => daemon.finishAll());
    await waitFor(() => expect(blobCacheStats().entries).toBe(1));
    view.unmount();

    runAccountTeardowns();
    expect(blobCacheStats().entries).toBe(0);
  });

  it("lets go of all of it once a computer is removed, and keeps nothing that comes after", async () => {
    const first = cachedBlob(daemon.client, "a");
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    daemon.finishAll();
    await first;
    const late = cachedBlob(daemon.client, "b");
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    expect(blobCacheStats()).toMatchObject({ entries: 1, inFlight: 1 });

    tellThreadsForgotten((target) => target === "machine:m_gone");
    expect(blobCacheStats().entries).toBe(0);
    daemon.finishAll();
    // Who waited for it still gets it.
    expect((await late).size).toBe(4);
    expect(blobCacheStats()).toEqual({ entries: 0, bytes: 0, inFlight: 0 });
  });

  it("shares one download between two images of the same blob", async () => {
    const view = render(
      <>
        <Image id="b" />
        <Image id="b" />
      </>,
    );
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    act(() => daemon.finishAll());
    await waitFor(() => expect(view.getAllByText("shown")).toHaveLength(2));
    expect(requests()).toBe(1);
  });

  it("asks nothing when a cached image is turned back on", async () => {
    const view = render(<Image id="c" />);
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    act(() => daemon.finishAll());
    await waitFor(() => expect(view.getByTestId("image-c").textContent).toBe("shown"));
    view.rerender(<Image id="c" enabled={false} />);
    view.rerender(<Image id="c" enabled />);
    expect(view.getByTestId("image-c").textContent).toBe("shown");
    expect(requests()).toBe(1);
  });

  it("stops the download of an image that leaves before its bytes come", async () => {
    const view = render(<Image id="d" />);
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    expect(blobCacheStats().inFlight).toBe(1);
    view.unmount();
    expect(blobCacheStats().inFlight).toBe(0);
    // Its chunks arriving later are dropped, and nothing is kept.
    act(() => daemon.finishAll());
    await Promise.resolve();
    expect(blobCacheStats().entries).toBe(0);
  });
});

describe("an image whose connection dropped", () => {
  it("shows a failed image after the connection is back, asking once", async () => {
    const view = render(<Image id="f" />);
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    // No retry is coming, so the download gives up.
    act(() => daemon.drop(false));
    await waitFor(() => expect(view.getByTestId("image-f").textContent).toBe("none"));
    expect(requests()).toBe(1);

    daemon.asked.splice(0);
    act(() => daemon.back());
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    expect(view.getByTestId("image-f").textContent).toBe("loading");
    act(() => daemon.finishAll());
    await waitFor(() => expect(view.getByTestId("image-f").textContent).toBe("shown"));
    expect(requests()).toBe(2);
  });

  it("asks nothing for one that left meanwhile", async () => {
    const view = render(<Image id="g" />);
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    act(() => daemon.drop(false));
    await waitFor(() => expect(view.getByTestId("image-g").textContent).toBe("none"));
    view.unmount();
    act(() => daemon.back());
    await Promise.resolve();
    expect(requests()).toBe(1);
  });

  it("goes on with one shared download for every image waiting for it", async () => {
    daemon.sizes.set("h", 4);
    const first = cachedBlob(daemon.client, "h");
    const second = cachedBlob(daemon.client, "h");
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    daemon.send(daemon.asked[0]?.stream ?? 0, new Uint8Array([1, 2]));
    daemon.drop(true);
    daemon.sizes.set("h", 2);
    daemon.back();
    await waitFor(() => expect(daemon.asked).toHaveLength(2));
    daemon.send(daemon.asked[1]?.stream ?? 0, new Uint8Array([3, 4]));
    expect(await first).toBe(await second);
    expect((await first).size).toBe(4);
    expect(requests()).toBe(2);
  });
});

describe("images kept on the device (ADR-297)", () => {
  /** A second start of the app: nothing in memory, another client. */
  const restart = () => {
    clearBlobCache();
    daemon = fakeDaemon();
  };

  beforeEach(() => {
    replaceSavedImages(
      new ImageCache(memoryBackend(), { totalBytes: 1_000, imageBytes: 1_000, maxAgeMs: 60_000 }),
    );
    setImageHost(() => "journal:jrn_a");
  });
  afterEach(() => {
    setImageHost(() => null);
    replaceSavedImages(null);
  });

  async function download(id: string): Promise<Blob> {
    const loading = cachedBlob(daemon.client, id);
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    daemon.finishAll();
    return loading;
  }

  it("draws one again after a restart without asking the computer", async () => {
    await download("a");
    await waitFor(async () =>
      expect(
        await loadSavedImage({ hostKey: "journal:jrn_a", id: "a", thumbnail: false }),
      ).not.toBeNull(),
    );
    restart();
    const blob = await cachedBlob(daemon.client, "a");
    expect(blob).toMatchObject({ size: 4, type: "image/png" });
    expect(requests()).toBe(0);
  });

  it("finds what an earlier client of the same computer downloaded this session", async () => {
    const first = await download("b");
    daemon = fakeDaemon();
    expect(await cachedBlob(daemon.client, "b")).toBe(first);
    expect(requests()).toBe(0);
  });

  it("stores nothing of a computer whose threads are not saved", async () => {
    setImageHost(() => null);
    await download("c");
    setImageHost(() => "journal:jrn_a");
    expect(
      await loadSavedImage({ hostKey: "journal:jrn_a", id: "c", thumbnail: false }),
    ).toBeNull();
  });

  it("stores nothing when the person signs out during the download", async () => {
    const loading = cachedBlob(daemon.client, "d");
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    await forgetSavedThreads();
    daemon.finishAll();
    await loading;
    expect(
      await loadSavedImage({ hostKey: "journal:jrn_a", id: "d", thumbnail: false }),
    ).toBeNull();
  });
});

describe("cachedBlob", () => {
  it("lets go of the least recently used blobs past its byte budget", async () => {
    setBlobCacheBudgetForTests(10);
    daemon.sizes.set("one", 4);
    daemon.sizes.set("two", 4);
    daemon.sizes.set("three", 4);
    for (const id of ["one", "two"]) {
      const loading = cachedBlob(daemon.client, id);
      await waitFor(() => expect(daemon.asked).toHaveLength(1));
      daemon.finishAll();
      await loading;
    }
    // "one" was used again: "two" is now the oldest.
    await cachedBlob(daemon.client, "one");
    const third = cachedBlob(daemon.client, "three");
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    daemon.finishAll();
    await third;

    expect(blobCacheStats()).toMatchObject({ entries: 2, bytes: 8 });
    const before = requests();
    await cachedBlob(daemon.client, "one");
    expect(requests()).toBe(before);
    const two = cachedBlob(daemon.client, "two");
    await waitFor(() => expect(requests()).toBe(before + 1));
    daemon.finishAll();
    await two;
  });

  it("keeps a thumbnail and the full image apart", async () => {
    const thumb = cachedBlob(daemon.client, "e", { thumbnail: true });
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    daemon.finishAll();
    await thumb;
    const full = cachedBlob(daemon.client, "e");
    await waitFor(() => expect(daemon.asked).toHaveLength(1));
    expect(daemon.asked[0]?.thumbnail).toBe(false);
    daemon.finishAll();
    await full;
  });
});

describe("a slow download", () => {
  it("keeps going while chunks keep coming, and stalls only after a quiet spell", async () => {
    vi.useFakeTimers();
    daemon.sizes.set("big", 3);
    const loading = cachedBlob(daemon.client, "big");
    let settled: string | null = null;
    loading.then(
      () => {
        settled = "done";
      },
      () => {
        settled = "failed";
      },
    );
    await vi.waitFor(() => expect(daemon.asked).toHaveLength(1));
    const stream = daemon.asked[0]?.stream ?? 0;
    // Three chunks 25 s apart: 75 s in all, past any 30 s total limit.
    for (let chunk = 0; chunk < 2; chunk += 1) {
      await vi.advanceTimersByTimeAsync(25_000);
      daemon.send(stream, new Uint8Array([chunk]));
    }
    await vi.advanceTimersByTimeAsync(25_000);
    expect(settled).toBeNull();
    daemon.send(stream, new Uint8Array([2]));
    await vi.advanceTimersByTimeAsync(0);
    expect(settled).toBe("done");

    // A download that goes quiet for the idle limit stalls.
    daemon.sizes.set("quiet", 3);
    const quiet = cachedBlob(daemon.client, "quiet");
    const failed = expect(quiet).rejects.toThrow();
    await vi.advanceTimersByTimeAsync(31_000);
    await failed;
  });
});
