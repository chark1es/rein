// @vitest-environment jsdom
import { act, cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import type { ConnectDevice } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const approveWaitingDevice = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock("./remoteStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./remoteStore")>()),
  approveWaitingDevice,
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
  // Long after the rows were there to be read.
  const later = performance.now() + 60_000;
  tap(later);
  expect(screen.queryByText(/phone/)).toBeNull();
  tap(later + 200);
  expect(screen.getByText(/stranger/)).toBeTruthy();
  tap(later + 2_000);
  expect(screen.queryByText(/stranger/)).toBeNull();
});

it("does not approve the device that moved up as the first one's time ran out", () => {
  const now = vi.spyOn(performance, "now");
  try {
    const waits = (...ids: string[]) =>
      remoteStore.setState({
        ...initial,
        phase: "signed_in",
        user: { id: "user_2" } as never,
        devices: [],
        waiting: ids.map((id, index) => ({
          device_id: id,
          code: "123456",
          expires_at: new Date(Date.now() + (index + 1) * 600_000).toISOString(),
        })) as never,
      });
    now.mockReturnValue(1_000);
    waits("first", "second");
    render(<NewDeviceNotice />);
    // Both have been there for a while; the second takes the first one's place.
    now.mockReturnValue(100_000);
    act(() => waits("second"));
    const tap = (at: number) =>
      act(() => {
        const button = screen.getByRole("button", { name: "Approve" });
        const where = { pointerId: 7, clientX: 700, clientY: 400, detail: 1 };
        for (const make of [createEvent.pointerDown, createEvent.pointerUp, createEvent.click]) {
          const event = make(button, where);
          Object.defineProperty(event, "timeStamp", { value: at });
          fireEvent(button, event);
        }
      });
    tap(100_050);
    expect(approveWaitingDevice).not.toHaveBeenCalled();
    tap(105_000);
    expect(approveWaitingDevice).toHaveBeenCalledExactlyOnceWith("second");
  } finally {
    now.mockRestore();
  }
});
