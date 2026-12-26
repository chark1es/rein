// @vitest-environment jsdom

/** Recording an agent's tab in the desktop app (ADR-280). */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type Allowed, isRecording, startRecording, takeRecording } from "./recording";

/** A recorder that hands over one part a second and notes what it was told. */
class FakeRecorder {
  static last: FakeRecorder | null = null;
  static isTypeSupported = (kind: string) => kind.startsWith("video/webm");
  state: "inactive" | "recording" | "paused" = "inactive";
  told: string[] = [];
  ondataavailable: ((event: { data: Blob }) => void) | null = null;
  onstop: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(readonly stream: MediaStream) {
    FakeRecorder.last = this;
  }
  start() {
    this.state = "recording";
  }
  pause() {
    this.state = "paused";
    this.told.push("pause");
  }
  resume() {
    this.state = "recording";
    this.told.push("resume");
  }
  stop() {
    this.state = "inactive";
    this.ondataavailable?.({ data: new Blob(["video"]) });
    this.onstop?.();
  }
}

const drawn = vi.fn();
const picture = { width: 801, height: 600, close: () => undefined };

beforeEach(() => {
  vi.useFakeTimers();
  drawn.mockClear();
  vi.stubGlobal("MediaRecorder", FakeRecorder);
  vi.stubGlobal("createImageBitmap", async () => picture);
  HTMLCanvasElement.prototype.captureStream = () =>
    ({ getTracks: () => [] }) as unknown as MediaStream;
  HTMLCanvasElement.prototype.getContext = (() => ({
    fillRect: () => undefined,
    drawImage: drawn,
  })) as unknown as HTMLCanvasElement["getContext"];
});
afterEach(() => {
  takeRecording("t");
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("a recording", () => {
  it("stands still while the person has control, and becomes a file", async () => {
    let allowed: Allowed = "yes";
    const shoot = vi.fn(async () => new Blob(["png"]));
    expect(await startRecording("t", shoot, () => allowed)).toBe(true);
    expect(isRecording("t")).toBe(true);
    await vi.advanceTimersByTimeAsync(1000);
    const before = shoot.mock.calls.length;
    expect(before).toBeGreaterThan(2);
    allowed = "wait";
    await vi.advanceTimersByTimeAsync(2000);
    expect(shoot.mock.calls.length).toBe(before);
    allowed = "yes";
    await vi.advanceTimersByTimeAsync(500);
    expect(FakeRecorder.last?.told).toEqual(["pause", "resume"]);
    const video = await takeRecording("t")?.finish();
    expect(video?.file.type).toBe("video/webm");
    expect(video?.file.name).toMatch(/^browser-recording-\d+\.webm$/);
    expect(isRecording("t")).toBe(false);
  });

  it("leaves out a picture that was under way when the person took over", async () => {
    let allowed: Allowed = "yes";
    await startRecording(
      "t",
      async () => {
        if (drawn.mock.calls.length > 0) allowed = "wait";
        return new Blob(["png"]);
      },
      () => allowed,
    );
    expect(drawn).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1000);
    expect(drawn).toHaveBeenCalledTimes(1);
  });

  it("is dropped with its tab", async () => {
    let allowed: Allowed = "yes";
    await startRecording(
      "t",
      async () => new Blob(["png"]),
      () => allowed,
    );
    allowed = "gone";
    await vi.advanceTimersByTimeAsync(500);
    expect(isRecording("t")).toBe(false);
    expect(FakeRecorder.last?.state).toBe("inactive");
  });

  it("says so where the web view cannot record", async () => {
    vi.stubGlobal("MediaRecorder", undefined);
    expect(
      await startRecording(
        "t",
        async () => new Blob(),
        () => "yes",
      ),
    ).toBe(false);
  });
});
