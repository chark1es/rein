import { describe, expect, it } from "vitest";
import type { ScheduleTask } from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import {
  cronProblem,
  describeDestination,
  describeSchedule,
  draftOf,
  draftToSave,
  effortKnown,
  emptyDraft,
  followTask,
  formFor,
  nextRunText,
  scheduleNotice,
  validateDraft,
  withKind,
} from "./scheduleForm";

await ensureNamespaces(["settings"]);

const task: ScheduleTask = {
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
  next_run_at: "2026-11-24T08:00:00.000Z",
  last_run: null,
  created_at: "2026-11-20T10:00:00.000Z",
  updated_at: "2026-11-20T10:00:00.000Z",
};

describe("scheduled task form", () => {
  it("translates recovery notices and preserves other diagnostics", async () => {
    try {
      await setLocalePreference("es");
      expect(scheduleNotice("Webhook skipped while the task is held for recovery.")).toBe(
        "Se omitió el webhook mientras se recupera la tarea.",
      );
      expect(scheduleNotice("Disk error at /data")).toBe("Disk error at /data");
    } finally {
      await setLocalePreference("en");
    }
  });

  it("knows an older daemon by tasks that come without an effort", () => {
    expect(effortKnown([task])).toBe(false);
    expect(draftOf(task)).not.toHaveProperty("reasoning_effort");
    const current: ScheduleTask = { ...task, reasoning_effort: null, fast: null };
    expect(effortKnown([current])).toBe(true);
    expect(effortKnown([])).toBe(true);
    expect(draftOf({ ...current, reasoning_effort: "high" })).toMatchObject({
      reasoning_effort: "high",
    });
  });

  it("requires a name, workspace, model, prompt and a real time zone", () => {
    const errors = validateDraft(emptyDraft("host_1", "Not/AZone"));
    expect(errors.name).toBeTruthy();
    expect(errors.workspace).toBeTruthy();
    expect(errors.model).toBeTruthy();
    expect(errors.prompt).toBeTruthy();
    expect(errors.timezone).toBeTruthy();
  });

  it("accepts a filled draft and rejects a past-like once shape", () => {
    const draft = {
      ...emptyDraft("host_1", "Europe/Berlin"),
      workspace_path: "/home/atlas/code/api",
      model: "claude-sonnet",
      prompt: "Review the diff.",
      name: "Nightly review",
    };
    expect(validateDraft(draft)).toEqual({});

    const once = {
      ...draft,
      schedule: { kind: "once" as const, date: "2026-13-01", time: "09:00" },
    };
    expect(validateDraft(once).schedule).toBeTruthy();
  });

  it("checks cron fields before the daemon sees them", () => {
    expect(cronProblem("0 9 * * *")).toBeNull();
    expect(cronProblem("*/15 9-17 * * 1-5")).toBeNull();
    expect(cronProblem("0 9 * *")).toMatch(/five fields/);
    expect(cronProblem("60 9 * * *")).toMatch(/minute/);
    expect(cronProblem("0 9 * * 8")).toMatch(/day of week/);
    expect(cronProblem("*/0 9 * * *")).toMatch(/step/);
  });

  it("switches schedule kinds without losing the time", () => {
    const draft = draftOf(task);
    const weekly = withKind(draft, "weekly");
    expect(weekly.schedule).toEqual({ kind: "weekly", days: [1, 2, 3, 4, 5], time: "09:00" });
    const once = withKind(weekly, "once");
    expect(once.schedule).toMatchObject({ kind: "once", time: "09:00" });
  });

  it("describes the schedule and destination in plain words", () => {
    expect(describeSchedule({ kind: "every", count: 6, unit: "hours" })).toBe("Every 6 hours");
    expect(describeSchedule({ kind: "weekly", days: [1, 3], time: "08:00" })).toBe(
      "Weekly on Mon, Wed at 08:00",
    );
    expect(describeDestination("fresh_session")).toBe("One thread, fresh session");
  });

  it("shows the real next run and pauses a disabled task", () => {
    expect(nextRunText(task, new Date("2026-11-23T00:00:00Z"))).toContain("Next");
    expect(nextRunText({ ...task, enabled: false })).toBe("Paused");
    expect(nextRunText({ ...task, schedule: { kind: "webhook" }, webhook_path_set: true })).toBe(
      "Runs when its URL is called",
    );
  });
});

describe("an open editor beside other changes", () => {
  const opened = formFor(draftOf(task));
  const written = (patch: Partial<ScheduleTask>) => ({
    ...opened,
    draft: { ...opened.draft, ...patch },
  });
  const now = (patch: Partial<ScheduleTask>) => draftOf({ ...task, ...patch });

  it("saves only what was changed here, over the task as it is now", () => {
    const form = written({ name: "Morning review" });
    const { draft, conflicts } = draftToSave(
      form,
      // What the pickers make of untouched fields never counts as a change.
      { ...form.draft, model: "default", reasoning_effort: "" },
      now({ enabled: false, prompt: "Review the tests.", reasoning_effort: "high" }),
      null,
    );
    expect(conflicts).toEqual([]);
    expect(draft).toEqual(
      now({
        name: "Morning review",
        enabled: false,
        prompt: "Review the tests.",
        reasoning_effort: "high",
      }),
    );
  });

  it("asks once before it replaces what somebody else wrote in the same field", () => {
    const form = written({ prompt: "Mine." });
    const theirs = now({ prompt: "Theirs." });
    expect(draftToSave(form, form.draft, theirs, null).conflicts).toEqual(["prompt"]);
    const told = { parts: ["prompt" as const], now: theirs };
    const again = draftToSave(form, form.draft, theirs, told);
    expect(again.conflicts).toEqual([]);
    expect(again.draft.prompt).toBe("Mine.");
    // Changed once more since they were told: that is a new question.
    expect(draftToSave(form, form.draft, now({ prompt: "Newer." }), told).conflicts).toEqual([
      "prompt",
    ]);
  });

  it("asks again for a field that the warning did not name, and names both", () => {
    const theirs = now({ prompt: "Theirs.", name: "Their name" });
    // Only the prompt was changed here when the warning came, and the name since.
    const told = { parts: ["prompt" as const], now: theirs };
    const form = written({ prompt: "Mine.", name: "My name" });
    const { conflicts } = draftToSave(form, form.draft, theirs, told);
    expect(conflicts).toEqual(["name", "prompt"]);
    const both = { parts: conflicts, now: theirs };
    expect(draftToSave(form, form.draft, theirs, both).conflicts).toEqual([]);
  });

  it("does not take a field that somebody else wrote for one put back over its own save", () => {
    const sent = written({ name: "Mine" });
    const back = { ...sent, sending: sent.draft, draft: { ...opened.draft } };
    const theirs = now({ name: "Theirs" });
    const form = followTask(back, theirs);
    // Nothing is changed here, so there is nothing to replace theirs with.
    expect(form.base.name).toBe(task.name);
    expect(followTask({ ...form, sending: null }, theirs).draft.name).toBe("Theirs");
  });

  it("takes a schedule and its time zone as one", () => {
    const form = written({ timezone: "Asia/Tokyo" });
    const moved = now({ schedule: { kind: "daily", time: "18:00" } });
    expect(draftToSave(form, form.draft, moved, null).conflicts).toEqual(["schedule"]);
  });

  it("does not ask when both made the same change", () => {
    const form = written({ enabled: false });
    expect(draftToSave(form, form.draft, now({ enabled: false }), null).conflicts).toEqual([]);
  });

  it("shows the live task where nothing was changed, and keeps what was", () => {
    const form = followTask(
      written({ prompt: "Mine." }),
      now({ prompt: "Theirs.", enabled: false, model: "claude-opus" }),
    );
    expect(form.draft).toMatchObject({ prompt: "Mine.", enabled: false, model: "claude-opus" });
    expect(form.base.prompt).toBe("Review the diff.");
    expect(form.agentTaken).toBe(1);
  });

  it("takes a field put back while its save is on its way for a change", () => {
    const sent = written({ enabled: false, name: "Morning" });
    const back = { ...sent, sending: sent.draft, draft: { ...sent.draft, enabled: true } };
    // The task as the save made it, before the save itself is answered.
    const form = followTask(back, now({ enabled: false, name: "Morning", prompt: "Theirs." }));
    expect(form.draft).toMatchObject({ enabled: true, name: "Morning", prompt: "Theirs." });
    expect(form.base.enabled).toBe(false);
    // What was sent and left alone is not given up for a change from elsewhere.
    expect(followTask(back, now({ prompt: "Theirs." })).draft.name).toBe("Morning");
  });

  it("takes its own save as the new start, but for what was written since", () => {
    const sent = written({ name: "Morning", prompt: "First." });
    const since = { ...sent, draft: { ...sent.draft, prompt: "First, and more." } };
    const form = followTask(since, sent.draft, sent.draft);
    expect(form.draft).toMatchObject({ name: "Morning", prompt: "First, and more." });
    expect(form.base).toMatchObject({ name: "Morning", prompt: "First." });
  });
});
