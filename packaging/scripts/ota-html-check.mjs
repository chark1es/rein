#!/usr/bin/env node
// The publish-side twin of the phone's inline-script rule (ADR-120).
//
//   node packaging/scripts/ota-html-check.mjs <dist>       check every .html under <dist>
//   node packaging/scripts/ota-html-check.mjs --self-test  run the shared cases
//
// A downloaded interface gets no CSP hashes (only the built-in bundle has the
// ones Tauri computes at compile time), so an inline <script> would be
// blocked by `script-src 'self'` and the bundle would never start. Inline
// styles are fine: the phone's policy allows `style-src 'unsafe-inline'`.
//
// `inlineScript` is the same algorithm, step for step, as `inline_script` in
// apps/mobile/src-tauri/src/ota/archive.rs, and both are tested against
// packaging/scripts/ota-html-cases.json, so the two cannot disagree.

import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const ASCII_SPACE = new Set([" ", "\t", "\n", "\f", "\r"]);

/** ASCII-only lower case, as Rust's `to_ascii_lowercase`. */
function asciiLower(text) {
  return text.replace(/[A-Z]/g, (ch) => String.fromCharCode(ch.charCodeAt(0) + 32));
}

/** ASCII-only trim, as Rust's `trim_matches(char::is_ascii_whitespace)`. */
function asciiTrim(text) {
  let start = 0;
  let end = text.length;
  while (start < end && ASCII_SPACE.has(text[start])) start += 1;
  while (end > start && ASCII_SPACE.has(text[end - 1])) end -= 1;
  return text.slice(start, end);
}

/** Why `html` would be refused, or null. */
export function inlineScript(html) {
  let rest = asciiLower(html);
  for (;;) {
    const start = rest.indexOf("<script");
    if (start < 0) return null;
    const after = rest.slice(start + "<script".length);
    // `<scripts>` or `<script-x>` is another element.
    const next = after[0];
    if (next === undefined || !(ASCII_SPACE.has(next) || next === ">" || next === "/")) {
      rest = after;
      continue;
    }
    const tagEnd = after.indexOf(">");
    if (tagEnd < 0) return "has an unterminated <script> tag";
    const tag = after.slice(0, tagEnd);
    const body = after.slice(tagEnd + 1);
    const closeAt = body.indexOf("</script");
    const close = closeAt < 0 ? body.length : closeAt;
    if (!tag.includes("src=") || asciiTrim(body.slice(0, close)) !== "") {
      return "has an inline <script>";
    }
    rest = body.slice(close);
  }
}

function htmlFiles(dir) {
  const out = [];
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...htmlFiles(path));
    else if (name.endsWith(".html")) out.push(path);
  }
  return out;
}

function selfTest() {
  const here = dirname(fileURLToPath(import.meta.url));
  const { cases } = JSON.parse(readFileSync(join(here, "ota-html-cases.json"), "utf8"));
  let failed = 0;
  for (const { html, refused } of cases) {
    const got = inlineScript(html);
    if (got !== refused) {
      failed += 1;
      console.error(`case ${JSON.stringify(html)}: expected ${refused}, got ${got}`);
    }
  }
  if (failed > 0) process.exit(1);
  console.log(`ota-html-check: ${cases.length} cases ok`);
}

function main() {
  const arg = process.argv[2];
  if (!arg) {
    console.error("usage: ota-html-check.mjs <dist> | --self-test");
    process.exit(2);
  }
  if (arg === "--self-test") return selfTest();
  const bad = [];
  for (const path of htmlFiles(arg)) {
    const problem = inlineScript(readFileSync(path, "utf8"));
    if (problem) bad.push(`${path} ${problem}`);
  }
  if (bad.length > 0) {
    console.error(bad.join("\n"));
    process.exit(1);
  }
}

main();
