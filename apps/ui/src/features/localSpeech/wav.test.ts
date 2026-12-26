import { describe, expect, it } from "vitest";

import { encodeWav, mixToMono } from "./wav";

describe("the WAV a local speech model reads", () => {
  it("is 16 kHz mono 16-bit PCM with clamped samples", async () => {
    const wav = encodeWav(new Float32Array([0, 1, -1, 4]));
    expect(wav.type).toBe("audio/wav");
    const view = new DataView(await new Response(wav).arrayBuffer());
    const text = (at: number) =>
      String.fromCharCode(...Array.from({ length: 4 }, (_, index) => view.getUint8(at + index)));
    expect([text(0), text(8), text(12), text(36)]).toEqual(["RIFF", "WAVE", "fmt ", "data"]);
    expect(view.getUint32(4, true)).toBe(view.byteLength - 8);
    expect(view.getUint16(20, true)).toBe(1);
    expect(view.getUint16(22, true)).toBe(1);
    expect(view.getUint32(24, true)).toBe(16_000);
    expect(view.getUint32(28, true)).toBe(32_000);
    expect(view.getUint16(34, true)).toBe(16);
    expect(view.getUint32(40, true)).toBe(8);
    expect([0, 1, 2, 3].map((index) => view.getInt16(44 + index * 2, true))).toEqual([
      0, 32767, -32767, 32767,
    ]);
  });

  it("averages the channels", () => {
    const mixed = mixToMono([new Float32Array([1, 0]), new Float32Array([0, -1])]);
    expect([...mixed]).toEqual([0.5, -0.5]);
    expect(mixToMono([]).length).toBe(0);
  });
});
