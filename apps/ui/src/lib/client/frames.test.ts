import { afterEach, describe, expect, it, vi } from "vitest";

import type { ProjectCloneEvent, ScheduleEvent } from "@/gen";
import {
  emitProjectCloneFrame,
  emitScheduleFrame,
  frameMachine,
  onProjectCloneFrame,
  onScheduleFrame,
  setFrameFront,
  setFrameMachine,
} from "./frames";

const front = { name: "front" };
const studio = { name: "studio" };

afterEach(() => {
  setFrameFront(null);
  setFrameMachine(null);
});

describe("frames from computers in the background (ADR-134)", () => {
  it("delivers a clone's frames from a computer in the background, naming it", () => {
    setFrameFront((source) => source === front);
    setFrameMachine((source) => (source === studio ? "studio" : "local"));
    const heard = vi.fn();
    const off = onProjectCloneFrame((_, source) => heard(frameMachine(source, "local")));
    emitProjectCloneFrame(studio, {} as ProjectCloneEvent);
    off();
    expect(heard).toHaveBeenCalledWith("studio");
  });

  it("still keeps every other kind of frame to the computer in front", () => {
    setFrameFront((source) => source === front);
    const heard = vi.fn();
    const off = onScheduleFrame(heard);
    emitScheduleFrame(studio, {} as ScheduleEvent);
    expect(heard).not.toHaveBeenCalled();
    emitScheduleFrame(front, {} as ScheduleEvent);
    off();
    expect(heard).toHaveBeenCalledTimes(1);
  });

  it("names no computer for a client that is no longer one", () => {
    setFrameMachine(() => null);
    expect(frameMachine(studio, "local")).toBeNull();
  });
});
