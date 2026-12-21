// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import type { Checkpoint, CompactionRecord } from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { CompactionRow } from "./CompactionRow";

await ensureNamespaces(["thread"]);

afterEach(async () => {
  cleanup();
  await setLocalePreference("en");
});

const checkpoint: Checkpoint = {
  schema: 1,
  requests: [{ text: "Fix the parser", src: 4 }],
  constraints: [{ text: "Never push to main.", src: 1 }],
  plan: { steps: [{ text: "Fix clippy", status: "in_progress" }], src: 7 },
  files: [{ path: "src/parse.rs", roles: ["edited"], adds: 12, dels: 3, last_src: 7 }],
  errors: [
    {
      command: "cargo clippy",
      line: "error: could not compile",
      tail: "",
      status: "unresolved",
      first_src: 6,
      last_src: 6,
    },
  ],
  workflow: { branch: "main", head: "abc123", dirty: true, pr: null },
  pending: { approvals: [], questions: [] },
  model_fields: null,
};

function record(patch: Partial<CompactionRecord> = {}): CompactionRecord {
  return {
    id: "cp_1",
    thread_id: "th_1",
    supersedes: null,
    owner: "harness",
    harness: "claude_code",
    trigger: "auto",
    status: "completed",
    turn_id: null,
    pre_tokens: 182_340,
    post_tokens: 41_210,
    covers: { from_entry: 1, to_entry: 7, to_seq: 30 },
    native_summary: null,
    checkpoint,
    error: null,
    started_at: "2026-12-20T10:00:00Z",
    ended_at: "2026-12-20T10:00:09Z",
    ...patch,
  };
}

describe("CompactionRow", () => {
  it("says a compaction is running and announces it", () => {
    render(<CompactionRow record={record({ status: "running", checkpoint: null })} />);
    const status = screen.getByRole("status");
    expect(status.textContent).toBe("Compacting the conversation…");
    // Nothing to open yet.
    expect((screen.getByRole("button") as HTMLButtonElement).disabled).toBe(true);
  });

  it("shows the counts and what started a completed one", () => {
    render(<CompactionRow record={record()} />);
    const head = screen.getByRole("button");
    expect(head.textContent).toContain("Context compacted");
    expect(head.textContent).toContain("182.3K");
    expect(head.textContent).toContain("41.2K");
    expect(head.textContent).toContain("automatic");
  });

  it("says why a compaction failed, and that one was stopped", () => {
    const { rerender } = render(
      <CompactionRow
        record={record({ status: "failed", error: "Not enough messages", checkpoint: null })}
      />,
    );
    expect(screen.getByText("Compaction failed: Not enough messages")).toBeTruthy();
    rerender(<CompactionRow record={record({ status: "stopped", checkpoint: null })} />);
    expect(screen.getByText("Compaction stopped")).toBeTruthy();
  });

  it("names a rein compaction as a fresh session with its trigger", () => {
    render(<CompactionRow record={record({ owner: "rein", trigger: "manual" })} />);
    expect(screen.getByRole("button").textContent).toContain(
      "Started a fresh session with a checkpoint · asked for",
    );
  });

  it("opens to the checkpoint, with the harness summary a tab away", () => {
    render(
      <CompactionRow
        record={record({
          native_summary: { source: "claude_synthetic", text: "Summary: the user wanted a parser" },
        })}
      />,
    );
    const head = screen.getByRole("button", { expanded: false });
    fireEvent.click(head);
    expect(head.getAttribute("aria-expanded")).toBe("true");
    const tabs = screen.getAllByRole("tab");
    expect(tabs.map((tab) => tab.textContent)).toEqual(["rein checkpoint", "Harness summary"]);
    expect(tabs[0]?.getAttribute("aria-selected")).toBe("true");
    const panel = screen.getByRole("tabpanel");
    expect(panel.textContent).toContain("Never push to main.");
    expect(panel.textContent).toContain("cargo clippy: error: could not compile");
    expect(panel.textContent).toContain("src/parse.rs +12 -3");
    // The summary stays collapsed until chosen.
    expect(panel.textContent).not.toContain("the user wanted a parser");
    fireEvent.click(tabs[1] as HTMLElement);
    expect(screen.getByRole("tabpanel").textContent).toContain("the user wanted a parser");
  });

  it("names a plan step's status in every language, and keeps an unknown one as it came", async () => {
    for (const [locale, words] of [
      ["en", "Fix clippy (in progress)"],
      ["zh-CN", "Fix clippy (进行中)"],
      ["es", "Fix clippy (en curso)"],
      ["ja", "Fix clippy (進行中)"],
    ] as const) {
      await setLocalePreference(locale);
      const view = render(<CompactionRow record={record()} />);
      fireEvent.click(screen.getByRole("button", { expanded: false }));
      const panel = screen.getByRole("tabpanel");
      expect(panel.textContent).toContain(words);
      expect(panel.textContent).not.toContain("in_progress");
      view.unmount();
    }
    const odd: Checkpoint = {
      ...checkpoint,
      plan: { steps: [{ text: "Wait", status: "blocked" }], src: 7 },
    };
    render(<CompactionRow record={record({ checkpoint: odd })} />);
    fireEvent.click(screen.getByRole("button", { expanded: false }));
    expect(screen.getByRole("tabpanel").textContent).toContain("Wait (blocked)");
  });

  it("reads in every language", async () => {
    for (const [locale, words] of [
      ["zh-CN", "上下文已压缩"],
      ["es", "Contexto compactado"],
      ["ja", "コンテキストを圧縮しました"],
    ] as const) {
      await setLocalePreference(locale);
      const view = render(<CompactionRow record={record()} />);
      expect(view.container.textContent).toContain(words);
      view.unmount();
    }
  });
});
