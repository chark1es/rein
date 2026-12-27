// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { resetHostLoadsForTests, setHostLoad } from "@/features/hostLoad/hostLoadStore";
import { setLocalePreference } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { PhoneInbox } from "./PhoneInbox";

const initial = getState();

beforeAll(async () => {
  installPopupStubs();
  await setLocalePreference("en");
});
afterEach(() => {
  cleanup();
  act(() => resetHostLoadsForTests());
  store.setState(initial);
});

describe("the phone inbox's load pill (ADR-140)", () => {
  it("sits under the list, not over its last rows", async () => {
    store.setState({
      ...getState(),
      noComputer: false,
      loadingThreads: false,
      ui: { ...getState().ui, route: { kind: "inbox" } },
    });
    act(() =>
      setHostLoad("local", {
        memory: "severe",
        disk: "none",
        cpu: "none",
        since: { memory: "2026-12-14T15:00:00Z" },
        memory_available_bytes: 640 * 1024 ** 2,
        agents: [],
        agents_by: "memory",
      }),
    );
    const { container } = render(<PhoneInbox />);
    const pill = await screen.findByRole("button", { name: /Almost out of memory/ });
    const scroller = container.querySelector(".q-ph-body");
    expect(scroller).not.toBeNull();
    // Outside the scrolling list, the pill takes its own height from it
    // instead of floating over the Settled row. New thread floats in the
    // list's box, so it is never over the pill either.
    const room = container.querySelector(".q-ph-fab-room");
    expect(room?.contains(scroller)).toBe(true);
    expect(room?.contains(screen.getByRole("button", { name: "New thread" }))).toBe(true);
    expect(room?.contains(pill)).toBe(false);
    expect(pill.closest(".q-load-pill-row")?.previousElementSibling).toBe(room);
  });
});
