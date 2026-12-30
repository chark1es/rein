import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { build as viteBuild } from "vite";
import { afterEach, describe, expect, it } from "vitest";

import budget from "../../scripts/bundle-budget.json";
import { emitBundleModulesPlugin } from "../../vite.config";

/*
 * The startup bundle budget (ADR-114) must measure what index.html really
 * loads, whatever base the build used, and fail when it cannot: a report that
 * found no files would otherwise pass at 0 KB. It also verifies emitted module
 * IDs in `.vite/bundle-modules.json` so forbidden heavy modules and non-startup
 * i18n namespaces cannot leak into the static startup graph.
 */

const script = fileURLToPath(new URL("../../scripts/bundle-report.mjs", import.meta.url));
const made: string[] = [];

type ChunkMeta = Record<string, { isEntry: boolean; imports: string[]; modules: string[] }>;
type ModuleGraph = Record<string, string[]>;

/** A built app: index.html naming its files as `prefix` + `assets/…`. */
function buildFixture(
  prefix: string,
  {
    entry = true,
    chunks,
    graph,
  }: { entry?: boolean; chunks?: ChunkMeta; graph?: ModuleGraph } = {},
): string {
  const dist = mkdtempSync(join(tmpdir(), "rein-bundle-"));
  made.push(dist);
  mkdirSync(join(dist, "assets"));
  mkdirSync(join(dist, ".vite"));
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
  const meta: ChunkMeta = chunks ?? {
    "assets/index-abc.js": {
      isEntry: true,
      imports: ["assets/vendor-def.js"],
      modules: ["src/main.tsx"],
    },
    "assets/vendor-def.js": {
      isEntry: false,
      imports: [],
      modules: ["node_modules/react/index.js"],
    },
  };
  writeFileSync(
    join(dist, ".vite", "bundle-modules.json"),
    JSON.stringify(graph ? { chunks: meta, graph } : { chunks: meta }),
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
    const result = report(buildFixture("/"));
    expect(result.status).toBe(0);
    expect(result.out).toContain("assets/index-abc.js");
    expect(result.out).toContain("assets/vendor-def.js");
    expect(result.out).toContain("assets/index-ghi.css");
  });

  it("measures a build made under a sub-path when told its base", () => {
    const dist = buildFixture("/app/");
    const result = report(dist, "--base", "/app/");
    expect(result.status).toBe(0);
    expect(result.out).toContain("assets/index-abc.js");
  });

  it("measures a build with relative URLs", () => {
    const result = report(buildFixture("./"), "--base", "./");
    expect(result.status).toBe(0);
    expect(result.out).toContain("assets/index-abc.js");
  });

  it("fails, rather than passing at 0 KB, when the URLs do not match the base", () => {
    const result = report(buildFixture("/app/"));
    expect(result.status).toBe(1);
    expect(result.err).toContain("--base");
  });

  it("fails when index.html has no entry script", () => {
    const result = report(buildFixture("/", { entry: false }));
    expect(result.status).toBe(1);
    expect(result.err).toContain("no module script");
  });

  it("fails when a forbidden module ID is in the static startup graph, and allows it in a lazy chunk", () => {
    const badDist = buildFixture("/", {
      chunks: {
        "assets/index-abc.js": {
          isEntry: true,
          imports: ["assets/vendor-def.js"],
          modules: ["src/main.tsx"],
        },
        "assets/vendor-def.js": {
          isEntry: false,
          imports: [],
          modules: ["node_modules/react-markdown/lib/index.js"],
        },
      },
    });
    const bad = report(badDist);
    expect(bad.status).toBe(1);
    expect(bad.err).toContain("react-markdown");
    expect(bad.err).toContain("assets/vendor-def.js");

    const goodDist = buildFixture("/", {
      chunks: {
        "assets/index-abc.js": {
          isEntry: true,
          imports: ["assets/vendor-def.js"],
          modules: ["src/main.tsx"],
        },
        "assets/vendor-def.js": {
          isEntry: false,
          imports: [],
          modules: ["node_modules/react/index.js"],
        },
        "assets/lazy-md.js": {
          isEntry: false,
          imports: [],
          modules: [
            "node_modules/react-markdown/lib/index.js",
            "src/features/attachments/ImageAnnotator.tsx",
          ],
        },
      },
    });
    expect(report(goodDist).status).toBe(0);
  });

  it("keeps screen styles out of startup even when CSS imports are inlined", () => {
    // Tailwind can inline an @import without leaving the imported module ID in a chunk.
    const styles = budget.forbiddenInStartup.find((rule) => rule.id === "lazy-styles");
    expect(styles?.modules).toContain("src/styles/usage.css");
    const root = new URL("../../", import.meta.url);
    const startup = ["globals", "quiet", "tokens", "phone"]
      .map((name) => readFileSync(new URL(`src/styles/${name}.css`, root), "utf8"))
      .join("\n")
      .replace(/\/\*[\s\S]*?\*\//g, "");
    for (const path of styles?.modules ?? []) {
      expect(startup).not.toContain(path.slice(path.lastIndexOf("/") + 1));
    }
  });

  it("catches a real forbidden static import in a Vite build while allowing a dynamic import of the same module", async () => {
    const workspace = mkdtempSync(join(tmpdir(), "rein-vite-guard-"));
    made.push(workspace);
    const makeProject = async (name: string, entrySource: string) => {
      const root = join(workspace, name);
      const outDir = join(root, "dist");
      mkdirSync(join(root, "src/features/attachments"), { recursive: true });
      writeFileSync(
        join(root, "index.html"),
        '<!doctype html><html><body><script type="module" src="/src/main.ts"></script></body></html>',
      );
      writeFileSync(
        join(root, "src/features/attachments/ImageAnnotator.tsx"),
        "export function ImageAnnotator() { return 'annotator'; }\n",
      );
      writeFileSync(join(root, "src/main.ts"), entrySource);
      await viteBuild({
        root,
        configFile: false,
        logLevel: "silent",
        plugins: [emitBundleModulesPlugin()],
        build: { outDir, minify: true },
      });
      return { root, outDir };
    };

    // Real static import of ImageAnnotator fails even after minification strips identifiers.
    const leaked = await makeProject(
      "static-leak",
      `import { ImageAnnotator } from "./features/attachments/ImageAnnotator.tsx";
console.log(ImageAnnotator());\n`,
    );
    const leakedRes = report(leaked.outDir, "--src-root", leaked.root);
    expect(leakedRes.status).toBe(1);
    expect(leakedRes.err).toContain("ImageAnnotator");

    // Dynamic import of the exact same module passes because it stays out of the static graph.
    const lazy = await makeProject(
      "lazy-ok",
      `export const load = () => import("./features/attachments/ImageAnnotator.tsx");
console.log(typeof load);\n`,
    );
    const lazyRes = report(lazy.outDir, "--src-root", lazy.root);
    expect(lazyRes.status).toBe(0);
  });

  it("fails when a startup source module calls imperative i18n.t or useTranslation with a non-startup namespace", () => {
    const srcRoot = mkdtempSync(join(tmpdir(), "rein-i18n-guard-"));
    made.push(srcRoot);
    mkdirSync(join(srcRoot, "src"), { recursive: true });
    writeFileSync(
      join(srcRoot, "src", "boot.ts"),
      `export const label = () => i18n.t("settings:devices.autoName.browser");\n`,
    );
    const dist = buildFixture("/", {
      chunks: {
        "assets/index-abc.js": {
          isEntry: true,
          imports: [],
          modules: ["src/boot.ts"],
        },
      },
    });
    const res = report(dist, "--src-root", srcRoot);
    expect(res.status).toBe(1);
    expect(res.err).toContain("settings:devices.autoName.browser");
  });

  /** A source tree with `files` (path -> source) for the i18n guards to read. */
  function sourceTree(files: Record<string, string>): string {
    const root = mkdtempSync(join(tmpdir(), "rein-i18n-src-"));
    made.push(root);
    for (const [path, source] of Object.entries(files)) {
      mkdirSync(join(root, path, ".."), { recursive: true });
      writeFileSync(join(root, path), source);
    }
    return root;
  }

  function startupWith(modules: string[]) {
    return buildFixture("/", {
      chunks: { "assets/index-abc.js": { isEntry: true, imports: [], modules } },
    });
  }

  it("rejects feature code pulled into startup by shell controls and account cleanup", () => {
    const modules = [
      "src/features/attachments/blobCache.ts",
      "src/features/worktrees/RunSetup.tsx",
      "src/features/mcp/store.ts",
      "src/features/notifications/devicePush.ts",
      "src/styles/threadDetails.css",
      "src/lib/promptStash.ts",
    ];
    const result = report(startupWith(modules));
    expect(result.status).toBe(1);
    for (const path of modules) expect(result.err).toContain(path);
  });

  it.each([
    ["the { ns } option", `export const label = () => i18n.t("page.label", { ns: "settings" });\n`],
    ["getFixedT", `export const t = i18n.getFixedT(null, "settings");\n`],
    [
      "getFixedT with a key prefix",
      `export const t = i18n.getFixedT(null, "settings", "devices");\n`,
    ],
  ])("fails when a startup module reads a lazy namespace through %s", (_form, source) => {
    const srcRoot = sourceTree({ "src/boot.ts": source });
    const res = report(startupWith(["src/boot.ts"]), "--src-root", srcRoot);
    expect(res.status).toBe(1);
    expect(res.err).toContain('"settings" is not a startup namespace');
  });

  it("fails on a lazy locale catalogue in the startup graph even when nothing calls t() on it", () => {
    const composer = report(startupWith(["src/main.tsx", "src/lib/i18n/locales/en/composer.json"]));
    expect(composer.status).toBe(1);
    expect(composer.err).toContain("src/lib/i18n/locales/en/composer.json");

    // A startup namespace in another language loads lazily too.
    const spanish = report(startupWith(["src/main.tsx", "src/lib/i18n/locales/es/common.json"]));
    expect(spanish.status).toBe(1);
    expect(spanish.err).toContain("src/lib/i18n/locales/es/common.json");

    // The four startup English files are allowed.
    const english = report(
      startupWith([
        "src/main.tsx",
        "src/lib/i18n/locales/en/common.json",
        "src/lib/i18n/locales/en/threadShell.json",
      ]),
    );
    expect(english.status).toBe(0);
  });

  describe("each lazy screen's namespaces", () => {
    const loaders = (threadNamespaces: string) => `
export const PANE_NAMESPACES = {
  threadPane: [${threadNamespaces}],
} as const satisfies Record<string, readonly Namespace[]>;

const threadPane = lazyPane(
  () => import("@/components/thread/ThreadPane").then((module) => module?.ThreadPane),
  PANE_NAMESPACES.threadPane,
);
`;
    const files = (threadNamespaces: string) => ({
      "src/components/shell/lazyPanes.tsx": loaders(threadNamespaces),
      "src/components/thread/ThreadPane.tsx":
        'import { Badge } from "./Badge";\nconst { t } = useTranslation(["composer"]);\n',
      "src/components/thread/Badge.tsx": 'export const Badge = () => issueStateLabel("open");\n',
      "src/features/issues/store.ts":
        'export const issueStateLabel = () => i18n.t("issues:state.open");\n',
    });
    const dist = () =>
      buildFixture("/", {
        chunks: {
          "assets/index-abc.js": {
            isEntry: true,
            imports: [],
            modules: ["src/main.tsx", "src/components/shell/lazyPanes.tsx"],
          },
          "assets/ThreadPane-x.js": {
            isEntry: false,
            imports: [],
            modules: [
              "src/components/thread/ThreadPane.tsx",
              "src/components/thread/Badge.tsx",
              "src/features/issues/store.ts",
            ],
          },
        },
        graph: {
          "src/main.tsx": ["src/components/shell/lazyPanes.tsx"],
          "src/components/shell/lazyPanes.tsx": [],
          "src/components/thread/ThreadPane.tsx": ["src/components/thread/Badge.tsx"],
          "src/components/thread/Badge.tsx": ["src/features/issues/store.ts"],
          "src/features/issues/store.ts": [],
        },
      });

    it("fails when a screen's static code reads a namespace its loader does not await", () => {
      const res = report(dist(), "--src-root", sourceTree(files('"composer"')));
      expect(res.status).toBe(1);
      expect(res.err).toContain(
        'threadPane (PANE_NAMESPACES): src/features/issues/store.ts reads "issues:state.open"',
      );
    });

    it("tells a thread's id from a text of the thread's own namespace", () => {
      const badge = (source: string) => ({
        ...files('"composer", "issues"'),
        "src/components/thread/Badge.tsx": source,
      });
      const id = report(
        dist(),
        "--src-root",
        sourceTree(badge("const key = `thread:$" + "{id}`;\n")),
      );
      expect(id.err).toBe("");
      expect(id.status).toBe(0);
      const text = report(
        dist(),
        "--src-root",
        sourceTree(badge('export const Badge = () => i18n.t("thread:find.label");\n')),
      );
      expect(text.status).toBe(1);
      expect(text.err).toContain('reads "thread:find.label"');
    });

    it("passes once the loader declares it", () => {
      const res = report(dist(), "--src-root", sourceTree(files('"composer", "issues"')));
      expect(res.status).toBe(0);
    });

    it("counts hooks too: a namespace a hook asks for must be awaited", () => {
      const res = report(dist(), "--src-root", sourceTree(files('"issues"')));
      expect(res.status).toBe(1);
      expect(res.err).toContain('useTranslation("composer")');
    });

    it("fails when a loader does not take its list from the exported table", () => {
      const tree = sourceTree({
        ...files('"composer", "issues"'),
        "src/components/shell/lazyPanes.tsx": loaders('"composer", "issues"').replace(
          "PANE_NAMESPACES.threadPane,",
          '["composer", "issues"],',
        ),
      });
      const res = report(dist(), "--src-root", tree);
      expect(res.status).toBe(1);
      expect(res.err).toContain("must take its namespaces from PANE_NAMESPACES");
    });
  });
});
