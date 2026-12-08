#!/usr/bin/env node
// The phone app's runtime fingerprint for over-the-air interface updates
// (ADR-120, docs/mobile-ota.md): a SHA-256 over everything native the web
// interface talks to. A phone only takes an interface bundle built for its
// own fingerprint, the way Expo matches a runtimeVersion.
//
// Usage:
//   node scripts/ota-fingerprint.mjs          # the fingerprint
//   node scripts/ota-fingerprint.mjs --env    # KEY=value lines for $GITHUB_ENV
//
// Runs under node or bun with no packages, so the Linux and macOS release jobs
// compute the same value.
//
// What counts (tracked files only, so `gen/`, `target/` and other generated
// or ignored files never do):
//   apps/mobile/src-tauri/**   the shell: Rust commands, plugins, Cargo.lock,
//                              capabilities, tauri.conf.json, Info.plist
//   apps/mobile/native/**      the Android overlay and the Swift packages
//   apps/mobile/package.json   the Tauri plugin JS versions
//   scripts/mobile-android.sh, scripts/mobile-ios-notifications.sh
//                              they shape the generated native projects
// What does not:
//   apps/mobile/src-tauri/icons/**   artwork, not part of the JS<->native contract
//   the app version in tauri.conf.json, Cargo.toml, Cargo.lock and package.json:
//   a release bumps it without changing anything native, and phones that have
//   not updated from the store should keep receiving interface updates.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const SCHEME = "rein-ota-fingerprint-v1";

const INCLUDE = [
  "apps/mobile/src-tauri",
  "apps/mobile/native",
  "apps/mobile/package.json",
  "scripts/mobile-android.sh",
  "scripts/mobile-ios-notifications.sh",
];
const EXCLUDE_PREFIXES = ["apps/mobile/src-tauri/icons/"];

function git(...args) {
  return execFileSync("git", args, { cwd: ROOT, encoding: "utf8" });
}

function trackedFiles() {
  return git("ls-files", "-z", "--", ...INCLUDE)
    .split("\0")
    .filter((path) => path.length > 0)
    .filter((path) => !EXCLUDE_PREFIXES.some((prefix) => path.startsWith(prefix)))
    .sort();
}

function withoutTopLevelVersion(text) {
  const value = JSON.parse(text);
  delete value.version;
  return `${JSON.stringify(value, null, 2)}\n`;
}

/** Drops `version = "…"` from the `[package]` table only. */
function cargoTomlWithoutVersion(text) {
  let table = "";
  return text
    .split("\n")
    .filter((line) => {
      const header = line.match(/^\s*\[([^\]]+)\]\s*$/);
      if (header) table = header[1].trim();
      return !(table === "package" && /^\s*version\s*=/.test(line));
    })
    .join("\n");
}

/** Drops the version line of the `rein-mobile` package entry. */
function cargoLockWithoutOwnVersion(text) {
  return text
    .split("\n[[package]]\n")
    .map((block) =>
      /^name = "rein-mobile"$/m.test(block) ? block.replace(/^version = ".*"\n?/m, "") : block,
    )
    .join("\n[[package]]\n");
}

function normalise(path, text) {
  const lf = text.replace(/\r\n/g, "\n");
  switch (path) {
    case "apps/mobile/package.json":
    case "apps/mobile/src-tauri/tauri.conf.json":
      return withoutTopLevelVersion(lf);
    case "apps/mobile/src-tauri/Cargo.toml":
      return cargoTomlWithoutVersion(lf);
    case "apps/mobile/src-tauri/Cargo.lock":
      return cargoLockWithoutOwnVersion(lf);
    default:
      return null;
  }
}

function sha256(data) {
  return createHash("sha256").update(data).digest("hex");
}

function fingerprint() {
  const outer = createHash("sha256");
  outer.update(`${SCHEME}\n`);
  for (const path of trackedFiles()) {
    const bytes = readFileSync(join(ROOT, path));
    const normalised = normalise(path, bytes.toString("utf8"));
    const digest = sha256(normalised === null ? bytes : normalised);
    outer.update(`${path}\0${digest}\n`);
  }
  return outer.digest("hex");
}

function main() {
  const value = fingerprint();
  if (!process.argv.includes("--env")) {
    process.stdout.write(`${value}\n`);
    return;
  }
  // The bundle id orders bundles: the source commit's time, then its hash.
  const commit = git("rev-parse", "HEAD").trim();
  const createdAt = git("show", "-s", "--format=%ct", "HEAD").trim();
  process.stdout.write(
    [
      `REIN_OTA_RUNTIME=${value}`,
      `REIN_OTA_TAG=ota-${value.slice(0, 16)}`,
      `REIN_OTA_COMMIT=${commit}`,
      `REIN_OTA_CREATED_AT=${createdAt}`,
      `REIN_OTA_EMBEDDED_ID=${createdAt}-${commit.slice(0, 12)}`,
      "",
    ].join("\n"),
  );
}

main();
