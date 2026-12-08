#!/usr/bin/env node
// Fails when a Markdown file in the repository links to a file or heading that
// does not exist. Only relative links are checked: `[text](path)`,
// `[text](path#heading)` and `[text](#heading)`. Web links, mail links and
// anything inside code are left alone.
//
// Usage: node scripts/check-doc-links.mjs   (from anywhere in the repository)

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";

const root = execFileSync("git", ["rev-parse", "--show-toplevel"], { encoding: "utf8" }).trim();
const files = execFileSync("git", ["ls-files", "-z", "--", "*.md"], { cwd: root, encoding: "utf8" })
  .split("\0")
  .filter((file) => file && !file.includes("node_modules/"));

/** Markdown with fenced code blocks (and, unless `keepInline`, inline code) blanked out. */
function prose(text, keepInline = false) {
  const lines = text.split("\n");
  let fence = null;
  return lines
    .map((line) => {
      const open = /^\s*(`{3,}|~{3,})/.exec(line);
      if (fence) {
        if (open && open[1][0] === fence[0] && open[1].length >= fence.length) fence = null;
        return "";
      }
      if (open) {
        fence = open[1];
        return "";
      }
      return keepInline ? line : line.replace(/(`+)[^`]*?\1/g, "");
    })
    .join("\n");
}

/** GitHub's heading anchors for a Markdown file. */
const anchorCache = new Map();
function anchors(file) {
  if (anchorCache.has(file)) return anchorCache.get(file);
  const seen = new Map();
  const result = new Set();
  for (const line of prose(readFileSync(file, "utf8"), true).split("\n")) {
    const heading = /^#{1,6}\s+(.*?)\s*#*\s*$/.exec(line);
    if (!heading) continue;
    const slug = heading[1]
      .replace(/<[^>]+>/g, "")
      .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
      .toLowerCase()
      .replace(/[^\p{L}\p{N}\s_-]/gu, "")
      .replace(/\s/g, "-");
    const count = seen.get(slug) ?? 0;
    seen.set(slug, count + 1);
    result.add(count === 0 ? slug : `${slug}-${count}`);
  }
  for (const line of readFileSync(file, "utf8").split("\n")) {
    for (const match of line.matchAll(/<a\s+(?:name|id)="([^"]+)"/g)) result.add(match[1]);
  }
  anchorCache.set(file, result);
  return result;
}

const problems = [];
for (const file of files) {
  const path = join(root, file);
  const text = prose(readFileSync(path, "utf8"));
  text.split("\n").forEach((line, index) => {
    for (const match of line.matchAll(/!?\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"]*")?\s*\)/g)) {
      const target = match[1];
      if (/^[a-z][a-z0-9+.-]*:/i.test(target)) continue;
      const [rawPath, rawAnchor] = target.split("#", 2);
      const where = `${file}:${index + 1}`;
      let linkPath;
      let anchor;
      try {
        linkPath = decodeURIComponent(rawPath);
        anchor = rawAnchor ? decodeURIComponent(rawAnchor).toLowerCase() : "";
      } catch {
        problems.push(`${where}: ${target} has a malformed %-escape`);
        continue;
      }
      const resolved = linkPath ? resolve(dirname(path), linkPath) : path;
      if (resolved !== root && !resolved.startsWith(root + sep)) {
        problems.push(`${where}: ${target} points outside the repository`);
        continue;
      }
      if (!existsSync(resolved)) {
        problems.push(`${where}: ${target} does not exist`);
        continue;
      }
      if (anchor && resolved.endsWith(".md") && statSync(resolved).isFile()) {
        if (!anchors(resolved).has(anchor)) {
          problems.push(
            `${where}: ${target} has no heading #${anchor} in ${relative(root, resolved)}`,
          );
        }
      }
    }
  });
}

if (problems.length > 0) {
  console.error(`${problems.length} broken Markdown link(s):`);
  for (const problem of problems) console.error(`  ${problem}`);
  process.exit(1);
}
console.log(`Markdown links OK in ${files.length} files.`);
