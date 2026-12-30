// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const actions = vi.hoisted(() => ({
  snoozeThread: vi.fn(async () => true),
  runBulkThreadAction: vi.fn(async () => new Set<string>()),
  navigate: vi.fn(),
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  ...actions,
}));

import { closeCustomSnooze, openCustomSnooze } from "@/features/threads/customSnooze";
import { ensureNamespaces } from "@/lib/i18n";
import { CustomSnoozeDialog } from "./CustomSnoozeDialog";

await ensureNamespaces(["dialogs"]);

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"] });
  // Wednesday 2026-12-02 10:00 local.
  vi.setSystemTime(new Date(2026, 11, 2, 10, 0, 0, 0));
  actions.snoozeThread.mockClear();
  actions.runBulkThreadAction.mockClear();
  actions.navigate.mockClear();
});

afterEach(() => {
  act(() => closeCustomSnooze());
  cleanup();
  vi.useRealTimers();
});

describe("Custom snooze", () => {
  it("snoozes until a local date and time, starting an hour ahead", async () => {
    render(<CustomSnoozeDialog />);
    expect(screen.queryByRole("dialog")).toBeNull();
    act(() => openCustomSnooze(["th_1"]));
    const date = screen.getByLabelText("Date") as HTMLInputElement;
    const time = screen.getByLabelText("Time") as HTMLInputElement;
    expect(date.value).toBe("2026-12-02");
    expect(time.value).toBe("11:00");
    fireEvent.change(date, { target: { value: "2026-12-04" } });
    fireEvent.change(time, { target: { value: "07:30" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
    });
    expect(actions.snoozeThread).toHaveBeenCalledWith(
      "th_1",
      new Date(2026, 11, 4, 7, 30).toISOString(),
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("snoozes several picked threads in one bulk action, each on its own computer (ADR-146)", async () => {
    render(<CustomSnoozeDialog />);
    act(() => openCustomSnooze(["th_1", "th_2@@machine:m_laptop"]));
    fireEvent.change(screen.getByLabelText("Date"), { target: { value: "2026-12-04" } });
    fireEvent.change(screen.getByLabelText("Time"), { target: { value: "07:30" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
    });
    expect(actions.snoozeThread).not.toHaveBeenCalled();
    expect(actions.runBulkThreadAction).toHaveBeenCalledWith(
      "snooze",
      ["th_1", "th_2@@machine:m_laptop"],
      { until: new Date(2026, 11, 4, 7, 30).toISOString() },
    );
  });

  it("refuses a time in the past and says why", async () => {
    render(<CustomSnoozeDialog />);
    act(() => openCustomSnooze(["th_1"]));
    fireEvent.change(screen.getByLabelText("Time"), { target: { value: "09:00" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
    });
    expect(actions.snoozeThread).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toMatch(/future/);
  });

  it("snoozes for a duration that starts when it is confirmed", async () => {
    render(<CustomSnoozeDialog />);
    act(() => openCustomSnooze(["th_1"]));
    fireEvent.click(screen.getByRole("radio", { name: "Duration" }));
    const amount = screen.getByLabelText("Snooze for") as HTMLInputElement;
    expect(amount.value).toBe("2");
    fireEvent.change(amount, { target: { value: "45" } });
    // Default unit is hours; ten minutes pass before the person confirms.
    vi.setSystemTime(new Date(2026, 11, 2, 10, 10, 0, 0));
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
    });
    const confirmed = new Date(2026, 11, 2, 10, 10).getTime();
    expect(actions.snoozeThread).toHaveBeenCalledWith(
      "th_1",
      new Date(confirmed + 45 * 3_600_000).toISOString(),
    );
  });

  it("refuses a zero duration", async () => {
    render(<CustomSnoozeDialog />);
    act(() => openCustomSnooze(["th_1"]));
    fireEvent.click(screen.getByRole("radio", { name: "Duration" }));
    fireEvent.change(screen.getByLabelText("Snooze for"), { target: { value: "0" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
    });
    expect(actions.snoozeThread).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toMatch(/greater than zero/);
  });

  it("goes to Settings → Threads to edit the options", async () => {
    render(<CustomSnoozeDialog />);
    act(() => openCustomSnooze(["th_1"]));
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Edit snooze options" }));
    });
    expect(actions.navigate).toHaveBeenCalledWith(
      expect.objectContaining({ path: "/settings/threads" }),
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});
