// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { Attachment, AttachmentId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector({ connection: { status: "online" } }),
  getClient: () => ({ request: vi.fn() }),
  pushToast: vi.fn(),
}));

// Every image is ready at once, named after its id; a thumbnail's name ends
// in `:thumb`, and a disabled load stays pending, as the real hook does.
vi.mock("./use-blob", () => ({
  useBlobUrl: (id: string, options: { thumbnail?: boolean; enabled?: boolean } = {}) =>
    options.enabled === false
      ? { url: null, loading: true, error: null }
      : { url: `blob:${id}${options.thumbnail ? ":thumb" : ""}`, loading: false, error: null },
}));

vi.mock("./blobCache", async (original) => ({
  ...(await original<typeof import("./blobCache")>()),
  cachedBlob: async () => new Blob(["hi"], { type: "image/png" }),
}));

import { MessageAttachments } from "./MessageAttachments";

await ensureNamespaces(["composer", "thread"]);

beforeAll(installPopupStubs);
afterEach(cleanup);

function image(id: string, name: string): Attachment {
  return {
    id: id as AttachmentId,
    name,
    mime: "image/png",
    size: 2048,
    local_path: `/tmp/${name}`,
  };
}

const images = [image("att_1", "one.png"), image("att_2", "two.png"), image("att_3", "three.png")];

async function openViewer(name: RegExp) {
  render(<MessageAttachments attachments={images} />);
  fireEvent.click(screen.getByRole("button", { name }));
  await screen.findByRole("heading", { name });
  return screen.getByRole("dialog");
}

describe("the image viewer", () => {
  it("opens on the tapped image and names its place in the message", async () => {
    const viewer = await openViewer(/two\.png/);
    expect(within(viewer).getByRole("heading", { name: "two.png" })).toBeTruthy();
    expect(within(viewer).getByText("2 of 3")).toBeTruthy();
    // The neighbours are drawn beside it, hidden from assistive tech.
    expect(viewer.querySelectorAll("img")).toHaveLength(3);
    expect(viewer.querySelectorAll('[aria-hidden="true"] img')).toHaveLength(2);
  });

  it("moves between images with the buttons and the arrow keys", async () => {
    const viewer = await openViewer(/one\.png/);
    const previous = within(viewer).getByRole("button", { name: "Previous image" });
    expect((previous as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(within(viewer).getByRole("button", { name: "Next image" }));
    expect(within(viewer).getByText("2 of 3")).toBeTruthy();
    fireEvent.keyDown(viewer, { key: "ArrowRight" });
    expect(within(viewer).getByRole("heading", { name: "three.png" })).toBeTruthy();
    expect(
      (within(viewer).getByRole("button", { name: "Next image" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    fireEvent.keyDown(viewer, { key: "ArrowLeft" });
    expect(within(viewer).getByText("2 of 3")).toBeTruthy();
  });

  it("offers the open image's download and closes", async () => {
    const viewer = await openViewer(/three\.png/);
    expect(within(viewer).getByRole("button", { name: "Download three.png" })).toBeTruthy();
    fireEvent.click(within(viewer).getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("heading", { name: "three.png" })).toBeNull();
  });

  it("shares the open image from a phone app, which cannot download", async () => {
    const invoke = vi.fn(async () => null);
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
      invoke,
      transformCallback: () => 1,
    };
    vi.stubGlobal("navigator", { ...navigator, userAgent: "Mozilla/5.0 (Linux; Android 16)" });
    try {
      const viewer = await openViewer(/three\.png/);
      expect(within(viewer).queryByRole("button", { name: /Download/ })).toBeNull();
      fireEvent.click(within(viewer).getByRole("button", { name: "Share three.png" }));
      await waitFor(() =>
        expect(invoke).toHaveBeenCalledWith("share_file", {
          name: "three.png",
          mime: "image/png",
          data: "aGk=",
        }),
      );
    } finally {
      delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
      vi.unstubAllGlobals();
    }
  });

  it("explains the gestures to a screen reader", async () => {
    const viewer = await openViewer(/one\.png/);
    expect(viewer.textContent).toContain("Pinch or double-tap to zoom.");
  });

  it("loads only the open image at full size, and its neighbours as thumbnails", async () => {
    const viewer = await openViewer(/two\.png/);
    const sources = () =>
      [...viewer.querySelectorAll<HTMLImageElement>(".q-viewer-slide img")].map((img) => ({
        src: img.getAttribute("src"),
        open: img.closest("[aria-hidden]") === null,
      }));
    expect(sources()).toEqual([
      { src: "blob:att_1:thumb", open: false },
      { src: "blob:att_2", open: true },
      { src: "blob:att_3:thumb", open: false },
    ]);
    // Moving on hands the original to the new open image and drops the old one's.
    fireEvent.click(within(viewer).getByRole("button", { name: "Next image" }));
    expect(sources()).toEqual([
      { src: "blob:att_2:thumb", open: false },
      { src: "blob:att_3", open: true },
    ]);
  });

  it("keeps both copies of an image a message carries twice", async () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const twice = [
        images[0] as Attachment,
        { ...(images[0] as Attachment) },
        images[1] as Attachment,
      ];
      render(<MessageAttachments attachments={twice} />);
      expect(screen.getAllByRole("button", { name: /one\.png/ })).toHaveLength(2);
      fireEvent.click(screen.getAllByRole("button", { name: /one\.png/ })[1] as HTMLElement);
      await screen.findByRole("heading", { name: "one.png" });
      const viewer = screen.getByRole("dialog");
      expect(within(viewer).getByText("2 of 3")).toBeTruthy();
      expect(viewer.querySelectorAll(".q-viewer-slide")).toHaveLength(3);
      fireEvent.click(within(viewer).getByRole("button", { name: "Previous image" }));
      expect(within(viewer).getByText("1 of 3")).toBeTruthy();
      expect(viewer.querySelectorAll(".q-viewer-slide")).toHaveLength(2);
      const duplicateKeys = error.mock.calls.filter((call) => String(call[0]).includes("same key"));
      expect(duplicateKeys).toEqual([]);
    } finally {
      error.mockRestore();
    }
  });

  it("follows the finger without easing when a pinch carries on as a pan", async () => {
    const viewer = await openViewer(/one\.png/);
    const stage = viewer.querySelector(".q-viewer-stage") as HTMLElement;
    const at = (pointerId: number, clientX: number, clientY = 0) => ({
      pointerId,
      pointerType: "touch",
      clientX,
      clientY,
    });
    fireEvent.pointerDown(stage, at(1, 10));
    fireEvent.pointerDown(stage, at(2, 50));
    fireEvent.pointerMove(stage, at(2, 120));
    // One finger lifts: the zoom eases into its bounds...
    fireEvent.pointerUp(stage, at(2, 120));
    expect(stage.hasAttribute("data-animate")).toBe(true);
    // ...and the finger still down pans the image with no lag.
    fireEvent.pointerMove(stage, at(1, 30, 20));
    expect(stage.hasAttribute("data-animate")).toBe(false);
    expect(viewer.querySelector("[data-animate]")).toBeNull();
  });

  it("does not pair a tap on one image with a tap on the next into a zoom", async () => {
    const viewer = await openViewer(/one\.png/);
    const stage = viewer.querySelector(".q-viewer-stage") as HTMLElement;
    const tap = () => {
      const at = { pointerId: 1, pointerType: "touch", clientX: 0, clientY: 0 };
      fireEvent.pointerDown(stage, at);
      fireEvent.pointerUp(stage, at);
    };
    const openImage = () =>
      viewer.querySelector<HTMLImageElement>(".q-viewer-slide:not([aria-hidden]) img");
    tap();
    fireEvent.click(within(viewer).getByRole("button", { name: "Next image" }));
    expect(within(viewer).getByRole("heading", { name: "two.png" })).toBeTruthy();
    tap();
    expect(openImage()?.style.transform).toContain("scale(1)");
    // Two taps on the same image still zoom it.
    tap();
    expect(openImage()?.style.transform).not.toContain("scale(1)");
  });

  it("shows a lone image without a pager", async () => {
    render(<MessageAttachments attachments={[images[0] as Attachment]} />);
    fireEvent.click(screen.getByRole("button", { name: /one\.png/ }));
    await screen.findByRole("heading", { name: "one.png" });
    expect(screen.queryByRole("button", { name: "Next image" })).toBeNull();
  });
});
