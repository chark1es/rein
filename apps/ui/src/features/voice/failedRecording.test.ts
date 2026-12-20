import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn() }),
  useApp: () => false,
}));

import {
  dropFailedRecording,
  FAILED_RECORDING_TTL_MS,
  failedRecordingScope,
  keepFailedRecording,
  takeFailedRecording,
} from "./dictationStore";

describe("a recording kept for Try again", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    dropFailedRecording();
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
});
