import { describe, expect, it } from "vitest";

import type { ToolCall } from "@/gen";
import { inputFields, toolKind, toolLabel, toolSummary } from "./toolPresentation";

function call(extra: Partial<ToolCall>): ToolCall {
  return {
    tool_call_id: "t1",
    name: "Tool",
    status: "completed",
    summary: "",
    input: null,
    output: null,
    started_at: "2026-01-01T00:00:00Z",
    completed_at: "2026-01-01T00:00:01Z",
    ...extra,
  };
}

describe("tool presentation", () => {
  it("names a tool in words, whole", () => {
    expect(toolLabel("ScheduleWakeup")).toBe("Schedule wakeup");
    expect(toolLabel("read_file")).toBe("Read file");
    expect(toolLabel("WebSearch")).toBe("Web search");
    expect(toolLabel("TodoWrite")).toBe("Todo write");
    expect(toolLabel("LS")).toBe("LS");
    expect(toolLabel("HTTPRequest")).toBe("HTTP request");
    expect(toolLabel("Bash")).toBe("Bash");
    expect(toolLabel("mcp__github__create_issue")).toBe("Create issue");
  });

  it("reads the kind of work from the name", () => {
    expect(toolKind("Bash")).toBe("run");
    expect(toolKind("exec_command")).toBe("run");
    expect(toolKind("Read")).toBe("read");
    expect(toolKind("Edit")).toBe("edit");
    expect(toolKind("apply_patch")).toBe("edit");
    expect(toolKind("Grep")).toBe("search");
    expect(toolKind("WebSearch")).toBe("web");
    expect(toolKind("Task")).toBe("agent");
    expect(toolKind("TodoWrite")).toBe("plan");
    expect(toolKind("mcp__github__get_me")).toBe("mcp");
    // An MCP tool's verbs are about the server's data, not files.
    expect(toolKind("mcp__github__create_issue")).toBe("mcp");
    expect(toolKind("mcp__slack__search_messages")).toBe("mcp");
    expect(toolKind("mcp__fs__write_file")).toBe("mcp");
    expect(toolKind("ScheduleWakeup")).toBe("other");
  });

  it("never shows raw JSON as a summary", () => {
    expect(toolSummary(call({ summary: "src/a.ts" }))).toBe("src/a.ts");
    expect(toolSummary(call({ summary: "  two\n lines " }))).toBe("two lines");
    const legacy = call({
      summary: '{"delaySeconds":1200,"noop":true,"prompt":"Check CI…',
      input: { delaySeconds: 1200, noop: true, prompt: "Check CI for the PR" },
    });
    expect(toolSummary(legacy)).toBe("Check CI for the PR");
    expect(toolSummary(call({ summary: '{"n":1}', input: { n: 1 } }))).toBe("");
  });

  it("keeps a real summary that only looks like JSON", () => {
    // A Codex patch on a Next.js route: the fallback could not read the path
    // out of `changes`, so the summary itself must survive.
    const patch = call({
      name: "apply_patch",
      summary: "[id].tsx",
      input: { changes: [{ path: "[id].tsx", kind: "update" }] },
    });
    expect(toolSummary(patch)).toBe("[id].tsx");
    expect(
      toolSummary(
        call({ name: "Grep", summary: "[a-z]+Error", input: { pattern: "[a-z]+Error" } }),
      ),
    ).toBe("[a-z]+Error");
    expect(toolSummary(call({ summary: "{ braces }", input: null }))).toBe("{ braces }");
    // Only the input's own serialisation, whole or cut, counts as raw JSON.
    const input = { delaySeconds: 1200, prompt: "Check CI" };
    expect(toolSummary(call({ summary: `${JSON.stringify(input).slice(0, 20)}…`, input }))).toBe(
      "Check CI",
    );
    expect(toolSummary(call({ summary: '{"other":1}', input }))).toBe('{"other":1}');
    // serde writes a whole float with `.0`; it is still the input's own JSON.
    const float = { delaySeconds: 1200, prompt: "Check CI" };
    expect(
      toolSummary(call({ summary: '{"delaySeconds":1200.0,"prompt":"Check CI"}', input: float })),
    ).toBe("Check CI");
    expect(toolSummary(call({ summary: "[not json", input: float }))).toBe("[not json");
    // A cut summary with serde's whole floats is still the input's own JSON.
    expect(
      toolSummary(call({ summary: '{"delaySeconds":1200.0,"prompt":"Che…', input: float })),
    ).toBe("Check CI");
    expect(toolSummary(call({ summary: '{"delaySeconds":1200.…', input: float }))).toBe("Check CI");
    // A real float stays a float: 1.5 is not 1.
    const half = { name: "x", ratio: 1 };
    expect(toolSummary(call({ name: "T", summary: '{"name":"x","ratio":1.5…', input: half }))).toBe(
      '{"name":"x","ratio":1.5…',
    );
    // Cut summaries that only look like JSON keep their words.
    expect(
      toolSummary(call({ name: "Grep", summary: "[a-z]+Err…", input: { pattern: "[a-z]+Error" } })),
    ).toBe("[a-z]+Err…");
  });

  it("lists an object input as fields and anything else as text", () => {
    expect(inputFields({ path: "/a", depth: 2, skip: null, empty: "" })).toEqual({
      kind: "fields",
      fields: [
        ["path", "/a"],
        ["depth", "2"],
        ["skip", "null"],
        ["empty", '""'],
      ],
    });
    // An Edit that deletes a line passes an empty replacement; it must show.
    expect(inputFields({ old_string: "obsolete();", new_string: "" })).toEqual({
      kind: "fields",
      fields: [
        ["old_string", "obsolete();"],
        ["new_string", '""'],
      ],
    });
    expect(inputFields("ls -la")).toEqual({ kind: "text", text: "ls -la" });
    expect(inputFields(null)).toBeNull();
    expect(inputFields({})).toBeNull();
  });
});
