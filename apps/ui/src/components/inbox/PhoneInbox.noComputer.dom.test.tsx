// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { drafts } from "@/lib/drafts";
import { getState, store } from "@/lib/store/appStore";
import { endRefusals, noteLeft } from "@/lib/store/refusals";
import { installPopupStubs } from "@/test/popups";
import { threadSummary } from "@/test/threadSummary";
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

  it("still offers what was written for the last computer, which left the account", () => {
    store.setState({
      ...getState(),
      noComputer: true,
      focus: null,
      loadingThreads: false,
      ui: { ...getState().ui, route: { kind: "inbox" } },
    });
    drafts.writeThreadDraft("host_atlas", "t_1", "Use the other API");
    drafts.flush();
    noteLeft(() => true, [{ target: "machine:m_atlas", name: "atlas", host: "host_atlas" }]);
    render(<PhoneInbox />);
    expect(screen.getByRole("heading", { name: "No computer connected" })).toBeTruthy();
    expect(screen.getByText("atlas is no longer in your account")).toBeTruthy();
    expect(screen.getByRole("button", { name: "1 unsent" })).toBeTruthy();
    drafts.clearThreadDraft("host_atlas", "t_1");
    endRefusals(() => true);
  });

  it("leaves an automatic reconnect to the shell icon", () => {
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
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByRole("button", { name: "Retry now" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "No computer connected" })).toBeNull();
  });

  it("keeps saved threads visible during the first connection", () => {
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
      threads: {
        saved: threadSummary({
          thread_id: "saved",
          title: "Cached conversation",
          host: "host_atlas",
          pinned: true,
        }),
      },
      savedData: { savedAt: new Date(2026, 11, 6, 13, 58).getTime(), hostKey: "h" },
    });
    render(<PhoneInbox />);
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.getByText("Cached conversation")).toBeTruthy();
  });
});
