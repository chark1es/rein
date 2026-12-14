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

export default defineConfig({
  plugins: [react(), tailwindcss(), emitBundleModulesPlugin()],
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
  build: {
    target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome105" : "safari15",
    minify: process.env.TAURI_ENV_DEBUG ? false : "oxc",
    sourcemap: Boolean(process.env.TAURI_ENV_DEBUG),
  },
});
