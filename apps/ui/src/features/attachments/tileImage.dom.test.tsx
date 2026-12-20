// @vitest-environment jsdom

import { cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tileImageUrl, useTileUrl } from "./tileImage";

const drawn: { width: number; height: number }[] = [];
let closed = 0;

beforeEach(() => {
  drawn.length = 0;
  closed = 0;
  URL.createObjectURL = vi.fn(() => "blob:tile");
  URL.revokeObjectURL = vi.fn();
  // A 48-megapixel photo, as the webview would decode it.
  vi.stubGlobal(
    "createImageBitmap",
    vi.fn(async () => ({
      width: 8000,
      height: 6000,
      close: () => {
        closed += 1;
      },
    })),
  );
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (
    this: HTMLCanvasElement,
  ) {
    return {
      drawImage: () => drawn.push({ width: this.width, height: this.height }),
    } as unknown as CanvasRenderingContext2D;
  } as never);
  vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((callback) =>
    callback(new Blob(["png"], { type: "image/png" })),
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const photo = new Blob(["jpeg"], { type: "image/jpeg" });

function Tile({ enabled }: { enabled: boolean }) {
  const url = useTileUrl(photo, "blob:original", enabled);
  return <span data-testid="tile">{url ?? "icon"}</span>;
}

describe("tileImageUrl", () => {
  it("scales a photo's shorter side down to the tile's and lets the decode go", async () => {
    expect(await tileImageUrl(photo)).toBe("blob:tile");
    expect(drawn).toEqual([{ width: 171, height: 128 }]);
    expect(closed).toBe(1);
  });

  it("makes nothing where the webview cannot decode off screen", async () => {
    vi.stubGlobal("createImageBitmap", undefined);
    expect(await tileImageUrl(photo)).toBeNull();
  });
});

describe("useTileUrl", () => {
  it("shows the phone the small copy, never the full photo", async () => {
    const view = render(<Tile enabled />);
    // While the copy is made, the icon: the original is never decoded here.
    expect(view.getByTestId("tile").textContent).toBe("icon");
    await waitFor(() => expect(view.getByTestId("tile").textContent).toBe("blob:tile"));
    view.unmount();
    expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:tile");
  });

  it("keeps the original elsewhere", () => {
    const view = render(<Tile enabled={false} />);
    expect(view.getByTestId("tile").textContent).toBe("blob:original");
  });

  it("falls back to the original where no copy can be made", async () => {
    vi.stubGlobal("createImageBitmap", undefined);
    const view = render(<Tile enabled />);
    await waitFor(() => expect(view.getByTestId("tile").textContent).toBe("blob:original"));
  });
});
