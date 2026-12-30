// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { saveMemorySettings } from "@/features/memory/changes";
import { MemoryPage } from "@/features/memory/MemoryPage";
import {
  applyMemoryEvent,
  resetMemoryStoreForTests,
  setMemoryRequesterForTests,
} from "@/features/memory/store";
import type { ResponseBody } from "@/gen";
import { useKeyboardShortcuts } from "@/hooks/use-keyboard-shortcuts";
import { ReinRequestError } from "@/lib/client/errors";
import { MockMemory } from "@/lib/client/mockMemory";
import { ensureNamespaces } from "@/lib/i18n";
import type { Route } from "@/lib/router";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { Sidebar } from "./Sidebar";

await ensureNamespaces(["memory", "thread"]);

beforeAll(installPopupStubs);

/** Labs → Memory on, against the mock daemon's memory. */
async function memoryOn(): Promise<void> {
  const backend = new MockMemory();
  setMemoryRequesterForTests(
    (request) =>
      new Promise<ResponseBody>((resolve, reject) => {
        backend.handle(request, {
          ok: resolve,
          err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
          transient: (event) => queueMicrotask(() => applyMemoryEvent(event)),
          threadTitle: () => null,
        });
      }),
  );
  await act(async () => {
    await saveMemorySettings({ enabled: true });
  });
}

function goTo(route: Route): void {
  store.setState({ ...getState(), ui: { ...getState().ui, route } });
}

const memoryRoute = (path: string): Route => ({ kind: "placeholder", surface: "memory", path });

beforeEach(async () => {
  resetMemoryStoreForTests();
  await memoryOn();
});

afterEach(() => {
  cleanup();
  setMemoryRequesterForTests(null);
  resetMemoryStoreForTests();
  goTo({ kind: "inbox" });
});

describe("Memory has no button of its own (ADR-166)", () => {
  it("leaves the sidebar footer without a Memory button while memory is on", () => {
    goTo({ kind: "inbox" });
    const { container } = render(<Sidebar />);
    const footer = container.querySelector(".q-side-ft") as HTMLElement;
    expect(within(footer).getByRole("button", { name: "Settings" })).toBeTruthy();
    expect(within(footer).queryByRole("button", { name: "Memory" })).toBeNull();
  });

  for (const path of ["/memory", "/memory/mem_1"]) {
    it(`shows the Settings sidebar with Memory current on ${path}`, () => {
      goTo(memoryRoute(path));
      const { container } = render(<Sidebar />);
      expect(container.querySelector(".q-set-side")).toBeTruthy();
      const current = Array.from(
        container.querySelectorAll(".q-set-side .q-nav[aria-current='page']"),
      );
      expect(current.map((node) => node.textContent)).toEqual(["Memory"]);
      // Memory takes Hosts' place as current, not alongside it.
      expect(screen.getByRole("button", { name: /^Hosts/ }).getAttribute("aria-current")).toBe(
        null,
      );
    });
  }
});

function Shortcuts() {
  useKeyboardShortcuts();
  return null;
}

describe("Esc on a memory page", () => {
  it("closes it like any Settings page", () => {
    goTo(memoryRoute("/memory"));
    render(<Shortcuts />);
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(getState().ui.route).toEqual({ kind: "inbox" });
  });

  it("closes an open editor first and leaves the page where it is", async () => {
    goTo(memoryRoute("/memory"));
    render(
      <>
        <Shortcuts />
        <MemoryPage path="/memory" />
      </>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "New memory" }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(getState().ui.route).toEqual(memoryRoute("/memory"));
  });
});
