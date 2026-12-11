import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { describe, expect, it } from "vitest";

/**
 * Machine-specific actions capture their computer when they start (ADR-134):
 * projects, drafts and their starts, clones, Add project and the sidebar send
 * through `machineRef(key)` (or a client a thread's target names), never
 * through `getClient()`, which is whichever computer is in front by the time
 * a reply comes. A new caller in these places fails here instead of
 * misrouting a reply after a front change.
 */
const SRC = resolve(__dirname, "../..");
const ROUTED = [
  "features/projects",
  "features/newThread",
  "components/inbox",
  "components/shell/Sidebar.tsx",
  "hooks/use-inbox-input.ts",
];

function sources(path: string): string[] {
  const full = join(SRC, path);
  if (!statSync(full).isDirectory()) return [full];
  return readdirSync(full).flatMap((entry) => sources(join(path, entry)));
}

describe("machine-specific actions are routed by the computer they started on (ADR-134)", () => {
  const files = ROUTED.flatMap(sources).filter(
    (file) => /\.tsx?$/.test(file) && !/\.test\.tsx?$/.test(file),
  );

  it("covers the modules it names", () => {
    expect(files.length).toBeGreaterThan(10);
  });

  it.each(files.map((file) => [relative(SRC, file), file]))(
    "%s never asks getClient()",
    (_, file) => {
      const text = readFileSync(file, "utf8");
      expect(text).not.toMatch(/\bgetClient\b/);
    },
  );
});
