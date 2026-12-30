// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadLifecycleSettings } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({
  request: vi.fn(),
  lifecycle: 2,
  continueAfterRestart: null as boolean | null,
  noted: [] as Array<boolean | undefined>,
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
    continueAfterRestart: mock.continueAfterRestart,
    daemonMachineId: null,
  }),
  getState: () => ({ focus: "local" }),
  pushToast: vi.fn(),
  noteContinueAfterRestart: (enabled: boolean | undefined) => mock.noted.push(enabled),
  restartContinueSupported: (state: { continueAfterRestart: boolean | null }) =>
    state.continueAfterRestart !== null,
  threadLifecycleSupported: (state: { threadLifecycle: number }) => state.threadLifecycle >= 2,
  threadPullRequestSettleSupported: (state: { threadLifecycle: number }) =>
    state.threadLifecycle >= 4,
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      connection: { status: "online" },
      threadLifecycle: mock.lifecycle,
      continueAfterRestart: mock.continueAfterRestart,
      focus: "local",
      machines: {},
    }),
}));

import { resetScopedResourcesForTests } from "@/features/settingsScope/resource";
import { resetLifecycleSettingsForTests, wholeWithin } from "@/features/threads/lifecycleSettings";
import { coerceThreadSettings, getThreadSettings, setGroupByProject } from "./settings";
import {
  AutoSettleSettings,
  GroupByProjectSetting,
  KeepAwakeSettings,
  RestartSettings,
  SidebarThreadSettings,
  SubagentLimitSettings,
  SuggestionSettings,
} from "./ThreadSettings";

await ensureNamespaces(["settings"]);

let stored: ThreadLifecycleSettings;

beforeEach(() => {
  window.localStorage.clear();
  resetLifecycleSettingsForTests();
  resetScopedResourcesForTests();
  mock.lifecycle = 2;
  mock.continueAfterRestart = null;
  mock.noted = [];
  stored = { auto_settle_after_days: 7, settle_on_merge: true, keep_pull_requests: false };
  mock.request.mockReset();
  mock.request.mockImplementation(
    async (body: { type: string; settings?: ThreadLifecycleSettings }) => {
      if (body.type === "get_thread_lifecycle_settings") {
        return { type: "thread_lifecycle_settings", settings: stored };
      }
      if (body.type === "set_thread_lifecycle_settings" && body.settings) {
        stored = body.settings;
        return { type: "thread_lifecycle_settings", settings: stored };
      }
      throw new Error(`unexpected request ${body.type}`);
    },
  );
});

afterEach(() => {
  cleanup();
  setGroupByProject(false);
});

const sent = () =>
  mock.request.mock.calls
    .map((call) => call[0] as { type: string; settings?: ThreadLifecycleSettings })
    .filter((body) => body.type === "set_thread_lifecycle_settings")
    .map((body) => body.settings);

describe("Settings → Threads → Auto-settle", () => {
  it("shows the daemon's rules and saves a change to the day count", async () => {
    render(<AutoSettleSettings />);
    const days = (await screen.findByRole("spinbutton", {
      name: "Days before settling",
    })) as HTMLInputElement;
    expect(days.value).toBe("7");
    // A compact field beside "days", not a box across the control column.
    expect(days.classList.contains("q-input-num")).toBe(true);
    expect(days.style.width).toBe("");

    fireEvent.change(days, { target: { value: "14" } });
    await act(async () => {
      fireEvent.blur(days);
    });
    await waitFor(() =>
      expect(sent()).toEqual([
        { auto_settle_after_days: 14, settle_on_merge: true, keep_pull_requests: false },
      ]),
    );
    // The daemon's answer is what the page shows.
    expect(days.value).toBe("14");
  });

  it("never sends a Thread groups switch it did not change (ADR-145)", async () => {
    // Another device may have turned Thread groups on since this one read
    // the settings; an unrelated save leaves the stored switch alone.
    stored = { ...stored, thread_groups: false };
    render(<AutoSettleSettings />);
    const keep = await screen.findByRole("switch", { name: "Keep threads with a pull request" });
    await act(async () => {
      fireEvent.click(keep);
    });
    await waitFor(() => expect(sent().at(-1)?.keep_pull_requests).toBe(true));
    expect(sent().at(-1)).not.toHaveProperty("thread_groups");
  });

  it("refuses a day count outside 1 to 90 and puts the saved one back", async () => {
    render(<AutoSettleSettings />);
    const days = (await screen.findByRole("spinbutton", {
      name: "Days before settling",
    })) as HTMLInputElement;
    fireEvent.change(days, { target: { value: "120" } });
    await act(async () => {
      fireEvent.keyDown(days, { key: "Enter" });
    });
    expect(sent()).toEqual([]);
    expect(days.value).toBe("7");
  });

  it("turns inactivity settling off (Never) and back on at seven days", async () => {
    render(<AutoSettleSettings />);
    const toggle = await screen.findByRole("switch", { name: "Settle inactive threads" });
    await act(async () => {
      fireEvent.click(toggle);
    });
    await waitFor(() => expect(sent().at(-1)?.auto_settle_after_days).toBeNull());
    expect(screen.queryByRole("spinbutton", { name: "Days before settling" })).toBeNull();
    // Keep threads with a pull request only matters while inactivity settles.
    expect(screen.queryByRole("switch", { name: "Keep threads with a pull request" })).toBeNull();

    await act(async () => {
      fireEvent.click(screen.getByRole("switch", { name: "Settle inactive threads" }));
    });
    await waitFor(() => expect(sent().at(-1)?.auto_settle_after_days).toBe(7));
  });

  it("saves Keep threads with a pull request", async () => {
    render(<AutoSettleSettings />);
    const keep = await screen.findByRole("switch", { name: "Keep threads with a pull request" });
    await act(async () => {
      fireEvent.click(keep);
    });
    await waitFor(() => expect(sent().at(-1)?.keep_pull_requests).toBe(true));
  });

  it("shows and saves settling on a merged pull request on a daemon that does it", async () => {
    mock.lifecycle = 4;
    render(<AutoSettleSettings />);
    const merged = (await screen.findByRole("switch", {
      name: "Settle threads whose pull request merged",
    })) as HTMLElement;
    expect(merged.getAttribute("aria-checked")).toBe("true");
    expect(merged.hasAttribute("disabled")).toBe(false);
    expect(
      screen.getByText(/even with this off, as long as Settle inactive threads is on/),
    ).toBeTruthy();
    expect(screen.queryByText(/Not available yet/)).toBeNull();

    await act(async () => {
      fireEvent.click(merged);
    });
    await waitFor(() => expect(sent().at(-1)?.settle_on_merge).toBe(false));
    expect(
      screen
        .getByRole("switch", { name: "Settle threads whose pull request merged" })
        .getAttribute("aria-checked"),
    ).toBe("false");
  });

  it("keeps settling on a merge off and locked on a daemon that cannot do it", async () => {
    mock.lifecycle = 3;
    render(<AutoSettleSettings />);
    const merged = (await screen.findByRole("switch", {
      name: "Settle threads whose pull request merged",
    })) as HTMLElement;
    // The older daemon stores `true` but never acts on it.
    expect(merged.getAttribute("aria-checked")).toBe("false");
    expect(merged.hasAttribute("disabled") || merged.getAttribute("aria-disabled") === "true").toBe(
      true,
    );
    expect(screen.getByText(/Update rein on this machine to settle threads/)).toBeTruthy();
    await act(async () => {
      fireEvent.click(merged);
    });
    expect(sent()).toEqual([]);
  });

  it("asks an older daemon nothing and says to update it", () => {
    mock.lifecycle = 1;
    render(<AutoSettleSettings />);
    expect(mock.request).not.toHaveBeenCalled();
    expect(screen.getByText(/Update rein on this machine to change auto-settle/)).toBeTruthy();
  });
});

describe("per-device thread settings", () => {
  it("keeps the Working section on and unpin confirmation off by default", () => {
    expect(coerceThreadSettings(null)).toMatchObject({
      workingSection: true,
      confirmUnpin: false,
      groupByProject: false,
      openSections: { working: false, snoozed: false, settled: false },
    });
  });

  it("keeps defaults for missing or malformed fields", () => {
    expect(
      coerceThreadSettings({ workingSection: "no", openSections: { settled: true } }),
    ).toMatchObject({
      workingSection: true,
      openSections: { working: false, snoozed: false, settled: true },
    });
  });

  it("switches the Working section and unpin confirmation for this device", async () => {
    render(<SidebarThreadSettings />);
    await act(async () => {
      fireEvent.click(screen.getByRole("switch", { name: "Working section" }));
      fireEvent.click(screen.getByRole("switch", { name: "Confirm before unpinning" }));
    });
    expect(getThreadSettings()).toMatchObject({ workingSection: false, confirmUnpin: true });
    expect(window.localStorage.getItem("rein.threads")).toContain('"workingSection":false');
  });

  it("turns on grouping by project from Labs", async () => {
    render(<GroupByProjectSetting />);
    await act(async () => {
      fireEvent.click(screen.getByRole("switch", { name: "Group threads by project" }));
    });
    expect(getThreadSettings().groupByProject).toBe(true);
  });

  it("clamps typed day counts to whole days in range", () => {
    expect(wholeWithin(0, 1, 90)).toBeNull();
    expect(wholeWithin(91, 1, 90)).toBeNull();
    expect(wholeWithin(2.4, 1, 90)).toBe(2);
    expect(wholeWithin(Number.NaN, 1, 90)).toBeNull();
  });
});

describe("Settings → Threads → Suggestions", () => {
  it("asks for a newer daemon when the connected one has no suggestions", async () => {
    render(
      <>
        <AutoSettleSettings />
        <SuggestionSettings />
      </>,
    );
    expect(
      await screen.findByText("Update rein on this computer to get suggested prompts."),
    ).toBeTruthy();
    expect(screen.queryByRole("switch", { name: "Suggest next prompt" })).toBeNull();
  });

  it("shows the computer's switch and saves turning it off", async () => {
    stored = { ...stored, suggest_next_prompt: true };
    render(
      <>
        <AutoSettleSettings />
        <SuggestionSettings />
      </>,
    );
    const toggle = await screen.findByRole("switch", { name: "Suggest next prompt" });
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    // The note says which harness versions suggest.
    expect(screen.getByText(/Claude Code 2\.1\.341 or Codex 0\.165/)).toBeTruthy();
    await act(async () => {
      fireEvent.click(toggle);
    });
    await waitFor(() => expect(sent().at(-1)?.suggest_next_prompt).toBe(false));
    expect(toggle.getAttribute("aria-checked")).toBe("false");
  });
});

describe("Settings → Threads → Sleep", () => {
  it("offers no switch where the computer cannot be kept awake", async () => {
    render(<KeepAwakeSettings />);
    expect(await screen.findByText(/^rein can't keep .+ awake/)).toBeTruthy();
    expect(screen.queryByRole("switch")).toBeNull();
  });

  it("shows the computer's switch and saves turning it off", async () => {
    stored = { ...stored, keep_awake: true };
    render(<KeepAwakeSettings />);
    const toggle = await screen.findByRole("switch", {
      name: "Keep the computer awake while agents work",
    });
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    expect(screen.queryByText(/^rein can't keep/)).toBeNull();
    await act(async () => {
      fireEvent.click(toggle);
    });
    await waitFor(() => expect(sent().at(-1)?.keep_awake).toBe(false));
    expect(toggle.getAttribute("aria-checked")).toBe("false");
  });
});

describe("Settings → Threads → Subagents", () => {
  it("offers no control where the daemon predates the limit", async () => {
    render(<SubagentLimitSettings />);
    expect(await screen.findByText(/^Update rein on this computer to limit/)).toBeTruthy();
    expect(screen.queryByRole("switch")).toBeNull();
    expect(screen.queryByRole("spinbutton")).toBeNull();
  });

  it("starts without a limit, saves one, and turns it off again", async () => {
    stored = { ...stored, max_active_subagents: 0 };
    render(<SubagentLimitSettings />);
    const toggle = await screen.findByRole("switch", { name: "Limit subagents per thread" });
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    expect(screen.queryByRole("spinbutton")).toBeNull();
    await act(async () => {
      fireEvent.click(toggle);
    });
    await waitFor(() => expect(sent().at(-1)?.max_active_subagents).toBe(4));

    const count = await screen.findByRole("spinbutton", { name: "Subagents at once" });
    fireEvent.change(count, { target: { value: "2" } });
    await act(async () => {
      fireEvent.blur(count);
    });
    await waitFor(() => expect(sent().at(-1)?.max_active_subagents).toBe(2));
    // Outside the range nothing is saved, and the field goes back.
    fireEvent.change(count, { target: { value: "51" } });
    fireEvent.blur(count);
    expect((count as HTMLInputElement).value).toBe("2");

    await act(async () => {
      fireEvent.click(toggle);
    });
    await waitFor(() => expect(sent().at(-1)?.max_active_subagents).toBe(0));
  });
});

describe("Settings → Threads → Restarts", () => {
  it("asks for a newer daemon when the connected one cannot continue turns", () => {
    render(<RestartSettings />);
    expect(screen.queryByRole("switch")).toBeNull();
    expect(
      screen.getByText("Update rein on this computer to continue threads after restarts."),
    ).toBeTruthy();
  });

  it("is on by default and saves turning it off on the daemon", async () => {
    mock.continueAfterRestart = true;
    render(<RestartSettings />);
    const toggle = await screen.findByRole("switch", { name: "Continue threads after restarts" });
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    await act(async () => {
      fireEvent.click(toggle);
    });
    await waitFor(() => expect(sent().at(-1)?.continue_after_restart).toBe(false));
    // The app's own copy of the answer follows, so an update asks the right
    // question without a reconnect.
    expect(mock.noted.at(-1)).toBe(false);
  });
});

describe("the groups while the computer is asked (ADR-299)", () => {
  it("stand with their heading and words, a skeleton for each switch", async () => {
    mock.continueAfterRestart = true;
    stored = {
      ...stored,
      continue_after_restart: true,
      keep_awake: false,
      suggest_next_prompt: false,
      max_active_subagents: 0,
    };
    let answer: () => void = () => undefined;
    const asked = new Promise<void>((resolve) => {
      answer = resolve;
    });
    mock.request.mockImplementation(async () => {
      await asked;
      return { type: "thread_lifecycle_settings", settings: stored };
    });
    render(
      <>
        <RestartSettings />
        <KeepAwakeSettings />
        <SubagentLimitSettings />
        <SuggestionSettings />
      </>,
    );
    const shape = () => ({
      headings: screen.getAllByRole("heading").map((node) => node.textContent),
      rows: [...document.querySelectorAll(".q-field .t")].map((node) => node.textContent),
    });
    const loading = shape();
    expect(loading.headings).toHaveLength(4);
    expect(document.querySelectorAll('[data-slot="switch-skeleton"]')).toHaveLength(4);
    expect(screen.queryByRole("switch")).toBeNull();

    await act(async () => answer());
    await waitFor(() => expect(screen.getAllByRole("switch")).toHaveLength(4));
    expect(shape()).toEqual(loading);
  });
});

describe("Auto-settle while the computer is asked (ADR-299)", () => {
  it("has every row it will have, none of them usable", async () => {
    let answer: () => void = () => undefined;
    const asked = new Promise<void>((resolve) => {
      answer = resolve;
    });
    mock.request.mockImplementation(async () => {
      await asked;
      return { type: "thread_lifecycle_settings", settings: stored };
    });
    const { container } = render(<AutoSettleSettings />);
    const rows = () =>
      [...container.querySelectorAll(".q-field")].map((row) => [
        row.querySelector(".t")?.textContent,
        row.querySelector(".ctl")?.childElementCount,
      ]);
    const held = rows();
    expect(held).toHaveLength(4);
    expect(container.querySelector(".q-group")?.hasAttribute("inert")).toBe(true);
    expect(screen.queryByRole("switch")).toBeNull();
    await act(async () => answer());
    await screen.findByRole("switch", { name: "Settle inactive threads" });
    expect(rows()).toEqual(held);
  });
});
