import { describe, expect, it } from "vitest";

import type { RuntimeMode } from "@/gen";

import {
  launchChoices,
  offeredModes,
  permissionChoices,
  permissionInForce,
} from "./delegateLaunch";

const MODES: RuntimeMode[] = ["plan", "approval_required", "auto_accept_edits", "full_access"];

describe("a delegated child's permissions", () => {
  it("offers the parent's mode and only stricter ones", () => {
    const offered = (parent: RuntimeMode) =>
      permissionChoices(parent, null).map((choice) => choice.value);
    expect(offered("full_access")).toEqual([
      "inherit",
      "auto_accept_edits",
      "approval_required",
      "plan",
    ]);
    expect(offered("auto_accept_edits")).toEqual(["inherit", "approval_required", "plan"]);
    expect(offered("approval_required")).toEqual(["inherit", "plan"]);
    expect(offered("plan")).toEqual(["inherit"]);
  });

  it("marks what the harness cannot run", () => {
    const codex = permissionChoices("full_access", offeredModes("codex", null));
    expect(codex.filter((choice) => !choice.available).map((choice) => choice.value)).toEqual([
      "plan",
    ]);
    expect(permissionChoices("plan", offeredModes("codex", null))[0]?.available).toBe(false);
  });

  it("knows an agent's modes only once it was checked", () => {
    expect(offeredModes("acp", { modeIds: [], checked: false })).toBeNull();
    expect(offeredModes("acp", { modeIds: [], checked: true })).toEqual(["approval_required"]);
    expect(offeredModes("acp", { modeIds: ["ask", "acceptEdits"], checked: true })).toEqual([
      "approval_required",
      "auto_accept_edits",
    ]);
  });

  it("never falls back to more than was picked", () => {
    for (const parent of MODES) {
      for (const offered of [[], ...MODES.map((mode) => [mode]), MODES]) {
        const choices = permissionChoices(parent, offered);
        for (const picked of choices) {
          const value = permissionInForce(picked.value, parent, choices);
          const mode = choices.find((choice) => choice.value === value)?.mode;
          if (mode) expect(MODES.indexOf(mode)).toBeLessThanOrEqual(MODES.indexOf(picked.mode));
          if (picked.available) expect(value).toBe(picked.value);
        }
      }
    }
    // Plan was picked, then a harness without one: the person chooses again.
    const codex = permissionChoices("full_access", offeredModes("codex", null));
    expect(permissionInForce("plan", "full_access", codex)).toBeNull();
  });
});

describe("the choices sent", () => {
  it("leaves out what was not chosen", () => {
    expect(
      launchChoices({ title: " ", role: "", permission: "inherit", agentId: null }),
    ).toEqual({});
  });

  it("asks for plan mode apart from a permission mode", () => {
    expect(
      launchChoices({
        title: " Retry audit ",
        role: "reviewer",
        permission: "plan",
        agentId: "deepseek",
      }),
    ).toEqual({ title: "Retry audit", role: "reviewer", plan: true, agent_id: "deepseek" });
    expect(
      launchChoices({ title: "", role: "", permission: "approval_required", agentId: null }),
    ).toEqual({ mode: "approval_required" });
  });
});
