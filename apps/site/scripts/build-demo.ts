/**
 * Builds the real rein UI in mock mode under `dist/demo/`, so the website's
 * "Live demo" runs the shipping app on demo data with no daemon behind it.
 *
 * The app's router honours Vite's base path, and `VITE_REIN_MOCK=1` keeps the
 * mock daemon in a production bundle (apps/ui/src/lib/client/config.ts).
 */
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ui = fileURLToPath(new URL("../../ui/", import.meta.url));
const out = fileURLToPath(new URL("../dist/demo/", import.meta.url));

const vite = fileURLToPath(new URL("../../ui/node_modules/vite/bin/vite.js", import.meta.url));
const result = spawnSync(
  process.execPath,
  [vite, "build", "--base", "/demo/", "--outDir", out, "--emptyOutDir"],
  { cwd: ui, stdio: "inherit", env: { ...process.env, VITE_REIN_MOCK: "1" } },
);
if (result.status !== 0) process.exit(result.status ?? 1);
console.log(`Built the live demo into ${out}`);
