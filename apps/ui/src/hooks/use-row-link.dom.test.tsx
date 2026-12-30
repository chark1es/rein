// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConnectionSnapshot } from "@/lib/client/types";
import { emptySlice, getState, store } from "@/lib/store/appStore";
import { useRowLink } from "./use-row-link";

const LAPTOP = "machine:laptop";
const initial = getState();
/** How often each row was drawn. */
const draws = new Map<string, number>();

function Row({ id, running = true }: { id: string; running?: boolean }) {
  draws.set(id, (draws.get(id) ?? 0) + 1);
  return <output data-testid={id}>{useRowLink(id, running)}</output>;
}

/** The laptop, in the background, reports a new link state. */
function laptop(status: ConnectionSnapshot["status"]): void {
  act(() => {
    const state = getState();
    const slice = state.elsewhere[LAPTOP] ?? emptySlice();
    const downSince = status === "online" ? null : (slice.connection.downSince ?? Date.now());
    store.setState({
      ...state,
      elsewhere: {
        ...state.elsewhere,
        [LAPTOP]: { ...slice, connection: { ...slice.connection, status, downSince } },
      },
    });
  });
}

const word = (id: string) => document.querySelector(`[data-testid="${id}"]`)?.textContent;
const pass = (ms: number) => act(() => vi.advanceTimersByTime(ms));

beforeEach(() => {
  vi.useFakeTimers();
  store.setState({
    ...initial,
    focus: "local",
    connection: { ...initial.connection, status: "online" },
  });
  laptop("online");
  render(
    <>
      <Row id="here" />
      <Row id={`there@@${LAPTOP}`} />
      <Row id={`idle@@${LAPTOP}`} running={false} />
    </>,
  );
  draws.clear();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  store.setState(initial);
});

describe("a running row's link to its computer", () => {
  const there = `there@@${LAPTOP}`;

  it("says nothing of a drop shorter than three seconds", () => {
    laptop("degraded");
    pass(2_900);
    expect(word(there)).toBe("up");
    laptop("online");
    pass(10_000);
    expect(word(there)).toBe("up");
    expect([...draws]).toEqual([]);
  });

  it("redraws only the running rows of the computer that went away", () => {
    laptop("degraded");
    // Dialing again is the same drop, not a new one with its own three seconds.
    pass(2_000);
    laptop("connecting");
    pass(1_000);
    expect(word(there)).toBe("reconnecting");
    laptop("offline");
    expect(word(there)).toBe("offline");
    // Each new try is no news: the word stays until the computer answers.
    laptop("connecting");
    expect(word(there)).toBe("offline");
    expect([...draws.keys()]).toEqual([there]);
    laptop("online");
    expect(word(there)).toBe("up");
  });

  it("says a computer it gave up on is offline at once", () => {
    laptop("offline");
    expect(word(there)).toBe("offline");
    expect(word("here")).toBe("up");
  });
});
