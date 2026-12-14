import { describe, expect, it } from "vitest";
import type { SkillForeignEntry } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { choicesFor, defaultChoice, managedChoices } from "./ManagedSkills";

await ensureNamespaces(["dialogs", "library"]);

function entry(
  id: string,
  kind: SkillForeignEntry["kind"],
  patch: Partial<SkillForeignEntry> = {},
): SkillForeignEntry {
  return {
    id,
    name: id,
    description: "",
    version: "abc123",
    path: `/home/atlas/.claude/skills/${id}`,
    harnesses: ["claude_code"],
    link: false,
    kind,
    in_place: kind === "in_registry",
    clash: false,
    ...patch,
  };
}

describe("managed-mode review", () => {
  it("keeps what the agent sees today unless told otherwise", () => {
    expect(defaultChoice(entry("a", "new"))).toBe("import");
    expect(defaultChoice(entry("b", "conflict"))).toBe("disable");
    expect(defaultChoice(entry("c", "in_registry"))).toBe("keep");
  });

  it("gives every kind of folder, the registry's included, a real choice", () => {
    expect(choicesFor(entry("a", "new"))).toEqual(["import", "disable", "remove"]);
    expect(choicesFor(entry("b", "in_registry"))).toEqual(["keep", "disable", "remove"]);
    expect(choicesFor(entry("c", "conflict"))).toEqual(["disable", "remove"]);
  });

  // P1 (#4): every reviewed folder is sent with its own explicit action, so
  // a Move aside cannot be overridden by another folder's import.
  it("sends one explicit action per folder and never an invalid one", () => {
    const foreign = [
      entry("new", "new"),
      entry("aside", "new"),
      entry("gone", "new"),
      entry("clash", "conflict"),
      entry("kept", "in_registry"),
      entry("elsewhere", "in_registry", { in_place: false }),
    ];
    const plan = managedChoices(foreign, {
      aside: "disable",
      gone: "remove",
      clash: "import",
      elsewhere: "disable",
    });
    expect(plan).toEqual([
      { id: "new", action: "import" },
      { id: "aside", action: "disable" },
      { id: "gone", action: "remove" },
      { id: "clash", action: "disable" },
      { id: "kept", action: "keep" },
      { id: "elsewhere", action: "disable" },
    ]);
  });
});
