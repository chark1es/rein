import { afterEach, describe, expect, it } from "vitest";

import type { ThreadSummary } from "@/gen";
import { setLocalePreference } from "@/lib/i18n";
import {
  effortLabel,
  fastSupported,
  isDefaultModelChoice,
  modeLabel,
  modelEffortsOf,
  newThreadFastSupported,
  reportedEfforts,
  runtimeModeForModeId,
  threadEffortChoices,
  threadFastSupported,
  threadModeChoices,
  threadModelChoices,
} from "@/lib/threadControls";

function summary(overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: "th_1",
    parent_thread_id: null,
    host: "host_1",
    harness: "claude_code",
    title: "A thread",
    workspace_path: "/w",
    model: "claude-sonnet-5-5",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00Z",
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    queued_count: 0,
    queue_revision: 0,
    steer: true,
    ...overrides,
  };
}

describe("thread controls", () => {
  it("offers Full access on every built-in and under each ACP alias the daemon accepts", () => {
    for (const harness of ["claude_code", "codex", "opencode", "antigravity"] as const) {
      expect(threadModeChoices(harness).map((mode) => mode.value)).toContain("full_access");
    }
    for (const id of ["auto", "full-access", "FULL_ACCESS", "bypass", " bypassPermissions "]) {
      expect(threadModeChoices("acp", ["manual", id]).map((mode) => mode.value)).toEqual([
        "approval_required",
        "full_access",
      ]);
    }
  });

  it("offers plan only where the harness has a real plan mode", () => {
    const plan = (harness: ThreadSummary["harness"]) =>
      threadModeChoices(harness).some((choice) => choice.value === "plan");
    expect(plan("claude_code")).toBe(true);
    expect(plan("antigravity")).toBe(true);
    expect(plan("codex")).toBe(false);
    expect(plan("opencode")).toBe(false);
  });

  it("offers an ACP agent only the modes it advertised", () => {
    const offered = threadModeChoices("acp", ["default", "auto"]).map((choice) => choice.value);
    expect(offered).toEqual(["approval_required", "full_access"]);
  });

  it("offers no ACP mode until the agent names its catalogue", () => {
    // An unknown catalogue is not a licence to offer every mode: the daemon
    // cannot map one it was not told about, so the picker stays closed and the
    // thread says the agent manages its own mode.
    expect(threadModeChoices("acp")).toEqual([]);
    expect(threadModeChoices("acp", [])).toEqual([]);
    // A catalogue whose ids rein maps none of is just as unknown.
    expect(threadModeChoices("acp", ["code", "architect"])).toEqual([]);
  });

  it("accepts the agent's own spellings of the modes the daemon maps", () => {
    const offered = threadModeChoices("acp", ["acceptEdits", "bypassPermissions"]).map(
      (choice) => choice.value,
    );
    expect(offered).toEqual(["auto_accept_edits", "full_access"]);
    expect(threadModeChoices("acp", ["accept_edits", "read-only"]).map((c) => c.value)).toEqual([
      "auto_accept_edits",
      "plan",
    ]);
    expect(runtimeModeForModeId("BypassPermissions")).toBe("full_access");
    expect(runtimeModeForModeId("code")).toBeUndefined();
  });

  it("shows an effort picker only for harnesses with a real effort control", () => {
    expect(threadEffortChoices("claude_code")).toContain("xhigh");
    expect(threadEffortChoices("codex")).toContain("ultra");
    expect(threadEffortChoices("opencode")).toEqual([]);
    expect(threadEffortChoices("antigravity")).toEqual([]);
    expect(threadEffortChoices("acp")).toEqual([]);
    // A live ACP session's catalogue wins over the static guess.
    expect(threadEffortChoices("acp", ["low", "high"])).toEqual(["low", "high"]);
    expect(threadEffortChoices("codex", ["low", "high"])).toEqual(["low", "high"]);
  });

  it("offers the chosen model's own effort levels before a session reports any", () => {
    // The CLI listed this model with its levels (Codex `supportedReasoningEfforts`).
    expect(threadEffortChoices("codex", [], ["low", "medium"])).toEqual(["low", "medium"]);
    // A live session still wins over the detected list.
    expect(threadEffortChoices("codex", ["high"], ["low", "medium"])).toEqual(["high"]);
    // Levels for a harness without a thread-level effort control.
    expect(threadEffortChoices("opencode", [], ["low"])).toEqual(["low"]);
  });

  it("uses an ACP agent's probed levels only before a session reports its own", () => {
    // No session yet, on the default model: the probe's levels.
    expect(threadEffortChoices("acp", undefined, undefined, ["low", "high"])).toEqual([
      "low",
      "high",
    ]);
    // A reported catalogue wins, and an empty one is an answer, not a gap.
    expect(threadEffortChoices("acp", ["max"], [], ["low"])).toEqual(["max"]);
    expect(threadEffortChoices("acp", [], [], ["low"])).toEqual([]);
    // A concrete model (no probe levels passed) shows none.
    expect(threadEffortChoices("acp", undefined, ["medium"], undefined)).toEqual([]);
    // Only a configured agent has a probe.
    expect(threadEffortChoices("opencode", [], [], ["low"])).toEqual([]);
  });

  it("offers no level for a model whose CLI says it has no effort control", () => {
    const plain = {
      id: "plain",
      display_name: null,
      description: null,
      is_default: false,
      efforts: [],
      effort_unsupported: true,
    };
    expect(modelEffortsOf(plain)).toBeNull();
    expect(modelEffortsOf({ ...plain, effort_unsupported: false, efforts: ["low"] })).toEqual([
      "low",
    ]);
    expect(modelEffortsOf(undefined)).toBeUndefined();
    // No harness-wide fallback, and not the live session's generic list.
    expect(threadEffortChoices("claude_code", [], null)).toEqual([]);
    expect(threadEffortChoices("claude_code", ["low", "high"], null)).toEqual([]);
    // A model the CLI said nothing about keeps the harness's levels.
    expect(threadEffortChoices("claude_code", [], undefined)).toContain("high");
  });

  it("knows the harness's default model and a reported catalogue", () => {
    const detected = [
      { id: "default", display_name: null, description: null, is_default: true, efforts: [] },
      { id: "m-1", display_name: null, description: null, is_default: false, efforts: [] },
    ];
    expect(isDefaultModelChoice("", detected)).toBe(true);
    expect(isDefaultModelChoice("default", detected)).toBe(true);
    expect(isDefaultModelChoice("m-1", detected)).toBe(false);
    expect(isDefaultModelChoice(" Default ", detected)).toBe(true);
    expect(isDefaultModelChoice("DEFAULT", [])).toBe(true);
    expect(
      isDefaultModelChoice("m-2", [{ ...detected[1], id: "m-2", is_default: true }] as never),
    ).toBe(true);

    expect(reportedEfforts({ reasoning_efforts: [], reasoning_efforts_reported: true })).toEqual(
      [],
    );
    expect(
      reportedEfforts({ reasoning_efforts: [], reasoning_efforts_reported: false }),
    ).toBeUndefined();
    // An older daemon does not say; a list it sent was still reported.
    expect(
      reportedEfforts({ reasoning_efforts: ["low"], reasoning_efforts_reported: false }),
    ).toEqual(["low"]);
  });

  it("offers fast mode only on Codex", () => {
    expect(fastSupported("codex")).toBe(true);
    expect(fastSupported("claude_code")).toBe(false);
    expect(fastSupported("acp")).toBe(false);
  });

  it("follows the model's fast tier and shows nothing when it is unknown", () => {
    expect(threadFastSupported(summary({ harness: "codex", fast_available: true }))).toBe(true);
    // A switch to a model without a service tier hides the row.
    expect(threadFastSupported(summary({ harness: "codex", fast_available: false }))).toBe(false);
    // No answer for this model (a new thread, a model no session has run, or
    // an older daemon): the harness-wide answer must not stand in, or a
    // tierless model would be offered Fast anyway.
    expect(threadFastSupported(summary({ harness: "codex" }))).toBe(false);
    expect(threadFastSupported(summary({ harness: "claude_code", fast_available: false }))).toBe(
      false,
    );
  });

  it("offers Fast in the new-thread dialog only for a model known to have a tier", () => {
    const fast = summary({
      thread_id: "th_fast",
      harness: "codex",
      model: "gpt-a",
      fast_available: true,
      fast_models: { "gpt-a": true },
    });
    const tierless = summary({
      thread_id: "th_plain",
      harness: "codex",
      model: "gpt-b",
      fast_available: false,
      fast_models: { "gpt-b": false },
    });
    expect(newThreadFastSupported("codex", "host_1", "gpt-a", [fast, tierless])).toBe(true);
    expect(newThreadFastSupported("codex", "host_1", "gpt-b", [fast, tierless])).toBe(false);
    // No thread on this host has run the model, so its tier is unknown: the
    // harness-wide answer must not offer a row the daemon would refuse.
    expect(newThreadFastSupported("codex", "host_1", "gpt-c", [fast, tierless])).toBe(false);
    expect(newThreadFastSupported("codex", "host_1", "gpt-a", [])).toBe(false);
    // An answer from another host says nothing about this one.
    expect(newThreadFastSupported("codex", "host_2", "gpt-a", [fast])).toBe(false);
    // A thread that no longer runs the model still remembers its answer.
    const moved = summary({
      thread_id: "th_moved",
      harness: "codex",
      model: "gpt-b",
      fast_available: false,
      fast_models: { "gpt-a": true, "gpt-b": false },
    });
    expect(newThreadFastSupported("codex", "host_1", "gpt-a", [moved])).toBe(true);
    // An older daemon reports only the current model; the thread that ran it
    // still answers.
    const old = summary({
      harness: "codex",
      model: "gpt-a",
      fast_available: true,
    });
    expect(newThreadFastSupported("codex", "host_1", "gpt-a", [old])).toBe(true);
    // A harness with no fast tier never offers it, whatever a thread says.
    expect(
      newThreadFastSupported("claude_code", "host_1", "claude-sonnet-5-5", [
        summary({ harness: "claude_code", model: "claude-sonnet-5-5", fast_available: true }),
      ]),
    ).toBe(false);
  });

  it("labels modes and efforts in the harness's vocabulary", () => {
    expect(modeLabel("auto_accept_edits")).toBe("Auto-accept edits");
    expect(effortLabel("xhigh")).toBe("Extra high");
    expect(effortLabel("medium")).toBe("Medium");
    // An agent's own effort name is shown as it sent it.
    expect(effortLabel("turbo")).toBe("Turbo");
  });

  it("names modes and efforts in the active language", async () => {
    await setLocalePreference("ja");
    expect(modeLabel("full_access")).toBe("フルアクセス");
    expect(threadModeChoices("codex").map((choice) => choice.label)).toContain("フルアクセス");
    expect(effortLabel("xhigh")).toBe("超高");
    expect(effortLabel("turbo")).toBe("Turbo");
    expect(effortLabel("high")).toBe("高");
  });

  it("keeps an unlisted current model at the head of the picker", () => {
    const models = threadModelChoices("claude_code", "custom-model", [], ["proxy/model"]);
    expect(models[0]).toBe("custom-model");
    expect(models).toContain("proxy/model");
  });

  it("keeps the catalogue in place while choosing another model", () => {
    const models = ["first", "second", "third"];
    expect(threadModelChoices("codex", "second", [], [], models)).toEqual(models);
  });

  it("offers the live session's model catalogue before the detected list", () => {
    // Codex publishes `model/list` at session start; the picker offers those ids.
    const models = threadModelChoices(
      "codex",
      "model-a",
      [],
      [],
      ["model-a", "model-b"],
      ["model-c"],
    );
    expect(models).toEqual(["model-a", "model-b"]);

    // Before the first session the harness's detected list (and a configured
    // proxy's models) fills the picker; rein adds no model of its own.
    const detected = threadModelChoices(
      "codex",
      "default",
      [],
      ["proxy/model"],
      [],
      ["default", "model-c"],
    );
    // A placeholder (an older daemon's alias, an older thread's model) is
    // never offered.
    expect(detected).toEqual(["model-c", "proxy/model"]);
    expect(threadModelChoices("codex", "", [], [])).toEqual([]);
  });
});

afterEach(async () => {
  await setLocalePreference("en");
});
