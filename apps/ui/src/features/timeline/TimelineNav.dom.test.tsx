// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import { marksThatFit, TimelineNav } from "./TimelineNav";
import type { TimelineEntry, TimelinePlace } from "./timeline";

await ensureNamespaces(["navigation", "commands"]);

let frames: FrameRequestCallback[] = [];
const settle = () =>
  act(() => {
    for (const frame of frames.splice(0)) frame(0);
  });

beforeEach(() => {
  frames = [];
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) =>
    frames.push(callback),
  );
  vi.stubGlobal("cancelAnimationFrame", () => undefined);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const entries = (count: number): TimelineEntry[] =>
  Array.from({ length: count }, (_, index) => ({
    id: `t${index}`,
    row: index,
    number: index + 1,
    prompt: `Question ${index + 1}`,
  }));

function mount(
  place: TimelinePlace,
  over: Partial<{ count: number; compact: boolean; onEarlier: () => void; height: number }> = {},
) {
  const element = document.createElement("div");
  Object.defineProperty(element, "clientHeight", { value: over.height ?? 800 });
  const onJump = vi.fn();
  render(
    <TimelineNav
      entries={entries(over.count ?? 8)}
      scroller={{ current: element }}
      locate={() => place}
      onJump={onJump}
      onEarlier={over.onEarlier ?? null}
      compact={over.compact ?? false}
    />,
  );
  settle();
  return onJump;
}

const middle: TimelinePlace = { row: 3, inside: false, atEnd: false };

describe("the timeline controls", () => {
  it("stays away from a short thread", () => {
    mount(middle, { count: 4 });
    expect(screen.queryByRole("navigation")).toBeNull();
  });

  it("steps from the turn on screen and jumps from a mark", () => {
    const onJump = mount(middle);
    fireEvent.click(screen.getByRole("button", { name: "Previous turn" }));
    fireEvent.click(screen.getByRole("button", { name: "Next turn" }));
    fireEvent.click(screen.getByRole("button", { name: "Turn 7: Question 7" }));
    expect(onJump.mock.calls).toEqual([[2], [4], [6]]);
  });

  it("marks the current turn and moves between marks with the arrow keys", () => {
    mount(middle);
    const current = screen.getByRole("button", { name: "Turn 4: Question 4" });
    expect(current.getAttribute("aria-current")).toBe("true");
    expect(current.tabIndex).toBe(0);
    act(() => current.focus());
    fireEvent.keyDown(current, { key: "ArrowDown" });
    const next = screen.getByRole("button", { name: "Turn 5: Question 5" });
    expect(document.activeElement).toBe(next);
    expect(next.tabIndex).toBe(0);
    expect(current.tabIndex).toBe(-1);
  });

  it("does nothing past either end, and loads earlier turns when there are some", () => {
    const onEarlier = vi.fn();
    const onJump = mount({ row: 0, inside: false, atEnd: true }, { onEarlier });
    fireEvent.click(screen.getByRole("button", { name: "Next turn" }));
    fireEvent.click(screen.getByRole("button", { name: "Load earlier turns" }));
    expect(onJump).not.toHaveBeenCalled();
    expect(onEarlier).toHaveBeenCalledTimes(1);
  });

  it("gives a phone the buttons alone, and only away from the end", () => {
    mount(middle, { compact: true });
    expect(screen.getAllByRole("button")).toHaveLength(2);
    cleanup();
    mount({ row: 3, inside: false, atEnd: true }, { compact: true });
    expect(screen.queryByRole("navigation")).toBeNull();
  });

  it("draws only the marks a window has room for", () => {
    expect(marksThatFit(800)).toBe(48);
    expect(marksThatFit(300)).toBe(15);
    expect(marksThatFit(180)).toBe(0);
  });
});
