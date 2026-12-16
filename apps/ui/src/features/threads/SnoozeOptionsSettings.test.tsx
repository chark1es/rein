// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SnoozePresetSetting, ThreadLifecycleSettings } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({
  request: vi.fn(),
  lifecycle: 2,
}));

const client = vi.hoisted(() => ({ request: (body: unknown) => mock.request(body) }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  // One computer, in front: Settings reaches it through the scope (ADR-159).
  clientFor: () => client,
  connectedMachines: () => ["local"],
  sliceFor: () => ({
    connection: { status: "online" },
    threadLifecycle: mock.lifecycle,
    daemonMachineId: null,
  }),
  getState: () => ({ focus: "local" }),
  pushToast: vi.fn(),
  noteContinueAfterRestart: vi.fn(),
  threadLifecycleSupported: (state: { threadLifecycle: number }) => state.threadLifecycle >= 2,
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      connection: { status: "online" },
      threadLifecycle: mock.lifecycle,
      focus: "local",
      machines: {},
    }),
}));

import { resetScopedResourcesForTests } from "@/features/settingsScope/resource";
import {
  currentSnoozePresets,
  loadLifecycleSettings,
  resetLifecycleSettingsForTests,
  saveLifecycleSettings,
} from "@/features/threads/lifecycleSettings";
import { DEFAULT_SNOOZE_PRESETS } from "@/lib/snooze";
import { SnoozeOptionsSettings } from "./SnoozeOptionsSettings";

await ensureNamespaces(["settings"]);

const base = { auto_settle_after_days: 7, settle_on_merge: true, keep_pull_requests: false };
let stored: ThreadLifecycleSettings;

beforeEach(() => {
  resetLifecycleSettingsForTests();
  resetScopedResourcesForTests();
  mock.lifecycle = 2;
  stored = { ...base, snooze_presets: [...DEFAULT_SNOOZE_PRESETS] };
  mock.request.mockReset();
  mock.request.mockImplementation(
    async (body: { type: string; settings?: ThreadLifecycleSettings }) => {
      if (body.type === "get_thread_lifecycle_settings") {
        return { type: "thread_lifecycle_settings", settings: stored };
      }
      if (body.type === "set_thread_lifecycle_settings" && body.settings) {
        // The daemon keeps the stored options when a save leaves them out.
        const kept = body.settings.snooze_presets ?? stored.snooze_presets;
        stored = { ...body.settings, ...(kept ? { snooze_presets: kept } : {}) };
        return { type: "thread_lifecycle_settings", settings: stored };
      }
      throw new Error(`unexpected request ${body.type}`);
    },
  );
});

afterEach(() => cleanup());

const saved = () =>
  mock.request.mock.calls
    .map((call) => call[0] as { type: string; settings?: ThreadLifecycleSettings })
    .filter((body) => body.type === "set_thread_lifecycle_settings")
    .map((body) => body.settings?.snooze_presets);

describe("snooze options in the daemon's thread settings", () => {
  it("round-trips the options and keeps them through an auto-settle save", async () => {
    await loadLifecycleSettings();
    expect(currentSnoozePresets()).toEqual(DEFAULT_SNOOZE_PRESETS);
    const mine: SnoozePresetSetting[] = [{ kind: "after", minutes: 30 }];
    await saveLifecycleSettings({ snooze_presets: mine }, "snooze");
    expect(currentSnoozePresets()).toEqual(mine);
    await saveLifecycleSettings({ auto_settle_after_days: 3 });
    expect(stored.snooze_presets).toEqual(mine);
    expect(currentSnoozePresets()).toEqual(mine);
  });

  it("falls back to T3's defaults for a daemon that stores no options", async () => {
    stored = { ...base };
    await loadLifecycleSettings();
    expect(currentSnoozePresets()).toEqual(DEFAULT_SNOOZE_PRESETS);
  });
});

describe("Settings → Threads → Snooze options", () => {
  it("lists each option with what the menu will show, and removes one", async () => {
    render(<SnoozeOptionsSettings />);
    const rows = await screen.findAllByRole("group", { name: /^Snooze option \d$/ });
    expect(rows).toHaveLength(5);
    expect(screen.queryByText(/^Menu now: /)).toBeNull();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Remove snooze option 1" }));
    });
    await waitFor(() => expect(saved()).toEqual([DEFAULT_SNOOZE_PRESETS.slice(1)]));
    expect(screen.getAllByRole("group", { name: /^Snooze option \d$/ })).toHaveLength(4);
    // The list now differs from the defaults, so it can be reset.
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Reset to defaults" }));
    });
    await waitFor(() => expect(saved()).toHaveLength(2));
    expect(new Set(saved()[1]?.map((preset) => JSON.stringify(preset)))).toEqual(
      new Set(DEFAULT_SNOOZE_PRESETS.map((preset) => JSON.stringify(preset))),
    );
  });

  it("adds the next unused option and stops at eight", async () => {
    stored = { ...base, snooze_presets: [{ kind: "after", minutes: 60 }] };
    render(<SnoozeOptionsSettings />);
    const add = await screen.findByRole("button", { name: "Add option" });
    await act(async () => {
      fireEvent.click(add);
    });
    // In 1 hour is taken, so the next default is offered.
    await waitFor(() =>
      expect(saved().at(-1)).toEqual([
        { kind: "after", minutes: 60 },
        { kind: "after", minutes: 180 },
      ]),
    );
    stored = {
      ...base,
      snooze_presets: Array.from({ length: 8 }, (_, index) => ({
        kind: "after" as const,
        minutes: index + 1,
      })),
    };
    cleanup();
    resetLifecycleSettingsForTests();
    resetScopedResourcesForTests();
    render(<SnoozeOptionsSettings />);
    expect(
      ((await screen.findByRole("button", { name: "Add option" })) as HTMLButtonElement).disabled,
    ).toBe(true);
    expect(screen.getByText("Up to 8 options")).toBeTruthy();
  });

  it("adds an option straight into its place, and leaving the list moves nothing", async () => {
    stored = {
      ...base,
      snooze_presets: [
        { kind: "after", minutes: 60 },
        { kind: "at", day: "tomorrow", time: "09:00" },
      ],
    };
    render(<SnoozeOptionsSettings />);
    await act(async () => {
      fireEvent.click(await screen.findByRole("button", { name: "Add option" }));
    });
    const placed = [
      { kind: "after", minutes: 60 },
      { kind: "after", minutes: 180 },
      { kind: "at", day: "tomorrow", time: "09:00" },
    ];
    await waitFor(() => expect(saved().at(-1)).toEqual(placed));
    const amount = within(screen.getByRole("group", { name: "Snooze option 2" })).getByRole(
      "spinbutton",
      { name: "Amount" },
    ) as HTMLInputElement;
    expect(amount.value).toBe("3");
    amount.focus();
    await act(async () => {
      amount.blur();
    });
    expect(saved()).toHaveLength(1);
  });

  it("keeps rows still whatever the time: a long duration stays above tomorrow", async () => {
    // In 20 hours often wakes after tomorrow 09:00; the list order ignores that.
    stored = {
      ...base,
      snooze_presets: [
        { kind: "after", minutes: 20 * 60 },
        { kind: "at", day: "tomorrow", time: "09:00" },
      ],
    };
    render(<SnoozeOptionsSettings />);
    const row = await screen.findByRole("group", { name: "Snooze option 1" });
    const amount = within(row).getByRole("spinbutton", { name: "Amount" }) as HTMLInputElement;
    amount.focus();
    await act(async () => {
      amount.blur();
    });
    expect(saved()).toEqual([]);
  });

  it("saves a typed duration on Enter, in the row's unit", async () => {
    stored = { ...base, snooze_presets: [{ kind: "after", minutes: 120 }] };
    render(<SnoozeOptionsSettings />);
    const row = await screen.findByRole("group", { name: "Snooze option 1" });
    const amount = within(row).getByRole("spinbutton", { name: "Amount" }) as HTMLInputElement;
    expect(amount.value).toBe("2");
    fireEvent.change(amount, { target: { value: "5" } });
    await act(async () => {
      fireEvent.keyDown(amount, { key: "Enter" });
    });
    await waitFor(() => expect(saved().at(-1)).toEqual([{ kind: "after", minutes: 300 }]));
  });

  it("keeps a duration typed just before focus leaves the list, then sorts", async () => {
    // Stored out of order: the list sorts only once focus leaves it.
    stored = {
      ...base,
      snooze_presets: [
        { kind: "after", minutes: 600 },
        { kind: "after", minutes: 120 },
      ],
    };
    render(<SnoozeOptionsSettings />);
    const row = await screen.findByRole("group", { name: "Snooze option 1" });
    const amount = within(row).getByRole("spinbutton", { name: "Amount" }) as HTMLInputElement;
    expect(amount.value).toBe("10");
    amount.focus();
    fireEvent.change(amount, { target: { value: "1" } });
    // One blur both commits the typed hour and leaves the list.
    await act(async () => {
      amount.blur();
    });
    await waitFor(() =>
      expect(saved().at(-1)).toEqual([
        { kind: "after", minutes: 60 },
        { kind: "after", minutes: 120 },
      ]),
    );
    expect(stored.snooze_presets).toEqual([
      { kind: "after", minutes: 60 },
      { kind: "after", minutes: 120 },
    ]);
  });

  it("sorts an out-of-order list once focus leaves it", async () => {
    stored = {
      ...base,
      snooze_presets: [
        { kind: "after", minutes: 600 },
        { kind: "after", minutes: 120 },
      ],
    };
    render(<SnoozeOptionsSettings />);
    const row = await screen.findByRole("group", { name: "Snooze option 1" });
    const amount = within(row).getByRole("spinbutton", { name: "Amount" }) as HTMLInputElement;
    amount.focus();
    await act(async () => {
      amount.blur();
    });
    await waitFor(() =>
      expect(saved().at(-1)).toEqual([
        { kind: "after", minutes: 120 },
        { kind: "after", minutes: 600 },
      ]),
    );
  });

  it("changes a set time", async () => {
    stored = { ...base, snooze_presets: [{ kind: "at", day: "tomorrow", time: "09:00" }] };
    render(<SnoozeOptionsSettings />);
    const time = (await screen.findByLabelText("Time")) as HTMLInputElement;
    await act(async () => {
      fireEvent.change(time, { target: { value: "07:15" } });
    });
    await waitFor(() =>
      expect(saved().at(-1)).toEqual([{ kind: "at", day: "tomorrow", time: "07:15" }]),
    );
  });

  it("says when every option is removed that menus offer only Custom", async () => {
    stored = { ...base, snooze_presets: [] };
    render(<SnoozeOptionsSettings />);
    expect(await screen.findByText("Menus offer only Custom…")).toBeTruthy();
  });

  it("asks for a daemon update when the daemon stores no options", async () => {
    stored = { ...base };
    render(<SnoozeOptionsSettings />);
    expect(
      await screen.findByText(/Update rein on this machine to choose the snooze/),
    ).toBeTruthy();
    mock.lifecycle = 1;
    cleanup();
    render(<SnoozeOptionsSettings />);
    expect(screen.getByText(/Update rein on this machine to choose the snooze/)).toBeTruthy();
  });
});
