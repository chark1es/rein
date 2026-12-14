import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/** A file's source without its comments. */
function code(path: string): string {
  return readFileSync(new URL(path, import.meta.url), "utf8").replace(
    /\/\/.*$|\/\*[\s\S]*?\*\//gm,
    "",
  );
}

/** One top-level function's body in `source`, up to the next top-level declaration. */
function functionBody(source: string, name: string): string {
  const start = source.indexOf(`export function ${name}(`);
  if (start < 0) throw new Error(`no ${name}`);
  const next = source.slice(start + 1).search(/\n(?:export )?(?:async )?function /);
  return next < 0 ? source.slice(start) : source.slice(start, start + 1 + next);
}

const opensDraft = [/\bopenNewThreadOn\s*\(/, /\bopenNewChat\s*\(/, /\bopenNewThread\s*\(/];

/**
 * Every control in the open draft that moves it to another computer,
 * project or a chat goes through `moveDraftTo` or `moveDraftToChat`
 * (groups.ts), which carry the draft's group (ADR-145). A direct call to the
 * store would build a new draft without it. `openNewThread()` with no target
 * only opens the project chooser, whose choices go through the helpers.
 * (InboxStart opens the start screen's draft when no draft is open, so it
 * has no group to carry.)
 *
 * A move made later ("Add project…", continued by `closeAddProject` once the
 * dialog closes) is decided in the chooser through `moveDraftAfterAdd`, and
 * the store only runs it; a draft the store copies (one it parks under a
 * dialog, or reopens) goes through `copyDraft`, which keeps the person's
 * choice to start outside the group.
 */
const files = ["NewThreadView.tsx", "ProjectChooser.tsx", "DraftMachineChip.tsx", "DraftHero.tsx"];

describe("draft moves in the new-thread screen", () => {
  for (const file of files) {
    it(`${file} moves the draft only through the group-carrying helpers`, () => {
      const source = code(`./${file}`);
      expect(source).not.toMatch(/\bopenNewThreadOn\s*\(/);
      expect(source).not.toMatch(/\bopenNewChat\s*\(/);
      expect(source).not.toMatch(/\bopenNewThread\s*\(\s*[^)\s]/);
    });
  }

  it("'Add project…' continues the draft only through the move the chooser decided", () => {
    const chooser = code("./ProjectChooser.tsx");
    expect(chooser).toMatch(/\bbeginAddThenThread\s*\(\s*moveDraftAfterAdd\s*\(\s*\)\s*\)/);
    expect(chooser.match(/\bbeginAddThenThread\s*\(/g)).toHaveLength(1);
    const close = functionBody(code("../../lib/store/appStore.ts"), "closeAddProject");
    expect(close).toMatch(/\.continueInto\s*\(/);
    for (const opens of opensDraft) {
      expect(close).not.toMatch(opens);
      expect(code("./continueAfterAdd.ts")).not.toMatch(opens);
    }
  });

  it("the store copies a draft only through copyDraft", () => {
    const store = code("../../lib/store/appStore.ts");
    // A spread of a draft makes a new object, which would forget the opt-out.
    expect(store).not.toMatch(/\{\s*\.\.\.(?:[\w.]*\.)?(?:preset|newThreadPreset|draft)\b/);
    expect(store).toMatch(/\bcopyDraft\s*\(\s*preset\s*\)/);
    expect(store).toMatch(/\bcopyDraft\s*\(\s*newThreadPreset\b/);
  });
});
