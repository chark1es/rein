// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Attachment, AttachmentId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const fetched = vi.hoisted(() => [] as string[]);
/** What was looked for on this device, which asks the computer nothing. */
const lookedUp = vi.hoisted(() => [] as (string | null)[]);

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector({ connection: { status: "online" } }),
  getClient: () => ({ request: vi.fn() }),
  pushToast: vi.fn(),
}));

vi.mock("./use-blob", () => ({
  useBlobUrl: (id: string) => {
    fetched.push(id);
    return { url: null, loading: true, error: null };
  },
  useDeviceImage: (id: string | null) => {
    lookedUp.push(id);
    return null;
  },
}));

import { MessageAttachments } from "./MessageAttachments";

await ensureNamespaces(["composer", "thread"]);

afterEach(() => {
  cleanup();
  fetched.length = 0;
  lookedUp.length = 0;
});

/** An attachment as the saved copy keeps it: no content id (ADR-094). */
function saved(name: string, mime: string): Attachment {
  return { id: "" as AttachmentId, name, mime, size: 2048, local_path: "/tmp/x" };
}

describe("attachments shown from the saved copy", () => {
  it("asks the computer for nothing and offers no download", () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => undefined);
    render(
      <MessageAttachments
        attachments={[
          saved("shot.png", "image/png"),
          saved("shot.png", "image/png"),
          saved("notes.txt", "text/plain"),
          saved("notes.txt", "text/plain"),
        ]}
      />,
    );

    expect(fetched).toEqual([]);
    // Saved by an older version: no address to look for either.
    expect(new Set(lookedUp)).toEqual(new Set([null]));
    expect(screen.queryAllByRole("button")).toEqual([]);
    expect(screen.getAllByText(/Not saved offline/)).toHaveLength(4);
    // Same names and no ids still give each row its own key.
    expect(errors.mock.calls.flat().join(" ")).not.toMatch(/same key/);
    errors.mockRestore();
  });

  it("still fetches an attachment that has an id", () => {
    render(
      <MessageAttachments
        attachments={[{ ...saved("shot.png", "image/png"), id: "att_1" as AttachmentId }]}
      />,
    );
    expect(fetched).toContain("att_1");
  });
});
