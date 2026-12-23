// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

const mock = vi.hoisted(() => ({
  state: {
    ui: { route: { kind: "inbox" } },
    threads: {} as Record<string, unknown>,
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  navigate: vi.fn(),
}));

// Labs → Memory on: Memory still gets no tab of its own (ADR-166).
vi.mock("@/features/memory/store", () => ({ useMemoryOn: () => true }));

import { setLocalePreference } from "@/lib/i18n";
import { navigate } from "@/lib/store/appStore";

import { PhoneNav, phoneActive } from "./PhoneNav";

afterEach(async () => {
  cleanup();
  vi.mocked(navigate).mockClear();
  mock.state.threads = {};
  await act(() => setLocalePreference("system"));
  window.localStorage.clear();
});

function tabNames(): string[] {
  return screen.getAllByRole("button").map((tab) => tab.textContent ?? "");
}

describe("Phone tab bar", () => {
  it("has no Memory tab while memory is on", () => {
    render(<PhoneNav />);
    expect(screen.queryByRole("button", { name: "Memory" })).toBeNull();
  });

  it("keeps its English names", () => {
    render(<PhoneNav />);
    expect(screen.getByRole("navigation", { name: "Main" })).toBeTruthy();
    expect(tabNames()).toEqual(["Inbox", "PRs", "Usage", "Hosts", "Settings"]);
  });

  it("uses the sidebar's names for each destination in every language", async () => {
    render(<PhoneNav />);
    for (const [locale, nav, names] of [
      ["zh-CN", "主导航", ["收件箱", "PR", "用量", "主机", "设置"]],
      ["es", "Principal", ["Bandeja", "PRs", "Uso", "Hosts", "Ajustes"]],
      ["ja", "メイン", ["受信トレイ", "PR", "使用量", "ホスト", "設定"]],
    ] as const) {
      await act(() => setLocalePreference(locale));
      expect(screen.getByRole("navigation", { name: nav })).toBeTruthy();
      expect(tabNames()).toEqual(names);
    }
  });

  it("leaves the badge off for unread finishes, old errors and work that can continue alone", () => {
    mock.state.threads = {
      done: { section: "active", needs_attention: true, unread: true, agent_state: "done" },
      legacy: { tab: "done", needs_attention: true, unread: true, agent_state: "idle" },
      idle: { section: "active", needs_attention: true, unread: true, agent_state: "idle" },
      working: { section: "working", working: true, agent_state: "thinking" },
      scheduled: { section: "active", needs_attention: true, agent_state: "scheduled" },
      resuming: {
        tab: "done",
        agent_state: "rate_limited",
        resume_at: new Date(Date.now() + 60_000).toISOString(),
      },
      cleared: { section: "active", needs_attention: false, agent_state: "error" },
      // Dismissing a guest request after seeing a failure advances last_activity.
      seen: {
        section: "active",
        agent_state: "error",
        needs_attention: true,
        unread: false,
        last_turn_completed_at: "2026-01-01T12:00:00Z",
        last_visited_at: "2026-01-01T12:01:00Z",
        last_activity: "2026-01-01T12:02:00Z",
      },
      seenOffline: {
        section: "active",
        agent_state: "unreachable",
        needs_attention: true,
        last_activity: "2026-01-01T12:00:00Z",
        last_visited_at: "2026-01-01T12:01:00Z",
      },
      settled: {
        section: "settled",
        settled_override: "settled",
        agent_state: "error",
        needs_attention: true,
      },
      snoozed: {
        section: "active",
        needs_attention: true,
        snoozed_until: new Date(Date.now() + 60 * 60_000).toISOString(),
        agent_state: "error",
      },
      side: { section: "active", side_chat_of: "parent", agent_state: "awaiting_approval" },
      child: { section: "active", parent_thread_id: "parent", agent_state: "awaiting_approval" },
    };
    render(<PhoneNav />);
    expect(screen.getByRole("button", { current: "page" }).textContent).toBe("Inbox");
  });

  it("counts each actionable thread once and clears the badge when only unread work remains", () => {
    const done = { section: "active", needs_attention: true, unread: true, agent_state: "done" };
    mock.state.threads = {
      approval: { section: "pinned", agent_state: "awaiting_approval", needs_attention: true },
      forwarded: {
        section: "settled",
        settled_override: "settled",
        agent_state: "awaiting_approval",
      },
      guest: { ...done, pending_guest_requests: 2 },
      failed: { ...done, agent_state: "error", last_turn_completed_at: "2026-01-01T12:01:00Z" },
      paused: { section: "active", agent_state: "rate_limited", needs_attention: true },
      offline: { section: "active", agent_state: "unreachable", needs_attention: true },
      done,
    };
    const { rerender } = render(<PhoneNav />);
    expect(screen.getByRole("button", { current: "page" }).textContent).toBe("6Inbox");

    mock.state.threads = { guest: done, done };
    rerender(<PhoneNav />);
    expect(screen.getByRole("button", { current: "page" }).textContent).toBe("Inbox");
  });

  it("opens Hosts and Settings on different screens", () => {
    render(<PhoneNav />);
    fireEvent.click(screen.getByRole("button", { name: "Hosts" }));
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const [hosts, settings] = vi.mocked(navigate).mock.calls.map(([route]) => route);
    expect(hosts).toEqual({ kind: "placeholder", surface: "settings", path: "/settings/hosts" });
    expect(settings).toEqual({ kind: "placeholder", surface: "settings", path: "/settings" });
  });

  it("lights only one of Hosts and Settings for each settings screen", () => {
    const at = (surface: string, path: string) => ({ kind: "placeholder" as const, surface, path });
    for (const [route, tab] of [
      [{ kind: "hosts" as const }, "pairing"],
      [at("settings", "/settings/hosts"), "pairing"],
      [at("settings", "/settings/devices"), "pairing"],
      [at("settings", "/settings"), "settings"],
      [at("settings", "/settings/general"), "settings"],
      [at("library", "/library/skills"), "settings"],
      // Memory opens from Settings → Memory (ADR-166).
      [at("memory", "/memory"), "settings"],
      [at("memory", "/memory/mem_1"), "settings"],
    ] as const) {
      expect([phoneActive(route, "pairing"), phoneActive(route, "settings")]).toEqual([
        tab === "pairing",
        tab === "settings",
      ]);
    }
  });
});
