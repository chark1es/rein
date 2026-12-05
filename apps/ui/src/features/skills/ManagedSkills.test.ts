import { describe, expect, it } from "vitest";

import type { SkillForeignEntry } from "@/gen";
import { defaultChoice, managedRequest } from "./ManagedSkills";

function entry(id: string, kind: SkillForeignEntry["kind"]): SkillForeignEntry {
  return {
    id,
    name: id,
    description: "",
    version: "abc123",
    path: `/home/atlas/.claude/skills/${id}`,
    harnesses: ["claude_code"],
    link: false,
    kind,
  };
}

describe("managed-mode review", () => {
  it("keeps what the agent sees today unless told otherwise", () => {
    expect(defaultChoice(entry("a", "new"))).toBe("import");
    expect(defaultChoice(entry("b", "conflict"))).toBe("disable");
    expect(defaultChoice(entry("c", "in_registry"))).toBeNull();
  });

  it("splits choices into the request and never imports a conflict", () => {
    const foreign = [
      entry("new", "new"),
      entry("aside", "new"),
      entry("gone", "new"),
      entry("clash", "conflict"),
      entry("kept", "in_registry"),
    ];
    const plan = managedRequest(foreign, {
      aside: "disable",
      gone: "remove",
      clash: "import",
    });
    expect(plan).toEqual({
      import: ["new"],
      remove: ["gone"],
      disable: ["aside", "clash"],
    });
  });
});
