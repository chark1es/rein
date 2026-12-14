import { describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import { inheritedModel } from "./DelegateDialog";

await ensureNamespaces(["dialogs"]);

describe("inheritedModel", () => {
  it("keeps the parent's model when the child keeps the parent's harness", () => {
    expect(inheritedModel({ harness: "opencode", model: "provider/one" }, "opencode")).toBe(
      "provider/one",
    );
  });

  it("never carries a model across harnesses", () => {
    for (const harness of ["claude_code", "codex", "opencode", "antigravity"] as const) {
      // The child then starts on the harness's detected default (see
      // `useModelChoice`), never on a model rein names.
      expect(inheritedModel({ harness: "acp", model: "x" }, harness)).toBeNull();
    }
  });
});
