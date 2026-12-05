import { describe, expect, it } from "vitest";

import type { HarnessModel } from "@/gen";

import {
  choiceForCatalog,
  choiceForTarget,
  isModelPlaceholder,
  modelToSend,
  NO_CHOICE,
  pickModel,
  preferredModel,
  shownModel,
} from "./modelChoice";

function model(id: string, isDefault = false): HarnessModel {
  return { id, display_name: null, description: null, is_default: isDefault, efforts: [] };
}

describe("new-thread model choice", () => {
  it("starts on the model the harness reports as its default", () => {
    const models = [model("model-a"), model("model-b", true), model("model-c")];
    expect(choiceForTarget(models)).toEqual({ model: "model-b", picked: false });
  });

  it("never starts on a placeholder an older daemon still lists", () => {
    const models = [
      { ...model("default", true), display_name: "Default (Model C)" },
      model("model-c"),
      model("model-d"),
    ];
    expect(choiceForTarget(models)).toEqual({ model: "model-c", picked: false });
    expect(preferredModel([model("Default", true)])).toBe("");
  });

  it("falls back to the first detected model (a proxy list marks none)", () => {
    expect(preferredModel([model("proxy-a"), model("proxy-b")])).toBe("proxy-a");
  });

  it("stays empty while nothing is detected, so Start stays disabled", () => {
    expect(choiceForTarget([])).toEqual(NO_CHOICE);
    expect(choiceForCatalog(NO_CHOICE, [])).toBe(NO_CHOICE);
  });

  it("adopts the list when it arrives after the form opened", () => {
    const arrived = choiceForCatalog(NO_CHOICE, [model("model-a"), model("model-b", true)]);
    expect(arrived).toEqual({ model: "model-b", picked: false });
    // An unchanged list keeps the same object (no re-render churn).
    expect(choiceForCatalog(arrived, [model("model-a"), model("model-b", true)])).toBe(arrived);
  });

  it("never overwrites the person's choice with a later catalogue", () => {
    const picked = pickModel("model-c");
    expect(picked).toEqual({ model: "model-c", picked: true });
    expect(choiceForCatalog(picked, [model("model-a", true)])).toBe(picked);
    expect(choiceForCatalog(picked, [])).toBe(picked);
    // Clearing the field is a choice too: it is not refilled under the cursor.
    const cleared = pickModel("");
    expect(choiceForCatalog(cleared, [model("model-a", true)])).toBe(cleared);
  });

  it("starts over when the host or harness changes", () => {
    expect(choiceForTarget([model("model-a", true)])).toEqual({
      model: "model-a",
      picked: false,
    });
    expect(choiceForTarget([])).toEqual(NO_CHOICE);
  });

  it("starts on an inherited model as if it were chosen", () => {
    const inherited = choiceForTarget([model("model-a", true)], "parent-model");
    expect(inherited).toEqual({ model: "parent-model", picked: true });
    expect(choiceForCatalog(inherited, [model("other", true)])).toBe(inherited);
    expect(choiceForTarget([model("model-a", true)], null)).toEqual({
      model: "model-a",
      picked: false,
    });
    // A parent on the old placeholder is no inherited model.
    expect(choiceForTarget([model("model-a", true)], "default")).toEqual({
      model: "model-a",
      picked: false,
    });
  });

  it("follows the default when the list changes before the person picks", () => {
    const first = choiceForCatalog(NO_CHOICE, [model("proxy-a")]);
    const moved = choiceForCatalog(first, [model("model-z", true), model("proxy-a")]);
    expect(moved).toEqual({ model: "model-z", picked: false });
  });

  it("sends only a model the person picked; untouched, the harness resolves its own", () => {
    const native = [model("model-a"), model("model-b", true)];
    // Untouched on the reported default: the placeholder, so the harness's
    // configuration (which the probe may not see) decides at start.
    expect(modelToSend("model-b", false, native)).toBe("default");
    // Picked, even the same model: sent as it is.
    expect(modelToSend("model-b", true, native)).toBe("model-b");
    expect(modelToSend(" model-a ", true, native)).toBe("model-a");
    // A list that marks no default (a proxy catalogue) sends what it shows.
    expect(modelToSend("proxy-a", false, [model("proxy-a"), model("proxy-b")])).toBe("proxy-a");
    expect(modelToSend("", false, native)).toBe("");
  });

  it("shows a thread left on the placeholder on the harness's default model", () => {
    const models = [model("model-a"), model("model-b", true)];
    expect(shownModel("default", models)).toBe("model-b");
    expect(shownModel("", models)).toBe("model-b");
    expect(shownModel("model-a", models)).toBe("model-a");
    // Nothing detected: the thread's own value stands.
    expect(shownModel("default", [])).toBe("default");
    expect(isModelPlaceholder(" Default ")).toBe(true);
    expect(isModelPlaceholder("default-model")).toBe(false);
  });
});
