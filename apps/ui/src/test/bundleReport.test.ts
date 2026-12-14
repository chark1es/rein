import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";

/*
 * The startup bundle budget (ADR-114) must measure what index.html really
 * loads, whatever base the build used, and fail when it cannot: a report that
 * found no files would otherwise pass at 0 KB.
 */

const script = fileURLToPath(new URL("../../scripts/bundle-report.mjs", import.meta.url));
const made: string[] = [];

/** A built app: index.html naming its files as `prefix` + `assets/…`. */
function build(prefix: string, { entry = true }: { entry?: boolean } = {}): string {
  const dist = mkdtempSync(join(tmpdir(), "rein-bundle-"));
  made.push(dist);
  mkdirSync(join(dist, "assets"));
  writeFileSync(join(dist, "assets", "index-abc.js"), "console.log('app');\n".repeat(200));
  writeFileSync(join(dist, "assets", "vendor-def.js"), "export const v = 1;\n".repeat(100));
  writeFileSync(join(dist, "assets", "index-ghi.css"), "body{margin:0}\n".repeat(50));
  writeFileSync(
    join(dist, "index.html"),
    [
      "<!doctype html><html><head>",
      entry ? `<script type="module" crossorigin src="${prefix}assets/index-abc.js"></script>` : "",
      `<link rel="modulepreload" crossorigin href="${prefix}assets/vendor-def.js">`,
      `<link rel="stylesheet" crossorigin href="${prefix}assets/index-ghi.css">`,
      "</head><body><div id=root></div></body></html>",
    ].join("\n"),
  );
  return dist;
}

function report(dist: string, ...args: string[]) {
  const run = spawnSync(process.execPath, [script, dist, ...args], { encoding: "utf8" });
  return { status: run.status, out: run.stdout, err: run.stderr };
}

afterEach(() => {
  for (const dist of made.splice(0)) rmSync(dist, { recursive: true, force: true });
});

describe("bundle-report", () => {
  it("measures the entry, its preloads and its styles at the root base", () => {
    const result = report(build("/"));
    expect(result.status).toBe(0);
    expect(result.out).toContain("assets/index-abc.js");
    expect(result.out).toContain("assets/vendor-def.js");
    expect(result.out).toContain("assets/index-ghi.css");
  });

  it("measures a build made under a sub-path when told its base", () => {
    const dist = build("/app/");
    const result = report(dist, "--base", "/app/");
    expect(result.status).toBe(0);
    expect(result.out).toContain("assets/index-abc.js");
  });

  it("measures a build with relative URLs", () => {
    const result = report(build("./"), "--base", "./");
    expect(result.status).toBe(0);
    expect(result.out).toContain("assets/index-abc.js");
  });

  it("fails, rather than passing at 0 KB, when the URLs do not match the base", () => {
    const result = report(build("/app/"));
    expect(result.status).toBe(1);
    expect(result.err).toContain("--base");
  });

  it("fails when index.html has no entry script", () => {
    const result = report(build("/", { entry: false }));
    expect(result.status).toBe(1);
    expect(result.err).toContain("no module script");
  });

  it("fails when a forbidden heavy module leaks into a startup chunk", () => {
    const dist = build("/");
    writeFileSync(join(dist, "assets", "vendor-def.js"), 'export const x = "cm-content";\n');
    const result = report(dist);
    expect(result.status).toBe(1);
    expect(result.err).toContain("codemirror");
    expect(result.err).toContain("assets/vendor-def.js");
  });

  it("allows forbidden markers inside lazily loaded chunks outside index.html", () => {
    const dist = build("/");
    writeFileSync(
      join(dist, "assets", "lazy-ide.js"),
      'export const x = "cm-content xterm-viewport gfmTable CLIProxyAPI";\n',
    );
    const result = report(dist);
    expect(result.status).toBe(0);
  });
});
