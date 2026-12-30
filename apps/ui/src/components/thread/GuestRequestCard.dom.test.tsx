// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

const guest = vi.hoisted(() => ({
  send: vi.fn(async () => true),
  dismiss: vi.fn(async () => true),
}));
vi.mock("@/features/guest/guestStore", async (original) => ({
  ...(await original<typeof import("@/features/guest/guestStore")>()),
  sendGuestRequest: guest.send,
  dismissGuestRequest: guest.dismiss,
}));

import type { GuestRequest } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { createThreadLog } from "@/lib/store/projection";
import { GuestRequestCard } from "./GuestRequestCard";

await ensureNamespaces(["thread"]);

const initial = getState();
const waiting = (...ids: string[]) =>
  act(() => {
    const guestRequests = ids.map(
      (id) =>
        ({
          request_id: id,
          text: `From ${id}`,
          created_at: "2026-01-01T00:00:00Z",
        }) as GuestRequest,
    );
    store.setState({
      ...getState(),
      logs: { t1: { ...createThreadLog(), loaded: true, guestRequests } },
    });
  });
const first = (name: string) => screen.getAllByRole("button", { name })[0] as HTMLElement;

afterEach(() => {
  cleanup();
  guest.send.mockClear();
  guest.dismiss.mockClear();
  store.setState(initial);
});

it.each([
  ["Send", guest.send],
  ["Dismiss", guest.dismiss],
])("%s never goes to the message that moved up under the finger", (name, sent) => {
  waiting("g1", "g2");
  render(<GuestRequestCard threadId="t1" />);
  fireEvent.pointerDown(first(name));
  // Another window answers the first one.
  waiting("g2");
  fireEvent.click(first(name), { detail: 1 });
  expect(sent).not.toHaveBeenCalled();
  fireEvent.pointerDown(first(name));
  fireEvent.click(first(name), { detail: 1 });
  expect(sent).toHaveBeenCalledExactlyOnceWith("t1", "g2");
});
