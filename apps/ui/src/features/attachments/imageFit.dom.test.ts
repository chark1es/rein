// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { fittedSize, imagePlan, imagePreparation } from "./imageFit";

const drawn: { width: number; height: number }[] = [];
let decoding = 0;
let mostDecoding = 0;
let bitmap = { width: 4032, height: 3024 };

beforeEach(() => {
  drawn.length = 0;
  decoding = 0;
  mostDecoding = 0;
  bitmap = { width: 4032, height: 3024 };
  vi.stubGlobal(
    "createImageBitmap",
    vi.fn(async () => {
      decoding += 1;
      mostDecoding = Math.max(mostDecoding, decoding);
      return {
        ...bitmap,
        close: () => {
          decoding -= 1;
        },
      };
    }),
  );
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (
    this: HTMLCanvasElement,
  ) {
    return {
      fillRect: () => undefined,
      drawImage: () => drawn.push({ width: this.width, height: this.height }),
    } as unknown as CanvasRenderingContext2D;
  } as never);
  vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((callback, type) =>
    callback(new Blob(["fitted"], { type: type ?? "" })),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const file = (name: string, type: string) => new File(["original"], name, { type });

describe("imagePlan", () => {
  it("re-encodes what no model reads, wherever it was picked", () => {
    for (const phone of [true, false]) {
      expect(imagePlan(file("a.heic", "image/heic"), phone)).toEqual({
        type: "image/jpeg",
        always: true,
      });
      // Chromium does not know HEIC and leaves the type empty.
      expect(imagePlan(file("IMG_1.HEIC", ""), phone)?.type).toBe("image/jpeg");
      // Android's document picker can call it plain bytes.
      expect(imagePlan(file("IMG_1.HEIC", "application/octet-stream"), phone)).toEqual({
        type: "image/jpeg",
        always: true,
      });
      expect(imagePlan(file("a.bin", "application/octet-stream"), phone)).toBeNull();
      expect(imagePlan(file("a.bmp", "image/bmp"), phone)?.type).toBe("image/png");
    }
  });

  it("sizes photos and screenshots on a phone only", () => {
    expect(imagePlan(file("a.jpg", "image/jpeg"), true)).toEqual({
      type: "image/jpeg",
      always: false,
    });
    expect(imagePlan(file("a.png", "image/png"), true)?.type).toBe("image/png");
    expect(imagePlan(file("a.jpg", "image/jpeg"), false)).toBeNull();
    expect(imagePlan(file("a.png", "image/png"), false)).toBeNull();
  });

  it("leaves images that may move, SVGs and other files alone", () => {
    for (const [name, type] of [
      ["a.gif", "image/gif"],
      ["a.webp", "image/webp"],
      ["a.svg", "image/svg+xml"],
      ["a.pdf", "application/pdf"],
      ["notes", ""],
    ] as const) {
      expect(imagePlan(file(name, type), true), name).toBeNull();
    }
  });
});

describe("fittedSize", () => {
  it("fits the longer side and never scales up", () => {
    expect(fittedSize(4032, 3024)).toEqual({ width: 2000, height: 1500 });
    expect(fittedSize(1290, 2796)).toEqual({ width: 923, height: 2000 });
    expect(fittedSize(800, 600)).toEqual({ width: 800, height: 600 });
    expect(fittedSize(12000, 1)).toEqual({ width: 2000, height: 1 });
  });
});

describe("imagePreparation", () => {
  it("makes a phone photo the size a model gets, under its own name", async () => {
    const ready = await imagePreparation(file("photo.jpg", "image/jpeg"), true)?.();
    expect(drawn).toEqual([{ width: 2000, height: 1500 }]);
    expect(ready?.name).toBe("photo.jpg");
    expect(ready?.type).toBe("image/jpeg");
    expect(await ready?.text()).toBe("fitted");
  });

  it("keeps the bytes of a photo that is small enough", async () => {
    bitmap = { width: 1200, height: 900 };
    const photo = file("photo.jpg", "image/jpeg");
    expect(await imagePreparation(photo, true)?.()).toBe(photo);
    expect(drawn).toEqual([]);
  });

  it("turns HEIC into a JPEG with a matching name, whatever its size", async () => {
    bitmap = { width: 1200, height: 900 };
    const ready = await imagePreparation(file("IMG_0001.HEIC", "image/heic"), false)?.();
    expect(ready?.name).toBe("IMG_0001.jpg");
    expect(ready?.type).toBe("image/jpeg");
  });

  it("uploads the original where the webview cannot decode it", async () => {
    vi.stubGlobal(
      "createImageBitmap",
      vi.fn(async () => {
        throw new Error("not supported");
      }),
    );
    const photo = file("IMG_0001.HEIC", "image/heic");
    expect(await imagePreparation(photo, false)?.()).toBe(photo);
    vi.stubGlobal("createImageBitmap", undefined);
    expect(imagePreparation(photo, false)).toBeNull();
  });

  it("decodes one image at a time", async () => {
    const steps = ["a.jpg", "b.jpg", "c.jpg"].map((name) =>
      imagePreparation(file(name, "image/jpeg"), true)?.(),
    );
    await Promise.all(steps);
    expect(drawn).toHaveLength(3);
    expect(mostDecoding).toBe(1);
  });
});
