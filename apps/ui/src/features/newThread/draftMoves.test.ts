import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * Every control in the open draft that moves it to another computer,
 * project or a chat goes through `moveDraftTo` or `moveDraftToChat`
 * (groups.ts), which carry the draft's group (ADR-145). A direct call to the
 * store would build a new draft without it. `openNewThread()` with no target
 * only opens the project chooser, whose choices go through the helpers.
 * (InboxStart opens the start screen's draft when no draft is open, so it
 * has no group to carry.)
 */
const files = ["NewThreadView.tsx", "ProjectChooser.tsx", "DraftMachineChip.tsx", "DraftHero.tsx"];

describe("draft moves in the new-thread screen", () => {
  for (const file of files) {
    it(`${file} moves the draft only through the group-carrying helpers`, () => {
      const source = readFileSync(new URL(`./${file}`, import.meta.url), "utf8").replace(
        /\/\/.*$|\/\*[\s\S]*?\*\//gm,
        "",
      );
      expect(source).not.toMatch(/\bopenNewThreadOn\s*\(/);
      expect(source).not.toMatch(/\bopenNewChat\s*\(/);
      expect(source).not.toMatch(/\bopenNewThread\s*\(\s*[^)\s]/);
    });
  }
});
