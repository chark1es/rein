// @vitest-environment jsdom
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { Attachment } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { memoryBackend } from "@/lib/store/cache/backend";
import { ImageCache } from "@/lib/store/cache/imageCache";
import {
  replaceSavedImages,
  savedThreadsEpoch,
  saveImage,
  setImageHost,
} from "@/lib/store/cache/instance";
import { savedLogFrom } from "@/lib/store/cache/threadCache";
import { createThreadLog, type StreamTurn } from "@/lib/store/projection";

const client = vi.hoisted(() => ({ request: vi.fn(() => new Promise(() => undefined)) }));
vi.mock("@/lib/store/appStore", () => ({ getClient: () => client, pushToast: vi.fn() }));

import { MessageAttachments } from "./MessageAttachments";

await ensureNamespaces(["thread"]);
URL.createObjectURL = vi.fn(() => "blob:kept");
URL.revokeObjectURL = vi.fn();

const HOST = "journal:jrn_a";
const photo: Attachment = {
  id: "b3_photo",
  name: "photo.png",
  mime: "image/png",
  size: 3,
  local_path: "/tmp/photo.png",
};

/** The attachments of a thread as its saved copy gives them back. */
function savedCopy(attachments: Attachment[]): Attachment[] {
  const turn = {
    id: "u1",
    startedAt: "2026-01-01T00:00:00.000Z",
    status: "completed",
    items: [
      { kind: "message", itemId: "m", role: "user", text: "look", attachments, streaming: false },
    ],
    usage: null,
    changes: null,
  } as StreamTurn;
  const saved = savedLogFrom({ ...createThreadLog(), turns: [turn], loaded: true });
  const item = saved?.log.turns[0]?.items[0];
  return item?.kind === "message" ? item.attachments : [];
}

describe("images of a thread shown from its saved copy (ADR-297)", () => {
  beforeEach(() => {
    client.request.mockClear();
    replaceSavedImages(
      new ImageCache(memoryBackend(), { totalBytes: 100, imageBytes: 100, maxAgeMs: 60_000 }),
    );
    setImageHost(() => HOST);
  });
  afterEach(() => {
    cleanup();
    replaceSavedImages(null);
    setImageHost(() => null);
  });

  it("draws one this device kept, and asks the computer for nothing", async () => {
    const image = { hostKey: HOST, id: photo.id, thumbnail: true };
    await saveImage(
      image,
      { bytes: new Uint8Array([1, 2, 3]), mime: "image/png" },
      savedThreadsEpoch(image),
    );
    render(<MessageAttachments attachments={savedCopy([photo])} />);
    expect((await screen.findByRole("img", { name: "photo.png" })).getAttribute("src")).toBe(
      "blob:kept",
    );
    expect(client.request).not.toHaveBeenCalled();
  });

  it("names one it does not have, still without asking", async () => {
    const [saved] = savedCopy([photo]);
    // Everything that fetches goes by `id`.
    expect(saved?.id).toBe("");
    render(<MessageAttachments attachments={saved ? [saved] : []} />);
    await waitFor(() => expect(screen.getByText("photo.png")).toBeTruthy());
    expect(screen.queryByRole("img")).toBeNull();
    expect(client.request).not.toHaveBeenCalled();
  });

  it("keeps no address for a file that is not an image", () => {
    const [saved] = savedCopy([{ ...photo, mime: "text/plain", name: "notes.txt" }]);
    expect(JSON.stringify(saved)).not.toContain(photo.id);
  });
});
