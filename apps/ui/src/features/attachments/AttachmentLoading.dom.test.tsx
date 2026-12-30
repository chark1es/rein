// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { Attachment, AttachmentId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { expectSkeletonLoad } from "@/test/loading";
import { installPopupStubs } from "@/test/popups";

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector({ connection: { status: "online" } }),
  getClient: () => ({ request: vi.fn() }),
  pushToast: vi.fn(),
}));

// Every image is still on its way.
vi.mock("./use-blob", () => ({
  useBlobUrl: () => ({ url: null, loading: true, error: null }),
}));

import { AttachmentTray } from "./AttachmentTray";
import { MessageAttachments } from "./MessageAttachments";
import { createUploadSnapshot } from "./upload";
import type { AttachmentDraft } from "./use-attachments";

await ensureNamespaces(["composer", "thread"]);

beforeAll(installPopupStubs);
afterEach(cleanup);

const image: Attachment = {
  id: "att_1" as AttachmentId,
  name: "shot.png",
  mime: "image/png",
  size: 2048,
  local_path: "/tmp/shot.png",
};

describe("attachments while their bytes load", () => {
  it("fills a thumbnail's frame with a delayed placeholder", () => {
    render(<MessageAttachments attachments={[image]} />);
    const thumb = screen.getByRole("button", { name: /shot\.png/ });
    expect(thumb.querySelector(".q-skel-wait [data-slot='skeleton']")).not.toBeNull();
    expect(thumb.textContent).toBe("shot.png");
  });

  it("holds an image-shaped block in the preview instead of a Loading sentence", async () => {
    render(<MessageAttachments attachments={[image]} />);
    fireEvent.click(screen.getByRole("button", { name: /shot\.png/ }));
    await screen.findByRole("heading", { name: "shot.png" });
    await expectSkeletonLoad("Loading shot.png…", screen.getByRole("dialog"));
  });

  it("draws a bar on a chip's meta line while the file is read, then the percentage", async () => {
    const task = {
      key: "k1",
      file: new File(["hello"], "notes.txt", { type: "text/plain" }),
      previewUrl: null,
      invalid: null,
      failure: null,
      snapshot: { ...createUploadSnapshot(5), phase: "hashing" },
    } as unknown as AttachmentDraft;
    const { rerender } = render(
      <AttachmentTray tasks={[task]} onRemove={() => undefined} onRetry={() => undefined} />,
    );
    await expectSkeletonLoad("Reading");
    rerender(
      <AttachmentTray
        tasks={[{ ...task, snapshot: { ...task.snapshot, phase: "uploading", sentBytes: 2 } }]}
        onRemove={() => undefined}
        onRetry={() => undefined}
      />,
    );
    // Upload progress is the action the person started, so it stays words.
    expect(screen.getByText(/Uploading/)).toBeTruthy();
  });
});

describe("a picture this browser cannot read", () => {
  const file = new File(["<html>"], "shot.png", { type: "image/png" });
  const task = (previewUrl: string) =>
    ({
      key: "k1",
      file,
      snapshot: createUploadSnapshot(file.size),
      failure: null,
      invalid: null,
      previewUrl,
    }) as unknown as AttachmentDraft;
  const tray = (previewUrl: string) => (
    <AttachmentTray tasks={[task(previewUrl)]} onRemove={vi.fn()} onRetry={vi.fn()} />
  );
  const draw = () => screen.queryByRole("button", { name: "Draw on shot.png" });

  it("offers no drawing on it, until another file takes its place", () => {
    const view = render(tray("blob:broken"));
    expect(draw()).not.toBeNull();
    fireEvent.error(view.container.querySelector("img") as HTMLImageElement);
    expect(draw()).toBeNull();
    expect(view.container.querySelector("img")).toBeNull();
    expect(screen.getByText("shot.png")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Remove shot.png" })).toBeTruthy();

    view.rerender(tray("blob:good"));
    expect(draw()).not.toBeNull();
  });
});
