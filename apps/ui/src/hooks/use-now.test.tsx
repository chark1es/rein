// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { nextSnoozeWake, useClockText, useInboxNow } from "./use-now";

const START = Date.parse("2026-01-01T12:00:00.000Z");
const at = (seconds: number) => new Date(START + seconds * 1000).toISOString();

describe("nextSnoozeWake", () => {
  it("is the earliest snooze still ahead", () => {
    expect(
      nextSnoozeWake(
        [{ snoozed_until: at(-5) }, { snoozed_until: at(40) }, { snoozed_until: at(10) }, {}],
        START,
      ),
    ).toBe(START + 10_000);
    expect(nextSnoozeWake([{ snoozed_until: null }, { snoozed_until: at(-1) }], START)).toBeNull();
  });
});

function Clock({ threads }: { threads: { snoozed_until: string | null }[] }) {
  return <output>{useInboxNow(threads)}</output>;
}
const shown = () => Number(document.querySelector("output")?.textContent);

describe("useInboxNow", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(START);
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("advances the moment a snooze wakes, not at the next 30-second tick", () => {
    render(<Clock threads={[{ snoozed_until: at(5) }, { snoozed_until: at(12) }]} />);
    expect(shown()).toBe(START);
    act(() => vi.advanceTimersByTime(5_000));
    expect(shown()).toBeGreaterThanOrEqual(START + 5_000);
    act(() => vi.advanceTimersByTime(7_000));
    expect(shown()).toBeGreaterThanOrEqual(START + 12_000);
  });

  it("still ticks every 30 seconds with nothing snoozed", () => {
    render(<Clock threads={[]} />);
    act(() => vi.advanceTimersByTime(29_000));
    expect(shown()).toBe(START);
    act(() => vi.advanceTimersByTime(1_000));
    expect(shown()).toBe(START + 30_000);
  });
});

let draws = 0;
function Minutes() {
  draws += 1;
  return <output>{useClockText((now) => `${Math.floor((now - START) / 60_000)}m`)}</output>;
}

describe("useClockText", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(START);
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("draws a label again only when its words change", () => {
    render(<Minutes />);
    draws = 0;
    act(() => vi.advanceTimersByTime(30_000));
    expect(draws).toBe(0);
    act(() => vi.advanceTimersByTime(30_000));
    expect(document.querySelector("output")?.textContent).toBe("1m");
    expect(draws).toBe(1);
  });

  it("runs one timer for every label, and none once they are gone", () => {
    const { unmount } = render(
      <>
        <Minutes />
        <Minutes />
        <Minutes />
      </>,
    );
    expect(vi.getTimerCount()).toBe(1);
    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("says the present time after the last label had gone for a while", () => {
    render(<Minutes />).unmount();
    vi.advanceTimersByTime(10 * 60_000);
    render(<Minutes />);
    expect(document.querySelector("output")?.textContent).toBe("10m");
  });
});
