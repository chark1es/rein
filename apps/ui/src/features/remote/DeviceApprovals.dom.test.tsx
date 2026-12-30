// @vitest-environment jsdom
import { act, cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import type { ConnectDevice } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

vi.mock("./remoteStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./remoteStore")>()),
  refresh: vi.fn(async () => undefined),
}));

import { NewDeviceNotice } from "./DeviceApprovals";
import { markDevicesSeen } from "./deviceApprovalRules";
import { remoteStore } from "./remoteStore";

const initial = remoteStore.getState();
const device = (id: string, day: number) =>
  ({ id, name: id, created_at: `2026-12-0${day}T10:00:00.000Z` }) as unknown as ConnectDevice;

beforeAll(() => ensureNamespaces(["shell", "common"]));
afterEach(() => {
  cleanup();
  remoteStore.setState(initial);
  window.localStorage.clear();
});

it("does not call the next new device known by a double click on the first", () => {
  markDevicesSeen("user_1", 1);
  remoteStore.setState({
    ...initial,
    phase: "signed_in",
    user: { id: "user_1" } as never,
    devices: [device("phone", 1), device("stranger", 2)],
    waiting: [],
  });
  render(<NewDeviceNotice />);
  const tap = (at: number) =>
    act(() => {
      const button = screen.getAllByRole("button", { name: "It's me" })[0] as HTMLElement;
      const where = { pointerId: 6, clientX: 300, clientY: 40, detail: 1 };
      for (const make of [createEvent.pointerDown, createEvent.pointerUp, createEvent.click]) {
        const event = make(button, where);
        Object.defineProperty(event, "timeStamp", { value: at });
        fireEvent(button, event);
      }
    });
  tap(1_000);
  expect(screen.queryByText(/phone/)).toBeNull();
  tap(1_200);
  expect(screen.getByText(/stranger/)).toBeTruthy();
  tap(3_000);
  expect(screen.queryByText(/stranger/)).toBeNull();
});
