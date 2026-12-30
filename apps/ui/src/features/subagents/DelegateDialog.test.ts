import { describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import { inheritedModel, sentModel } from "./DelegateDialog";

await ensureNamespaces(["dialogs", "thread"]);

describe("inheritedModel", () => {
  it("keeps the parent's model when the child keeps the parent's harness", () => {
    expect(inheritedModel({ harness: "opencode", model: "provider/one" }, "opencode")).toBe(
      "provider/one",
    );
  });

  it("carries the parent's model to another computer only if that computer offers it", () => {
    const parent = { harness: "codex" as const, model: "gpt-here-only" };
    const model = (id: string) => ({
      id,
      display_name: null,
      description: null,
      is_default: false,
      efforts: [],
    });
    const other = [model("gpt-there")];
    // Not loaded yet: nothing is carried, so a late list can't be overruled.
    expect(inheritedModel(parent, "codex", null)).toBeNull();
    expect(inheritedModel(parent, "codex", other)).toBeNull();
    expect(inheritedModel(parent, "codex", [...other, model("gpt-here-only")])).toBe(
      "gpt-here-only",
    );
  });

  it("carries an ACP agent's model only to that agent, on this computer", () => {
    const parent = { harness: "acp" as const, model: "deep-1", agent_id: "deepseek" };
    expect(inheritedModel(parent, "acp", undefined, "deepseek")).toBe("deep-1");
    expect(inheritedModel(parent, "acp", undefined, "other")).toBeNull();
    // The same id on another computer is another agent.
    expect(inheritedModel(parent, "acp", [], "deepseek")).toBeNull();
  });

  it("never carries a model across harnesses", () => {
    for (const harness of ["claude_code", "codex", "opencode", "antigravity"] as const) {
      // The child then starts on the harness's detected default (see
      // `useModelChoice`), never on a model rein names.
      expect(inheritedModel({ harness: "acp", model: "x" }, harness)).toBeNull();
    }
  });
});

describe("sentModel", () => {
  it("leaves a placeholder to this computer's daemon and names it for another", () => {
    expect(sentModel("default", false)).toBeNull();
    expect(sentModel("", false)).toBeNull();
    expect(sentModel("default", true)).toBe("default");
    expect(sentModel("", true)).toBe("default");
    expect(sentModel("gpt-there", true)).toBe("gpt-there");
    expect(sentModel("gpt-here", false)).toBe("gpt-here");
  });
});
