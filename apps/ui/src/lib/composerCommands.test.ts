import { afterEach, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";

const compactThread = vi.hoisted(() => vi.fn(async () => "harness" as const));
vi.mock("@/features/compaction/compaction", () => ({ compactThread }));

vi.mock("@/lib/store/appStore", () => ({
  interruptThread: vi.fn(),
  openNewThread: vi.fn(),
  setPanelTab: vi.fn(),
  toggleTerminal: vi.fn(),
  toggleView: vi.fn(),
}));

import { composerCommands } from "./composerCommands";
import { rankCommands } from "./composerMenu";

await ensureNamespaces(["composer"]);

const summary = {
  thread_id: "th_one",
  host: "atlas",
  tab: "working",
  workspace_path: "/home/me/code/rein",
} as ThreadSummary;

const options = { terminalOpen: false, view: "thread" as const };

describe("composerCommands", () => {
  afterEach(async () => {
    await setLocalePreference("en");
  });

  it("labels each command in English by default", () => {
    const labels = composerCommands(summary, options).map((command) => command.label);
    expect(labels).toEqual([
      "Stop the turn",
      "Open changes",
      "Open subagents",
      "Open the terminal",
      "Open the IDE",
      "New thread",
    ]);
    const newThread = composerCommands(summary, options).find((c) => c.id === "thread.new");
    expect(newThread?.hint).toBe("Start one in rein");
  });

  it("offers Ask a side question only when the daemon answers it, and not in a side chat", () => {
    const ids = (extra: object, thread: ThreadSummary = summary) =>
      composerCommands(thread, { ...options, ...extra }).map((command) => command.id);
    expect(ids({ sideChats: false })).not.toContain("thread.sideChat");
    expect(ids({})).not.toContain("thread.sideChat");
    expect(ids({ sideChats: true })).toContain("thread.sideChat");
    const side = { ...summary, side_chat_of: "th_parent" } as ThreadSummary;
    expect(ids({ sideChats: true }, side)).not.toContain("thread.sideChat");
  });

  it("offers Compact now when asked, which compacts the thread with no focus", () => {
    expect(composerCommands(summary, options).map((c) => c.id)).not.toContain("thread.compact");
    const compact = composerCommands(summary, { ...options, compact: true }).find(
      (c) => c.id === "thread.compact",
    );
    expect(compact?.label).toBe("Compact now");
    compact?.run();
    expect(compactThread).toHaveBeenCalledWith("th_one", null);
    const withCompact = composerCommands(summary, { ...options, compact: true });
    const ranked = rankCommands(withCompact, "compact");
    expect(ranked[0]?.id).toBe("thread.compact");
  });

  it("follows the active language, and an English word still finds a command", async () => {
    await setLocalePreference("zh-CN");
    const commands = composerCommands(summary, { ...options, terminalOpen: true });
    expect(commands.find((c) => c.id === "terminal.toggle")?.label).toBe("隐藏终端");
    expect(commands.find((c) => c.id === "thread.new")?.hint).toBe("在 rein 中开始新对话");
    expect(rankCommands(commands, "终端")[0]?.id).toBe("terminal.toggle");
    expect(rankCommands(commands, "interrupt")[0]?.id).toBe("thread.stop");
  });
});
