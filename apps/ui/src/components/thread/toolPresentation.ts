import type { ToolCall } from "@/gen";

/** What a call does, for the icon its row leads with. */
export type ToolKind =
  | "run"
  | "read"
  | "edit"
  | "search"
  | "web"
  | "agent"
  | "plan"
  | "think"
  | "mcp"
  | "other";

/** `mcp__github__create_issue` → `{ server: "github", tool: "create_issue" }`. */
function splitMcp(name: string): { server: string; tool: string } | null {
  const match = /^mcp__(.+?)__(.+)$/.exec(name);
  return match ? { server: match[1] as string, tool: match[2] as string } : null;
}

/**
 * A tool's name as words: "ScheduleWakeup" → "Schedule wakeup",
 * "read_file" → "Read file", "mcp__github__create_issue" → "Create issue".
 * An acronym stays whole ("LS", "TodoWrite" → "Todo write").
 */
export function toolLabel(name: string): string {
  const tool = splitMcp(name)?.tool ?? name;
  const words = tool
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2")
    .split(/[\s_\-.]+/)
    .filter(Boolean)
    .map((word, index) => (index === 0 || /^[A-Z0-9]+$/.test(word) ? word : word.toLowerCase()));
  const text = words.join(" ");
  return text ? text.charAt(0).toUpperCase() + text.slice(1) : name;
}

/** The kind of work a tool does, read from its name. */
export function toolKind(name: string): ToolKind {
  // An MCP tool's name says what it does to the server's own data (an issue,
  // a message), not to files: the plug says where it ran instead.
  if (splitMcp(name)) return "mcp";
  const word = name.toLowerCase().replace(/[\s_\-.]+/g, "");
  if (/todo|plan/.test(word)) return "plan";
  if (/^(task|agent|subagent|spawnagent|delegate)/.test(word)) return "agent";
  if (/^think/.test(word)) return "think";
  if (/web|fetch|url|browse/.test(word)) return "web";
  if (/grep|glob|search|find/.test(word)) return "search";
  if (/edit|write|patch|create|replace|notebook/.test(word)) return "edit";
  if (/^(read|view|cat|ls|list|open)/.test(word)) return "read";
  if (/bash|shell|exec|command|run|terminal|powershell/.test(word)) return "run";
  return "other";
}

/** Fields that usually say what a call is for, most telling first (as in rein-harness). */
const TELLING_KEYS = [
  "description",
  "prompt",
  "query",
  "command",
  "cmd",
  "file_path",
  "filePath",
  "notebook_path",
  "path",
  "url",
  "pattern",
  "subject",
  "title",
  "name",
  "message",
  "text",
];

const oneLine = (text: string) => text.replace(/\s+/g, " ").trim();

/** The most telling string of a call's input, or "" when it has none. */
function inputSummary(input: ToolCall["input"]): string {
  if (typeof input === "string") return oneLine(input);
  if (!input || typeof input !== "object" || Array.isArray(input)) return "";
  const record = input as Record<string, unknown>;
  const values = [...TELLING_KEYS.map((key) => record[key]), ...Object.values(record)];
  for (const value of values) {
    if (typeof value === "string" && oneLine(value)) return oneLine(value);
  }
  return "";
}

/**
 * Whether `summary` is the input's raw JSON, as daemons up to 2.2 wrote for
 * tools they had no rule for: the compact serialisation, or its first
 * characters cut with an ellipsis. A summary that only looks like JSON (a
 * `[id].tsx` path, a `[a-z]+` pattern) is not.
 */
/** `1200.0` → `1200`, the way JavaScript writes a whole number. */
const wholeNumbers = (text: string) => text.replace(/(\d)\.0+(?![\d.eE])/g, "$1");

function isRawInput(summary: string, input: ToolCall["input"]): boolean {
  if (input === null || input === undefined || typeof input === "string") return false;
  const json = JSON.stringify(input);
  if (summary === json) return true;
  if (summary.endsWith("…")) {
    // Compared with serde's whole floats (`1200.0`) written the JavaScript
    // way (`1200`), including one the cut left as `1200.`.
    const prefix = wholeNumbers(summary.slice(0, -1)).replace(/(\d)\.$/, "$1");
    return prefix.length > 0 && wholeNumbers(json).startsWith(prefix);
  }
  // serde writes a whole float as `1200.0` where JavaScript writes `1200`, so
  // a whole summary is also compared by value.
  if (!/^[[{]/.test(summary)) return false;
  try {
    return JSON.stringify(JSON.parse(summary)) === json;
  } catch {
    return false;
  }
}

/**
 * The words a row shows after the tool's name.
 *
 * The daemon sends a readable summary. Calls recorded before it did may carry
 * their input's raw JSON instead, which reads as noise on one line, so those
 * fall back to the input's most telling field.
 */
export function toolSummary(call: ToolCall): string {
  const summary = call.summary.trim();
  return isRawInput(summary, call.input) ? inputSummary(call.input) : oneLine(summary);
}

/** The input as rows of field and value, or one block when it is not an object. */
export function inputFields(
  input: ToolCall["input"],
): { kind: "fields"; fields: [string, string][] } | { kind: "text"; text: string } | null {
  if (input === null || input === undefined) return null;
  if (typeof input === "object" && !Array.isArray(input)) {
    // Keep every field the tool was given: an empty replacement or an explicit
    // null is part of what it was asked to do (an Edit that deletes a line).
    const fields = Object.entries(input)
      .filter(([, value]) => value !== undefined)
      .map(([key, value]): [string, string] => [
        key,
        value === "" ? '""' : typeof value === "string" ? value : JSON.stringify(value, null, 2),
      ]);
    return fields.length > 0 ? { kind: "fields", fields } : null;
  }
  const text = typeof input === "string" ? input : JSON.stringify(input, null, 2);
  return text.trim() ? { kind: "text", text } : null;
}
