import { spawnSync } from "node:child_process";

function run(args) {
  const result = spawnSync(process.execPath, args, { stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}

// CI and release workflows run `typecheck` in its own job/step and set
// REIN_SKIP_TYPECHECK=1 so desktop, mobile, OTA and bundle builds do not
// re-run a ~55s `tsc --noEmit` before the ~2s `vite build`.
if (process.env.REIN_SKIP_TYPECHECK !== "1") {
  run(["run", "typecheck"]);
}
run(["x", "vite", "build"]);
