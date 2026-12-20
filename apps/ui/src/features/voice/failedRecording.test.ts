import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({ dismissed: [] as unknown[] }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn() }),
  useApp: () => false,
  dismissToast: (id: unknown) => mocks.dismissed.push(id),
}));

import {
  dropFailedRecording,
  FAILED_RECORDING_TTL_MS,
  failedRecordingScope,
  keepFailedRecording,
  MAX_DICTATION_BYTES,
  setFailedRecordingToast,
  takeFailedRecording,
} from "./dictationStore";

describe("a recording kept for Try again", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    dropFailedRecording();
    mocks.dismissed.length = 0;
  });

  afterEach(() => {
    dropFailedRecording();
    vi.useRealTimers();
  });

  it("is given back once, only to the draft it was made in", () => {
    const recording = new Blob(["audio"]);
    keepFailedRecording(recording, "thread-a");
    expect(takeFailedRecording("thread-b")).toBeNull();
    expect(failedRecordingScope()).toBe("thread-a");
    expect(takeFailedRecording("thread-a")).toBe(recording);
    expect(takeFailedRecording("thread-a")).toBeNull();
  });

  it("is dropped after its time is up, or by a newer one", () => {
    keepFailedRecording(new Blob(["one"]), "thread-a");
    const newer = new Blob(["two"]);
    keepFailedRecording(newer, "thread-a");
    expect(takeFailedRecording("thread-a")).toBe(newer);

    keepFailedRecording(new Blob(["three"]), "thread-a");
    vi.advanceTimersByTime(FAILED_RECORDING_TTL_MS);
    expect(failedRecordingScope()).toBeNull();
    expect(takeFailedRecording("thread-a")).toBeNull();
  });

  it("is not given back once expired, even before its timer has run", () => {
    keepFailedRecording(new Blob(["late"]), "thread-a");
    // A device that slept: the clock moved on, the timer did not fire.
    vi.setSystemTime(Date.now() + FAILED_RECORDING_TTL_MS + 1);
    expect(takeFailedRecording("thread-a")).toBeNull();
    keepFailedRecording(new Blob(["late"]), "thread-a");
    vi.setSystemTime(Date.now() + FAILED_RECORDING_TTL_MS + 1);
    expect(failedRecordingScope()).toBeNull();
  });

  it("is given back only to the Try again bound to it", () => {
    const first = keepFailedRecording(new Blob(["one"]), "thread-a");
    const second = keepFailedRecording(new Blob(["two"]), "thread-a");
    expect(first).not.toBeNull();
    expect(second).not.toBe(first);
    expect(takeFailedRecording("thread-a", first ?? undefined)).toBeNull();
    expect(failedRecordingScope()).toBe("thread-a");
    expect(takeFailedRecording("thread-a", second ?? undefined)).not.toBeNull();
  });

  it("closes its toast when it is dropped, and a scoped drop leaves another draft's", () => {
    const id = keepFailedRecording(new Blob(["one"]), "thread-a") as number;
    setFailedRecordingToast(id, "toast-1");
    dropFailedRecording("thread-b");
    expect(failedRecordingScope()).toBe("thread-a");
    expect(mocks.dismissed).toEqual([]);
    dropFailedRecording("thread-a");
    expect(failedRecordingScope()).toBeNull();
    expect(mocks.dismissed).toEqual(["toast-1"]);

    // Expiry closes it too.
    const later = keepFailedRecording(new Blob(["two"]), "thread-a") as number;
    setFailedRecordingToast(later, "toast-2");
    vi.advanceTimersByTime(FAILED_RECORDING_TTL_MS);
    expect(mocks.dismissed).toEqual(["toast-1", "toast-2"]);
  });

  it("never keeps a recording larger than the host transcribes", () => {
    const tooLarge = { size: MAX_DICTATION_BYTES + 1 } as Blob;
    expect(keepFailedRecording(tooLarge, "thread-a")).toBeNull();
    expect(failedRecordingScope()).toBeNull();
  });
});
