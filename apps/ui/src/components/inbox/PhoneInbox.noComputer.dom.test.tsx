// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { PhoneInbox } from "./PhoneInbox";

const initial = getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
});

describe("the phone home with no computer (ADR-083)", () => {
  it("is an empty state with one way forward, not an error", () => {
    store.setState({
      ...getState(),
      noComputer: true,
      loadingThreads: false,
      connection: { ...getState().connection, status: "offline" },
      ui: { ...getState().ui, route: { kind: "inbox" } },
    });
    render(<PhoneInbox />);

    expect(screen.getByRole("heading", { name: "No computer connected" })).toBeTruthy();
    expect(
      screen.getByText(
        "Add a computer to see its threads here and start new ones from this phone.",
      ),
    ).toBeTruthy();
    // Not paired is not offline: no status line, no Reconnect, no alert.
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button", { name: "Reconnect" })).toBeNull();
    // Nothing to start a thread on yet.
    expect(screen.queryByRole("button", { name: "New thread" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Add a computer" }));
    expect(getState().ui.route).toEqual({ kind: "placeholder", surface: "add", path: "/add" });
  });

  it("says which computer it is reconnecting to once one is set", () => {
    store.setState({
      ...getState(),
      noComputer: false,
      loadingThreads: false,
      localHostId: "host_atlas",
      hosts: {
        host_atlas: {
          host_id: "host_atlas",
          name: "atlas",
        } as ReturnType<typeof getState>["hosts"][string],
      },
      // Down for a while: past the one-second grace (ADR-092).
      connection: {
        ...getState().connection,
        status: "degraded",
        attempt: 2,
        downSince: Date.now() - 5_000,
      },
      ui: { ...getState().ui, route: { kind: "inbox" } },
    });
    render(<PhoneInbox />);
    expect(screen.getByRole("status").textContent).toBe("Can't reach atlas, retrying");
    // A problem sits under the title, where there is room for its action.
    expect(screen.getByRole("status").closest(".q-ph-nav")).toBeNull();
    expect(screen.queryByRole("heading", { name: "No computer connected" })).toBeNull();
  });

  it("offers Retry now once the client stopped retrying", () => {
    store.setState({
      ...getState(),
      noComputer: false,
      loadingThreads: false,
      connection: { ...getState().connection, status: "offline" },
      ui: { ...getState().ui, route: { kind: "inbox" } },
    });
    render(<PhoneInbox />);
    expect(screen.getByRole("status").textContent).toBe("Can't reach your computer");
    expect(screen.getByRole("button", { name: "Retry now" })).toBeTruthy();
  });

  it("says the saved threads on screen are from the cache while it connects", () => {
    store.setState({
      ...getState(),
      noComputer: false,
      loadingThreads: false,
      localHostId: "host_atlas",
      hosts: {
        host_atlas: {
          host_id: "host_atlas",
          name: "atlas",
        } as ReturnType<typeof getState>["hosts"][string],
      },
      connection: { ...getState().connection, status: "connecting", attempt: 0, downSince: null },
      ui: { ...getState().ui, route: { kind: "inbox" } },
      // P6's field (ADR-094); absent from stores that predate it.
      ...({
        savedData: { savedAt: new Date(2026, 11, 6, 13, 58).getTime(), hostKey: "h" },
      } as object),
    });
    render(<PhoneInbox />);
    expect(screen.getByRole("status").textContent).toBe(
      "Connecting to atlas, showing saved threads from 13:58",
    );
    // In the nav bar, whose height is fixed: connecting a moment later does
    // not move the list under the reader's thumb.
    expect(screen.getByRole("status").closest(".q-ph-nav")).not.toBeNull();
  });
});
