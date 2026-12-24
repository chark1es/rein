#!/usr/bin/env node
// The phone app's runtime fingerprint for over-the-air interface updates
// (ADR-120, docs/mobile-ota.md): a SHA-256 over everything native the web
// interface talks to. A phone only takes an interface bundle built for its
// own fingerprint, the way Expo matches a runtimeVersion.
//
// Usage:
//   node scripts/ota-fingerprint.mjs              # the fingerprint
//   node scripts/ota-fingerprint.mjs --env        # KEY=value lines for $GITHUB_ENV
//   node scripts/ota-fingerprint.mjs --self-test  # every native source the
//                                                 # phone compiles is counted, a
//                                                 # version bump alone is not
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
//   apps/desktop/src-tauri/src/port_forward.rs, crates/rein-port-forward/**
//                              native code the phone compiles from outside its
//                              folder (a `#[path]` module and a path dependency,
//                              ADR-158); `--self-test` fails when another
//                              such source is not listed here
// What does not:
//   apps/mobile/src-tauri/icons/**   artwork, not part of the JS<->native contract
//   the app version in tauri.conf.json, Cargo.toml, Cargo.lock and package.json
//   (and rein-port-forward's, which follows it), and the versionName fallback in
//   the Android overlay's app/build.gradle.kts:
//   a release bumps it without changing anything native, and phones that have
//   not updated from the store should keep receiving interface updates.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, posix, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const SCHEME = "rein-ota-fingerprint-v1";

const INCLUDE = [
  "apps/mobile/src-tauri",
  "apps/mobile/native",
  "apps/mobile/package.json",
  "scripts/mobile-android.sh",
  "scripts/mobile-ios-notifications.sh",
  "apps/desktop/src-tauri/src/port_forward.rs",
  "crates/rein-port-forward",
];
const EXCLUDE_PREFIXES = ["apps/mobile/src-tauri/icons/"];
const ANDROID_GRADLE = "apps/mobile/native/android/app/build.gradle.kts";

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

/** rein's own packages in the phone's lock file, whose versions follow the app's. */
const OWN_PACKAGES = ["rein-mobile", "rein-port-forward"];

/** Drops the version line of rein's own package entries. */
function cargoLockWithoutOwnVersion(text) {
  return text
    .split("\n[[package]]\n")
    .map((block) => {
      const name = block.match(/^name = "(.*)"$/m)?.[1];
      return OWN_PACKAGES.includes(name) ? block.replace(/^version = ".*"\n?/m, "") : block;
    })
    .join("\n[[package]]\n");
}

/**
 * Blanks the app version a release writes as the `versionName` fallback. Only a
 * plain version literal on that exact line: any other edit to it still counts.
 */
function gradleWithoutVersionName(text) {
  return text.replace(
    /^([ \t]*versionName = tauriProperties\.getProperty\("tauri\.android\.versionName", ")\d+(?:\.\d+){1,2}(?:[-+][0-9A-Za-z.+-]+)?("\)[ \t]*)$/m,
    "$1<app version>$2",
  );
}

function normalise(path, text) {
  const lf = text.replace(/\r\n/g, "\n");
  switch (path) {
    case "apps/mobile/package.json":
    case "apps/mobile/src-tauri/tauri.conf.json":
      return withoutTopLevelVersion(lf);
    case "apps/mobile/src-tauri/Cargo.toml":
    case "crates/rein-port-forward/Cargo.toml":
      return cargoTomlWithoutVersion(lf);
    case "apps/mobile/src-tauri/Cargo.lock":
      return cargoLockWithoutOwnVersion(lf);
    case ANDROID_GRADLE:
      return gradleWithoutVersionName(lf);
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

/** Repository-relative, with forward slashes. */
function repoPath(absolute) {
  return relative(ROOT, absolute).split(sep).join(posix.sep);
}

function counted(path) {
  return INCLUDE.some((entry) => path === entry || path.startsWith(`${entry}/`));
}

/** `path = "…"` dependencies of a crate's build (not its dev-dependencies). */
function pathDependencies(crateDir) {
  let table = "";
  const found = [];
  for (const line of readFileSync(join(ROOT, crateDir, "Cargo.toml"), "utf8").split("\n")) {
    const header = line.match(/^\s*\[([^\]]+)\]\s*$/);
    if (header) table = header[1].trim();
    if (/dev-dependencies/.test(table)) continue;
    const path = line.match(/\bpath\s*=\s*"([^"]+)"/)?.[1];
    if (path && /dependencies/.test(table)) found.push(repoPath(join(ROOT, crateDir, path)));
  }
  return found;
}

/** `#[path = "…"]` modules under a crate's `src`, resolved like rustc does for a root file. */
function pathModules(crateDir) {
  const found = [];
  const walk = (dir) => {
    for (const entry of readdirSync(join(ROOT, dir), { withFileTypes: true })) {
      const path = `${dir}/${entry.name}`;
      if (entry.isDirectory()) walk(path);
      else if (entry.name.endsWith(".rs")) {
        const text = readFileSync(join(ROOT, path), "utf8");
        for (const match of text.matchAll(/#\[path\s*=\s*"([^"]+)"\]/g)) {
          found.push(repoPath(join(ROOT, dir, match[1])));
        }
      }
    }
  };
  walk(`${crateDir}/src`);
  return found;
}

/** Exercise the actual overlay so a Gradle rewrite cannot silently break OTA. */
function versionSelfTest() {
  const original = readFileSync(join(ROOT, ANDROID_GRADLE), "utf8");
  const bumped = original.replace(
    /"tauri\.android\.versionName", "[^"]+"/,
    '"tauri.android.versionName", "999.0.0-rc.1"',
  );
  const native = original.replace(/targetSdk = \d+/, "targetSdk = 999");
  assert.notEqual(bumped, original, "expected the Android versionName fallback");
  assert.notEqual(native, original, "expected a targetSdk declaration");
  const current = normalise(ANDROID_GRADLE, original);
  assert.equal(normalise(ANDROID_GRADLE, bumped), current, "a release changed the runtime");
  assert.notEqual(normalise(ANDROID_GRADLE, native), current, "a target SDK change was ignored");
}

/**
 * Every native source the phone compiles from outside its own folder must be
 * counted, or a change there would ship an interface update to phones whose
 * shell lacks it.
 */
function outsideSourcesSelfTest() {
  const outside = [];
  const seen = new Set();
  const crates = ["apps/mobile/src-tauri"];
  while (crates.length > 0) {
    const crate = crates.pop();
    if (seen.has(crate)) continue;
    seen.add(crate);
    for (const module of pathModules(crate)) outside.push(module);
    for (const dependency of pathDependencies(crate)) {
      outside.push(dependency);
      crates.push(dependency);
    }
  }
  const missing = outside.filter((path) => !counted(path));
  if (missing.length > 0) {
    console.error(`not counted in the phone's fingerprint (add to INCLUDE): ${missing.join(", ")}`);
    process.exit(1);
  }
  if (!counted("apps/desktop/src-tauri/src/port_forward.rs") || outside.length === 0) {
    console.error("the self-test found none of the phone's outside sources; is it reading them?");
    process.exit(1);
  }
  console.log(`ok: ${outside.length} outside sources counted (${[...new Set(outside)].join(", ")})`);
}

function main() {
  if (process.argv.includes("--self-test")) {
    outsideSourcesSelfTest();
    versionSelfTest();
    return;
  }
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
