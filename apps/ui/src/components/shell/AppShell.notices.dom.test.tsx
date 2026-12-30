// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, expect, it, vi } from "vitest";

import { installPopupStubs } from "@/test/popups";

/*
 * What arrives by itself never moves what is there (ADR-299): the connection
 * floats over the pane instead of taking a row above it, and the sidebar's own
 * notice sits under the list, where only the list's end gives way.
 */
vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const client = new Proxy(
    { request: () => new Promise(() => undefined) },
    {
      get: (target, key) =>
        key in target ? target[key as keyof typeof target] : () => () => undefined,
    },
  );
  return { ...actual, getClient: () => client };
});

import "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { AppShell } from "./AppShell";

const initial = getState();
beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
});

function shell(status: "degraded" | "offline", threadsError: Error | null = null) {
  store.setState({
    ...getState(),
    loadingThreads: false,
    threadsError,
    connection: {
      ...getState().connection,
      status,
      attempt: 4,
      lastConnectedAt: Date.now() - 120_000,
      downSince: Date.now() - 60_000,
    },
    ui: {
      ...getState().ui,
      route: { kind: "inbox" },
      layout: { ...getState().ui.layout, sidebarOpen: true },
    },
  } as never);
  render(<AppShell />);
}

it("floats the connection over the pane, never above it", () => {
  shell("degraded");
  const card = document.querySelector(".q-conn");
  expect(card).not.toBeNull();
  // A direct child: the native browser page hides under the cards it finds there.
  expect(card?.parentElement?.classList.contains("q-notice-float")).toBe(true);
  expect(document.querySelector("[data-slot='resizable-panel'] > .q-conn")).toBeNull();
});

it("keeps the sidebar's notice under the thread list", () => {
  shell("offline", new Error("no answer"));
  const list = document.querySelector(".q-side-list");
  const notice = screen.getByRole("button", { name: "Retry" }).closest(".q-side-banner");
  expect(list && notice).toBeTruthy();
  expect(
    (list as Element).compareDocumentPosition(notice as Element) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
});
