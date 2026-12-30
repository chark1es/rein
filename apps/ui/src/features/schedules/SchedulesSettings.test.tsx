// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { resetHarnessStoreForTests } from "@/features/harnesses/harnessStore";
import { resetModelStoreForTests } from "@/features/models/modelStore";
import { resetComputerStoresForTests } from "@/features/settingsScope/ScopedPage";
import type {
  AcpAgent,
  HarnessModelCatalog,
  HarnessVersionInfo,
  ResponseBody,
  ScheduleDraft,
  ScheduleRun,
  ScheduleTask,
} from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { getClient, getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";

import { SchedulesSettings } from "./SchedulesSettings";
import { resetSchedulesStore, setSchedulesRequesterForTests } from "./store";

await ensureNamespaces(["dialogs", "settings", "thread"]);

function task(patch: Partial<ScheduleTask> = {}): ScheduleTask {
  return {
    task_id: "sch_1",
    name: "Nightly review",
    host: "host_1",
    workspace_path: "/home/atlas/code/api",
    harness: "claude_code",
    agent_id: null,
    model: "claude-sonnet",
    runtime_mode: "approval_required",
    prompt: "Review the diff.",
    schedule: { kind: "daily", time: "09:00" },
    timezone: "Europe/Berlin",
    destination: "new_thread",
    enabled: true,
    thread_id: null,
    webhook_path_set: false,
    once_consumed: false,
    // Always a day ahead of the real clock: the list only names a next run
    // that is still in the future.
    next_run_at: new Date(Date.now() + 24 * 60 * 60 * 1000).toISOString(),
    last_run: null,
    created_at: "2026-11-20T10:00:00.000Z",
    updated_at: "2026-11-20T10:00:00.000Z",
    ...patch,
  };
}

function run(patch: Partial<ScheduleRun> = {}): ScheduleRun {
  return {
    run_id: 1,
    task_id: "sch_1",
    scheduled_for: "2026-11-23T08:00:00.000Z",
    started_at: "2026-11-23T08:00:01.000Z",
    thread_id: "th_1",
    outcome: "started",
    detail: null,
    ...patch,
  };
}

/** Opens a task's ⋯ menu and picks one of its actions. */
async function pickAction(name: string, action: string) {
  fireEvent.click(screen.getByRole("button", { name: `Actions for ${name}` }));
  fireEvent.click(await screen.findByRole("menuitem", { name: action }));
}

function ok(response: ResponseBody): Promise<ResponseBody> {
  return Promise.resolve(response);
}

beforeAll(installPopupStubs);

beforeEach(() => {
  resetSchedulesStore();
  resetComputerStoresForTests();
  store.setState({
    ...getState(),
    // One computer, in front: Settings shows its section (ADR-159).
    focus: "local",
    localHostId: "host_1",
    daemonTimezone: "Asia/Tokyo",
    connection: {
      status: "online",
      attempt: 0,
      transport: "direct",
      lastConnectedAt: Date.now(),
      lastEventAt: Date.now(),
      latencyMs: 1,
      error: null,
    },
  });
});

afterEach(() => {
  cleanup();
  setSchedulesRequesterForTests(null);
  vi.restoreAllMocks();
});

describe("scheduled tasks settings", () => {
  it("lists tasks with their schedule, next run and last outcome", async () => {
    setSchedulesRequesterForTests((request) =>
      request.type === "list_schedules"
        ? ok({ type: "schedules", tasks: [task()] })
        : ok({ type: "ack" }),
    );
    render(<SchedulesSettings />);

    expect(await screen.findByText("Nightly review")).toBeTruthy();
    expect(screen.getByText(/Daily at 09:00/)).toBeTruthy();
    expect(screen.getByText(/Next /)).toBeTruthy();
    expect(screen.getByText(/Never run/)).toBeTruthy();
  });

  it("says why the tasks could not be read where they would stand, under their heading", async () => {
    setSchedulesRequesterForTests(() => Promise.reject(new Error("the disk is full")));
    render(<SchedulesSettings />);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("the disk is full");
    expect(alert.closest(".q-group")).toBe(
      screen.getByRole("heading", { name: "Tasks" }).closest(".q-group"),
    );
    // Not known to be empty, so not said.
    expect(screen.queryByText(/No scheduled tasks yet/)).toBeNull();
  });

  it("runs a task now and shows the fresh outcome", async () => {
    const requests: string[] = [];
    setSchedulesRequesterForTests((request) => {
      requests.push(request.type);
      if (request.type === "list_schedules") {
        return ok({ type: "schedules", tasks: [task()] });
      }
      if (request.type === "run_schedule_now") {
        return ok({ type: "schedule_task", task: task({ last_run: run() }) });
      }
      return ok({ type: "ack" });
    });
    render(<SchedulesSettings />);

    await screen.findByText("Nightly review");
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Run Nightly review now" }));
    });

    expect(requests).toContain("run_schedule_now");
    expect(await screen.findByText(/Ran /)).toBeTruthy();
  });

  it("loads history and links to the thread a run started", async () => {
    setSchedulesRequesterForTests((request) => {
      if (request.type === "list_schedules") {
        return ok({ type: "schedules", tasks: [task({ last_run: run() })] });
      }
      if (request.type === "list_schedule_runs") {
        return ok({ type: "schedule_runs", runs: [run()] });
      }
      return ok({ type: "ack" });
    });
    render(<SchedulesSettings />);

    await screen.findByText("Nightly review");
    await act(async () => {
      await pickAction("Nightly review", "History for Nightly review");
    });

    expect(await screen.findByText("History · Nightly review")).toBeTruthy();
    expect(screen.getByText("Started")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open thread" })).toBeTruthy();
  });

  it("runs a task's menu from the keyboard, and Delete still asks first", async () => {
    const requests: string[] = [];
    setSchedulesRequesterForTests((request) => {
      requests.push(request.type);
      return ok(
        request.type === "list_schedules"
          ? { type: "schedules", tasks: [task()] }
          : { type: "ack" },
      );
    });
    render(<SchedulesSettings />);
    await screen.findByText("Nightly review");
    const press = (key: string) =>
      act(async () => {
        fireEvent.keyDown(document.activeElement as Element, { key });
      });
    const trigger = screen.getByRole("button", { name: "Actions for Nightly review" });
    trigger.focus();
    await press("ArrowDown");
    expect(document.activeElement?.textContent).toBe("Edit");
    await press("End");
    expect(document.activeElement?.textContent).toBe("Delete");
    await press("Enter");

    expect(await screen.findByRole("alertdialog")).toBeTruthy();
    expect(requests).not.toContain("delete_schedule");
  });

  it("shows field errors instead of creating an empty task", async () => {
    const requests: string[] = [];
    setSchedulesRequesterForTests((request) => {
      requests.push(request.type);
      if (request.type === "list_schedules") {
        return ok({ type: "schedules", tasks: [] });
      }
      return ok({ type: "ack" });
    });
    render(<SchedulesSettings />);

    await screen.findByText(/No scheduled tasks yet/);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "New task" }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save task" }));
    });

    expect(screen.getByText("Give the task a name.")).toBeTruthy();
    expect(screen.getByText("Write the prompt to send.")).toBeTruthy();
    expect(requests).not.toContain("create_schedule");
  });

  it("starts a new task on the harness's detected default and follows the list", async () => {
    const claude = (models: string[], revision: number): HarnessModelCatalog => ({
      harness: "claude_code",
      status: "ready",
      models: models.map((id) => ({
        id,
        display_name: null,
        description: null,
        is_default: id === "m-main",
        efforts: [],
      })),
      source: { kind: "harness" },
      fetched_at: "2026-11-28T00:00:00.000Z",
      error: null,
      refreshing: false,
      revision,
    });
    resetModelStoreForTests({ catalogs: {}, loaded: true });
    setSchedulesRequesterForTests((request) =>
      request.type === "list_schedules"
        ? ok({ type: "schedules", tasks: [] })
        : ok({ type: "ack" }),
    );
    render(<SchedulesSettings />);

    await screen.findByText(/No scheduled tasks yet/);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "New task" }));
    });
    const field = () => screen.getByLabelText("Model") as HTMLInputElement;
    expect(field().value).toBe("");
    // The list arrives after the editor opened: the untouched field follows it.
    act(() => {
      resetModelStoreForTests({ catalogs: { claude_code: claude(["m", "m-main"], 1) } });
    });
    expect(field().value).toBe("m-main");
  });

  it("keeps a stored model on a prompt-only edit, for an agent that picks its own", async () => {
    const solo: AcpAgent = {
      id: "solo",
      name: "Solo",
      command: "solo",
      env: {},
      working_dir: { kind: "thread_workspace" },
      installed: true,
      path: "/usr/bin/solo",
      models: [],
      modes: [],
      efforts: [],
    };
    resetHarnessStoreForTests({ agents: [solo], agentsLoaded: true, loaded: true });
    // The agent's list is in, and names no models.
    resetModelStoreForTests({
      catalogs: {
        "acp:solo": {
          harness: "acp",
          agent_id: "solo",
          status: "ready",
          models: [],
          source: { kind: "harness" },
          fetched_at: "2026-11-28T00:00:00.000Z",
          error: null,
          refreshing: false,
          revision: 1,
        },
      },
      loaded: true,
    });
    const saved: ScheduleDraft[] = [];
    const stored = task({ harness: "acp", agent_id: "solo", model: "default" });
    setSchedulesRequesterForTests((request) => {
      if (request.type === "list_schedules") return ok({ type: "schedules", tasks: [stored] });
      if (request.type === "update_schedule" || request.type === "create_schedule") {
        saved.push(request.task);
        return ok({ type: "schedule_task", task: { ...stored, ...request.task } });
      }
      return ok({ type: "ack" });
    });
    render(<SchedulesSettings />);

    await screen.findByText("Nightly review");
    await act(async () => {
      await pickAction("Nightly review", "Edit Nightly review");
    });
    fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Review again." } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save task" }));
    });
    // Saved, with the model it had: no "Choose a model" error.
    expect(screen.queryByText(/Choose a model/)).toBeNull();
    expect(saved).toHaveLength(1);
    expect(saved[0]).toMatchObject({ model: "default", prompt: "Review again." });
    resetHarnessStoreForTests();
  });

  it("keeps a stored model on a prompt-only edit, whatever the list now shows", async () => {
    // Claude Code is now routed through a proxy, whose catalogue would show
    // its first model; the person did not touch the model field.
    resetModelStoreForTests({
      catalogs: {
        claude_code: {
          harness: "claude_code",
          status: "ready",
          models: [
            {
              id: "routed-a",
              display_name: null,
              description: null,
              is_default: false,
              efforts: [],
            },
          ],
          source: { kind: "proxy", profile_id: "proxy_a" },
          fetched_at: "2026-11-28T00:00:00.000Z",
          error: null,
          refreshing: false,
          revision: 1,
        },
      },
      loaded: true,
    });
    const saved: ScheduleDraft[] = [];
    const stored = task({ model: "default" });
    setSchedulesRequesterForTests((request) => {
      if (request.type === "list_schedules") return ok({ type: "schedules", tasks: [stored] });
      if (request.type === "update_schedule") {
        saved.push(request.task);
        return ok({ type: "schedule_task", task: { ...stored, ...request.task } });
      }
      return ok({ type: "ack" });
    });
    render(<SchedulesSettings />);

    await screen.findByText("Nightly review");
    await act(async () => {
      await pickAction("Nightly review", "Edit Nightly review");
    });
    fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Review again." } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save task" }));
    });
    expect(saved).toHaveLength(1);
    expect(saved[0]).toMatchObject({ model: "default", prompt: "Review again." });
  });

  describe("reasoning effort", () => {
    const catalog: HarnessModelCatalog = {
      harness: "claude_code",
      status: "ready",
      models: [
        {
          id: "claude-sonnet",
          display_name: null,
          description: null,
          is_default: true,
          efforts: ["low", "high"],
        },
      ],
      source: { kind: "harness" },
      fetched_at: "2026-11-28T00:00:00.000Z",
      error: null,
      refreshing: false,
      revision: 1,
    };

    /** Opens the editor of `stored`; returns every draft it saves. */
    async function editTask(stored: ScheduleTask): Promise<ScheduleDraft[]> {
      resetModelStoreForTests({ catalogs: { claude_code: catalog }, loaded: true });
      const saved: ScheduleDraft[] = [];
      setSchedulesRequesterForTests((request) => {
        if (request.type === "list_schedules") return ok({ type: "schedules", tasks: [stored] });
        if (request.type === "update_schedule") {
          saved.push(request.task);
          return ok({ type: "schedule_task", task: stored });
        }
        return ok({ type: "ack" });
      });
      render(<SchedulesSettings />);
      await screen.findByText("Nightly review");
      await act(async () => {
        await pickAction("Nightly review", "Edit Nightly review");
      });
      return saved;
    }

    const effortField = () => screen.queryByRole("combobox", { name: /^Reasoning effort/ });
    const save = () =>
      act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Save task" }));
      });

    it("saves the level picked from the model's own list", async () => {
      const saved = await editTask(task({ reasoning_effort: null, fast: null }));
      expect(effortField()?.textContent).toContain("Not set");
      fireEvent.click(effortField() as HTMLElement);
      expect(screen.queryByRole("option", { name: "Medium" })).toBeNull();
      await act(async () => {
        fireEvent.click(await screen.findByRole("option", { name: "High" }));
      });
      await save();
      expect(saved[0]?.reasoning_effort).toBe("high");
    });

    it("keeps a stored level the list does not name, and clears it by name", async () => {
      const saved = await editTask(task({ reasoning_effort: "max", fast: null }));
      expect(effortField()?.textContent).toContain("Max");
      await save();
      expect(saved[0]?.reasoning_effort).toBe("max");

      await act(async () => {
        await pickAction("Nightly review", "Edit Nightly review");
      });
      fireEvent.click(effortField() as HTMLElement);
      await act(async () => {
        fireEvent.click(await screen.findByRole("option", { name: "Not set" }));
      });
      await save();
      // Empty, not absent: an absent level would keep the stored one.
      expect(saved[1]?.reasoning_effort).toBe("");
    });

    it("is not offered by a daemon that would drop it", async () => {
      const saved = await editTask(task());
      expect(effortField()).toBeNull();
      await save();
      expect(saved[0]).not.toHaveProperty("reasoning_effort");
    });
  });

  describe("webhook filters", () => {
    const hook = (patch: Partial<ScheduleTask> = {}) =>
      task({ schedule: { kind: "webhook" }, webhook_path_set: true, next_run_at: null, ...patch });

    /** Whether the computer's daemon keeps filters (`hello.schedule_filters`). */
    const daemonFilters = (known: boolean) =>
      vi.spyOn(getClient(), "scheduleFilters", "get").mockReturnValue(known);
    beforeEach(() => {
      daemonFilters(true);
    });

    /** Opens the editor of `stored`; returns every draft it saves. */
    async function editHook(stored: ScheduleTask): Promise<ScheduleDraft[]> {
      const saved: ScheduleDraft[] = [];
      setSchedulesRequesterForTests((request) => {
        if (request.type === "list_schedules") return ok({ type: "schedules", tasks: [stored] });
        if (request.type === "update_schedule") {
          saved.push(request.task);
          return ok({ type: "schedule_task", task: stored });
        }
        return ok({ type: "ack" });
      });
      render(<SchedulesSettings />);
      await screen.findByText("Nightly review");
      await act(async () => {
        await pickAction("Nightly review", "Edit Nightly review");
      });
      return saved;
    }

    const save = () =>
      act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Save task" }));
      });
    const type = (label: string, value: string) =>
      fireEvent.change(screen.getByLabelText(label), { target: { value } });

    it("saves a filter, and names a row that is not finished", async () => {
      const saved = await editHook(hook({ webhook_filters: [] }));
      fireEvent.click(screen.getByRole("button", { name: "Add filter" }));
      await save();
      expect(screen.getByText(/Filter 1: name a value/)).toBeTruthy();
      type("Value of filter 1", "{{ body.action }}");
      await save();
      expect(screen.getByText(/Filter 1: write the text/)).toBeTruthy();
      expect(saved).toHaveLength(0);

      type("Text of filter 1", "opened");
      await save();
      expect(saved[0]?.webhook_filters).toEqual([
        { path: "body.action", op: "equals", value: "opened" },
      ]);
    });

    it("clears them with an empty list, which an absent one would not", async () => {
      const saved = await editHook(
        hook({ webhook_filters: [{ path: "query.ref", op: "exists", value: "" }] }),
      );
      expect(screen.queryByLabelText("Text of filter 1")).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Remove filter 1" }));
      await save();
      expect(saved[0]?.webhook_filters).toEqual([]);
    });

    it("are not offered by a daemon that would ignore them", async () => {
      daemonFilters(false);
      const saved = await editHook(hook());
      expect(screen.queryByRole("button", { name: "Add filter" })).toBeNull();
      await save();
      expect(saved[0]).not.toHaveProperty("webhook_filters");
    });

    it("says in the list what they ignored", async () => {
      const at = "2026-11-23T08:00:00.000Z";
      setSchedulesRequesterForTests(() =>
        ok({
          type: "schedules",
          tasks: [hook({ webhook_filtered: { count: 3, last_at: at, path: "body.action" } })],
        }),
      );
      render(<SchedulesSettings />);
      expect(
        await screen.findByText(/3 deliveries did not match the filters\. .*body\.action/),
      ).toBeTruthy();
    });
  });

  it("defaults a new task to the daemon's time zone, not this device's", async () => {
    setSchedulesRequesterForTests((request) =>
      request.type === "list_schedules"
        ? ok({ type: "schedules", tasks: [] })
        : ok({ type: "ack" }),
    );
    render(<SchedulesSettings />);

    await screen.findByText(/No scheduled tasks yet/);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "New task" }));
    });
    const zone = screen.getByLabelText("Time zone") as HTMLInputElement;
    expect(zone.value).toBe("Asia/Tokyo");
  });

  it("asks for a webhook path instead of reading it from the task", async () => {
    const requests: string[] = [];
    setSchedulesRequesterForTests((request) => {
      requests.push(request.type);
      if (request.type === "list_schedules") {
        return ok({
          type: "schedules",
          tasks: [
            task({
              schedule: { kind: "webhook" },
              webhook_path_set: true,
              next_run_at: null,
            }),
          ],
        });
      }
      if (request.type === "get_schedule_webhook_url") {
        return ok({
          type: "schedule_webhook_url",
          task_id: "sch_1",
          path: "/webhooks/abc",
        });
      }
      return ok({ type: "ack" });
    });
    render(<SchedulesSettings />);

    await screen.findByText("Nightly review");
    expect(screen.queryByText("/webhooks/abc")).toBeNull();
    await act(async () => {
      await pickAction("Nightly review", "Edit Nightly review");
    });

    expect(await screen.findByText("/webhooks/abc")).toBeTruthy();
    expect(requests).toContain("get_schedule_webhook_url");
  });

  it("says why a webhook path could not be revealed", async () => {
    setSchedulesRequesterForTests((request) => {
      if (request.type === "list_schedules") {
        return ok({
          type: "schedules",
          tasks: [
            task({
              schedule: { kind: "webhook" },
              webhook_path_set: true,
              next_run_at: null,
            }),
          ],
        });
      }
      if (request.type === "get_schedule_webhook_url") {
        return Promise.reject(
          new ReinRequestError(protoError("forbidden", "Only an admin can read the webhook URL.")),
        );
      }
      return ok({ type: "ack" });
    });
    render(<SchedulesSettings />);

    await screen.findByText("Nightly review");
    await act(async () => {
      await pickAction("Nightly review", "Edit Nightly review");
    });

    expect(await screen.findByText("Only an admin can read the webhook URL.")).toBeTruthy();
    expect(screen.queryByText("Hidden")).toBeNull();
  });

  it("pauses a task and asks for history only when opened", async () => {
    const requests: string[] = [];
    setSchedulesRequesterForTests((request) => {
      requests.push(request.type);
      if (request.type === "list_schedules") {
        return ok({ type: "schedules", tasks: [task()] });
      }
      if (request.type === "set_schedule_enabled") {
        return ok({ type: "schedule_task", task: task({ enabled: false }) });
      }
      return ok({ type: "ack" });
    });
    render(<SchedulesSettings />);

    await screen.findByText("Nightly review");
    expect(requests).not.toContain("list_schedule_runs");
    await act(async () => {
      fireEvent.click(screen.getByRole("switch", { name: "Pause Nightly review" }));
    });
    expect(requests).toContain("set_schedule_enabled");
    expect(await screen.findByText(/Paused/)).toBeTruthy();
  });

  it("offers Resume for a task the daemon disarmed, not Pause", async () => {
    setSchedulesRequesterForTests((request) =>
      request.type === "list_schedules"
        ? ok({
            type: "schedules",
            tasks: [
              task({
                enabled: false,
                next_run_at: null,
                last_run: run({
                  thread_id: null,
                  outcome: "failed",
                  detail:
                    "Its schedule has no next run: the task has an invalid time zone. Fix the schedule to run it again.",
                }),
              }),
            ],
          })
        : ok({ type: "ack" }),
    );
    render(<SchedulesSettings />);

    await screen.findByText("Nightly review");
    expect(screen.getByRole("switch", { name: "Resume Nightly review" })).toBeTruthy();
    expect(screen.queryByRole("switch", { name: "Pause Nightly review" })).toBeNull();
    expect(screen.getByText(/Paused/)).toBeTruthy();
    expect(screen.getByText(/Failed /)).toBeTruthy();
  });

  describe("an editor left open", () => {
    const other = task({
      task_id: "sch_2",
      name: "Weekly digest",
      prompt: "Write the digest.",
      created_at: "2026-11-21T10:00:00.000Z",
    });
    const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement;
    const type = (label: string, value: string) =>
      fireEvent.change(field(label), { target: { value } });
    const press = (name: string) =>
      act(async () => {
        fireEvent.click(screen.getByRole("button", { name }));
      });
    const edit = (name: string) => act(() => pickAction(name, `Edit ${name}`));

    /** The computer's tasks, which a test changes as another device would. */
    async function open(tasks: ScheduleTask[]) {
      const computer = { tasks, saved: [] as ScheduleDraft[], hold: null as Promise<void> | null };
      setSchedulesRequesterForTests(async (request) => {
        if (request.type === "list_schedules") return { type: "schedules", tasks: computer.tasks };
        if (request.type !== "update_schedule" && request.type !== "create_schedule") {
          return { type: "ack" };
        }
        computer.saved.push(request.task);
        await computer.hold;
        const id = request.type === "update_schedule" ? request.task_id : "sch_new";
        const known = computer.tasks.find((each) => each.task_id === id);
        const next = { ...(known ?? task({ task_id: id })), ...request.task } as ScheduleTask;
        computer.tasks = [...computer.tasks.filter((each) => each !== known), next];
        return { type: "schedule_task", task: next };
      });
      render(<SchedulesSettings />);
      if (tasks[0]) await screen.findByText(tasks[0].name);
      return computer;
    }

    it("does not switch a task on again that was paused elsewhere", async () => {
      const computer = await open([task()]);
      await edit("Nightly review");
      type("Task name", "Morning review");
      // Paused on another device, with no word of it here.
      computer.tasks = [task({ enabled: false })];
      await press("Save task");
      expect(computer.saved).toHaveLength(1);
      expect(computer.saved[0]).toMatchObject({ name: "Morning review", enabled: false });
    });

    it("asks before it replaces a prompt written elsewhere, and keeps this one", async () => {
      const computer = await open([task()]);
      await edit("Nightly review");
      type("Prompt", "Mine.");
      computer.tasks = [task({ prompt: "Theirs." })];
      await press("Save task");
      expect(computer.saved).toHaveLength(0);
      expect(screen.getByRole("alert").textContent).toContain("Prompt");
      expect(field("Prompt").value).toBe("Mine.");
      await press("Save task");
      expect(computer.saved[0]?.prompt).toBe("Mine.");
      expect(screen.queryByLabelText("Prompt")).toBeNull();
    });

    /** The versions the saves named, from a daemon that compares them or does not. */
    async function openAt(compares: boolean) {
      vi.spyOn(getClient(), "scheduleRevision", "get").mockReturnValue(compares);
      const v = (updated_at: string, patch: Partial<ScheduleTask> = {}) =>
        task({ updated_at, ...patch });
      const computer = {
        tasks: [v("v1")],
        named: [] as unknown[],
        /** What another device does between the read and the save. */
        between: null as (() => void) | null,
      };
      setSchedulesRequesterForTests(async (request) => {
        if (request.type === "list_schedules") return { type: "schedules", tasks: computer.tasks };
        if (request.type !== "update_schedule") return { type: "ack" };
        computer.named.push(request.expected_updated_at);
        computer.between?.();
        computer.between = null;
        const now = computer.tasks[0] as ScheduleTask;
        const { expected_updated_at: expected } = request;
        if (expected !== undefined && expected !== now.updated_at) {
          throw new ReinRequestError(protoError("conflict", "This task changed."));
        }
        return { type: "schedule_task", task: { ...now, ...request.task } as ScheduleTask };
      });
      render(<SchedulesSettings />);
      await screen.findByText("Nightly review");
      await edit("Nightly review");
      return { computer, v };
    }

    it("names the version it was merged with, to a daemon that compares it (ADR-313)", async () => {
      const { computer, v } = await openAt(true);
      type("Prompt", "Mine.");
      computer.tasks = [v("v2", { enabled: false })];
      await press("Save task");
      expect(computer.named).toEqual(["v2"]);
    });

    it("names none to an older daemon", async () => {
      const { computer } = await openAt(false);
      type("Prompt", "Mine.");
      await press("Save task");
      expect(computer.named).toEqual([undefined]);
    });

    it("says what changed between the read and the save, and saves only on another press", async () => {
      const { computer, v } = await openAt(true);
      type("Prompt", "Mine.");
      computer.between = () => {
        computer.tasks = [v("v2", { prompt: "Theirs." })];
      };
      await press("Save task");
      expect(computer.named).toEqual(["v1"]);
      expect(screen.getByRole("alert").textContent).toContain("Prompt");
      expect(field("Prompt").value).toBe("Mine.");
      await press("Save task");
      expect(computer.named).toEqual(["v1", "v2"]);
      expect(screen.queryByLabelText("Prompt")).toBeNull();
    });

    it("stays when the save of the one before it comes back", async () => {
      const computer = await open([task(), other]);
      let answer = () => {};
      computer.hold = new Promise((resolve) => {
        answer = resolve;
      });
      await edit("Nightly review");
      type("Prompt", "First.");
      await press("Save task");
      await edit("Weekly digest");
      type("Prompt", "Half a thou");
      await act(async () => answer());
      expect(field("Prompt").value).toBe("Half a thou");
      expect(field("Task name").value).toBe("Weekly digest");
    });

    it("keeps a switch put back while its save was on its way", async () => {
      const computer = await open([task({ enabled: false })]);
      let answer = () => {};
      computer.hold = new Promise((resolve) => {
        answer = resolve;
      });
      await edit("Nightly review");
      const enabled = () => screen.getByRole("switch", { name: "Task enabled" });
      fireEvent.click(enabled());
      await press("Save task");
      expect(computer.saved[0]?.enabled).toBe(true);
      fireEvent.click(enabled());
      await act(async () => answer());
      expect(enabled().getAttribute("aria-checked")).toBe("false");
      computer.hold = null;
      await press("Save task");
      expect(computer.saved[1]?.enabled).toBe(false);
    });

    it("stays for the same task too, once it was closed and opened again", async () => {
      const computer = await open([task()]);
      let answer = () => {};
      computer.hold = new Promise((resolve) => {
        answer = resolve;
      });
      await edit("Nightly review");
      type("Prompt", "First.");
      await press("Save task");
      await press("Cancel");
      await edit("Nightly review");
      type("Prompt", "Second.");
      await act(async () => answer());
      expect(field("Prompt").value).toBe("Second.");
    });

    it("keeps what is written while a new task is created, and saves it to that task", async () => {
      const claude = { harness: "claude_code", installed: "1.0.0", update_available: false };
      resetHarnessStoreForTests({
        rows: [claude as unknown as HarnessVersionInfo],
        loaded: true,
        agentsLoaded: true,
      });
      const computer = await open([]);
      await press("New task");
      type("Task name", "Triage");
      type("Workspace path", "/w");
      type("Model", "m");
      type("Prompt", "First.");
      let answer = () => {};
      computer.hold = new Promise((resolve) => {
        answer = resolve;
      });
      await press("Save task");
      expect(computer.saved).toHaveLength(1);
      type("Prompt", "First, and more.");
      await act(async () => answer());
      expect(field("Prompt").value).toBe("First, and more.");
      await press("Save task");
      expect(computer.tasks).toHaveLength(1);
      expect(computer.tasks[0]?.prompt).toBe("First, and more.");
      resetHarnessStoreForTests();
    });
  });
});
