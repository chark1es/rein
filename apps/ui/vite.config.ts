import { mkdirSync, writeFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { fileURLToPath, URL } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

function normalizeModuleId(id: string, root: string): string {
  const clean = id
    .replace(/^\0/, "")
    .replace(/[?#].*$/, "")
    .replace(/\\/g, "/");
  const nodeModulesMarker = "/node_modules/";
  const lastNodeModules = clean.lastIndexOf(nodeModulesMarker);
  if (lastNodeModules !== -1) {
    return clean.slice(lastNodeModules + 1);
  }
  const normalizedRoot = root.replace(/\\/g, "/").replace(/\/+$/, "");
  if (clean.startsWith(`${normalizedRoot}/`)) {
    return clean.slice(normalizedRoot.length + 1);
  }
  return relative(normalizedRoot, clean).replace(/\\/g, "/");
}

/**
 * Emits the exact module IDs and static chunk imports for every built JS chunk
 * into `<outDir>/.vite/bundle-modules.json`, so `scripts/bundle-report.mjs` can
 * guard the static startup graph by real module IDs instead of minified text.
 */
export function emitBundleModulesPlugin(): Plugin {
  let root = process.cwd();
  let configuredOutDir = "dist";
  return {
    name: "rein-emit-bundle-modules",
    apply: "build",
    configResolved(config) {
      root = config.root;
      configuredOutDir = config.build.outDir;
    },
    writeBundle(options, bundle) {
      const outDir = options.dir ?? resolve(root, configuredOutDir);
      const chunks: Record<string, { isEntry: boolean; imports: string[]; modules: string[] }> = {};
      for (const item of Object.values(bundle)) {
        if (item.type !== "chunk") continue;
        chunks[item.fileName] = {
          isEntry: item.isEntry,
          imports: [...item.imports],
          modules: item.moduleIds.map((id) => normalizeModuleId(id, root)),
        };
      }
      // The static import graph of the app's own modules, so the report can
      // follow one lazy screen's code exactly, not every module that happens
      // to share its chunks.
      const graph: Record<string, string[]> = {};
      for (const id of this.getModuleIds()) {
        const moduleId = normalizeModuleId(id, root);
        if (!moduleId.startsWith("src/")) continue;
        const imports = (this.getModuleInfo(id)?.importedIds ?? [])
          .map((imported) => normalizeModuleId(imported, root))
          .filter((imported) => imported.startsWith("src/"));
        graph[moduleId] = [...new Set(imports)].sort();
      }
      const metaDir = join(outDir, ".vite");
      mkdirSync(metaDir, { recursive: true });
      writeFileSync(
        join(metaDir, "bundle-modules.json"),
        `${JSON.stringify({ chunks, graph }, null, 2)}\n`,
      );
    },
  };
}

/**
 * The first static import cycle between chunks, as `a -> b -> a`, or null.
 *
 * A chunk in a cycle can run before the chunk it imports from has defined its
 * exports, which blanks the app at boot (t3code #25295). Dynamic imports
 * cannot cause that and are not followed.
 */
export function findChunkCycle(imports: Record<string, readonly string[]>): string | null {
  const done = new Set<string>();
  const visit = (file: string, path: string[]): string | null => {
    if (done.has(file)) return null;
    const start = path.indexOf(file);
    if (start !== -1) return [...path.slice(start), file].join(" -> ");
    for (const imported of imports[file] ?? []) {
      const cycle = visit(imported, [...path, file]);
      if (cycle) return cycle;
    }
    done.add(file);
    return null;
  };
  for (const file of Object.keys(imports)) {
    const cycle = visit(file, []);
    if (cycle) return cycle;
  }
  return null;
}

/** Fails `vite build` when the emitted chunks import each other in a cycle. */
export function chunkCycleGuardPlugin(): Plugin {
  return {
    name: "rein-chunk-cycle-guard",
    apply: "build",
    generateBundle(_options, bundle) {
      const imports: Record<string, readonly string[]> = {};
      for (const item of Object.values(bundle)) {
        if (item.type === "chunk") imports[item.fileName] = item.imports;
      }
      const cycle = findChunkCycle(imports);
      if (cycle) this.error(`Chunk import cycle: ${cycle}`);
    },
  };
}

/**
 * The React Compiler (ADR-215), run natively through `oxc-transform-react`.
 * Annotation mode: it compiles only components and hooks that open with a
 * `"use memo"` directive, so hand-memoised code elsewhere (custom `memo`
 * comparators, memoised turn items) is left exactly as written.
 * `src/reactCompilerCoverage.test.ts` fails when a covered file bails out.
 */
export const reactCompiler = { compilationMode: "annotation" } as const;

export default defineConfig({
  plugins: [
    react({ compiler: reactCompiler }),
    tailwindcss(),
    emitBundleModulesPlugin(),
    chunkCycleGuardPlugin(),
  ],
  resolve: {
    alias: {
      "@": fileURLToPath(new URL("./src", import.meta.url)),
    },
  },
  // Tauri expects a fixed port and must not fall back to another one.
  clearScreen: false,
  server: {
    host: "127.0.0.1",
    port: 1420,
    strictPort: true,
  },
  envPrefix: ["VITE_", "TAURI_ENV_*"],
  // Mermaid's worker (ADR-272) fetches only the kinds of diagram it draws.
  worker: { format: "es" },
  build: {
    target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome105" : "safari15",
    minify: process.env.TAURI_ENV_DEBUG ? false : "oxc",
    sourcemap: Boolean(process.env.TAURI_ENV_DEBUG),
  },
});
