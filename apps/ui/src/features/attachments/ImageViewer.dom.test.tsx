// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { Attachment, AttachmentId } from "@/gen";
import { installPopupStubs } from "@/test/popups";

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector({ connection: { status: "online" } }),
  getClient: () => ({ request: vi.fn() }),
  pushToast: vi.fn(),
}));

// Every image is ready at once, named after its id.
vi.mock("./use-blob", () => ({
  useBlobUrl: (id: string) => ({ url: `blob:${id}`, loading: false, error: null }),
}));

import { MessageAttachments } from "./MessageAttachments";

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

function openViewer(name: RegExp) {
  render(<MessageAttachments attachments={images} />);
  fireEvent.click(screen.getByRole("button", { name }));
  return screen.getByRole("dialog");
}

describe("the image viewer", () => {
  it("opens on the tapped image and names its place in the message", () => {
    const viewer = openViewer(/two\.png/);
    expect(within(viewer).getByRole("heading", { name: "two.png" })).toBeTruthy();
    expect(within(viewer).getByText("2 of 3")).toBeTruthy();
    // The neighbours are drawn beside it, hidden from assistive tech.
    expect(viewer.querySelectorAll("img")).toHaveLength(3);
    expect(viewer.querySelectorAll('[aria-hidden="true"] img')).toHaveLength(2);
  });

  it("moves between images with the buttons and the arrow keys", () => {
    const viewer = openViewer(/one\.png/);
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

  it("offers the open image's download and closes", () => {
    const viewer = openViewer(/three\.png/);
    expect(within(viewer).getByRole("button", { name: "Download three.png" })).toBeTruthy();
    fireEvent.click(within(viewer).getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("heading", { name: "three.png" })).toBeNull();
  });

  it("explains the gestures to a screen reader", () => {
    const viewer = openViewer(/one\.png/);
    expect(viewer.textContent).toContain("Pinch or double-tap to zoom.");
  });

  it("shows a lone image without a pager", () => {
    render(<MessageAttachments attachments={[images[0] as Attachment]} />);
    fireEvent.click(screen.getByRole("button", { name: /one\.png/ }));
    expect(screen.queryByRole("button", { name: "Next image" })).toBeNull();
  });
});
