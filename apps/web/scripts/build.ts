/**
 * Builds the hosted web app (ADR-098): the real rein UI, talking to real
 * daemons through the relay that serves it at `/app/`.
 *
 * It is the same React bundle as the desktop and phone shells, built with
 * `--base /app/` and `VITE_REIN_WEB_HOSTED=1`, never in mock mode. The output
 * in `apps/web/dist` is the `/app/` directory: `deploy/site.Dockerfile` copies
 * it into the relay's web directory beside the website and the `/demo/`.
 */
import { spawnSync } from "node:child_process";
import { cp, mkdir, readFile, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import {
  APP_BASE,
  hostedIndex,
  MCP_APP_LOADER_FILE,
  manifest,
  PREVIEW_LOADER_FILE,
  previewLoader,
} from "./hosted";

const ui = fileURLToPath(new URL("../../ui/", import.meta.url));
const out = fileURLToPath(new URL("../dist/", import.meta.url));
const icons = fileURLToPath(new URL("../static/", import.meta.url));
const vite = fileURLToPath(new URL("../../ui/node_modules/vite/bin/vite.js", import.meta.url));

// The mock daemon must never be the hosted app's daemon.
const env = { ...process.env, VITE_REIN_WEB_HOSTED: "1" };
delete env.VITE_REIN_MOCK;

const result = spawnSync(
  process.execPath,
  [vite, "build", "--base", APP_BASE, "--outDir", out, "--emptyOutDir"],
  { cwd: ui, stdio: "inherit", env },
);
if (result.status !== 0) process.exit(result.status ?? 1);

await mkdir(`${out}icons`, { recursive: true });
await cp(icons, `${out}icons`, { recursive: true });
await writeFile(`${out}${PREVIEW_LOADER_FILE}`, previewLoader());
// The same loader under its own path, which the relay serves with the MCP
// App policy (ADR-149).
await writeFile(`${out}${MCP_APP_LOADER_FILE}`, previewLoader());
await writeFile(`${out}manifest.webmanifest`, `${JSON.stringify(manifest(), null, 2)}\n`);
const index = `${out}index.html`;
await writeFile(index, hostedIndex(await readFile(index, "utf8")));

console.log(`Built the hosted web app into ${out} (served at ${APP_BASE})`);
